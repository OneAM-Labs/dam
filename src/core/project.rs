use std::fs::{self, File, OpenOptions};
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use chrono::Utc;
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use walkdir::WalkDir;
use zip::write::FileOptions;
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use ignore::Match;

use crate::core::crypto;
use crate::providers;

#[derive(Serialize, Deserialize, Debug)]
pub struct ProjectMetadata {
    #[serde(default)]
    pub archive_version: Option<u32>,
    pub project_name: String,
    pub author: String,
    pub timestamp: String,
    pub provider: String,
    pub profile_used: String,
    pub setup_commands: Vec<String>,
    pub is_encrypted: bool,
    pub streams: Option<Vec<String>>,
    #[serde(default)]
    pub payload_compression: Option<String>,
}

const PROJECT_ARCHIVE_VERSION: u32 = 2;
const ZSTD_COMPRESSION_LEVEL: i32 = 19;
const MAX_COMPRESSED_PROJECT_PAYLOAD: u64 = 1024 * 1024 * 1024;
const MAX_EXPANDED_PROJECT_PAYLOAD: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Deserialize, Debug)]
struct DamToml {
    project: ProjectConfig,
    setup: SetupConfig,
    profiles: std::collections::HashMap<String, ProfileConfig>,
}

#[derive(Deserialize, Debug)]
struct ProjectConfig {
    name: String,
    provider: String,
}

#[derive(Deserialize, Debug)]
struct SetupConfig {
    commands: Vec<String>,
}

#[derive(Deserialize, Debug)]
struct ProfileConfig {
    description: String,
    include: Vec<String>,
    exclude: Vec<String>,
    streams: Option<Vec<String>>,
}

pub fn export_project(project_name: &str, profile_name: Option<String>) {
    let toml_content = fs::read_to_string("dam.toml").expect("dam.toml not found! Run 'dam source' to initialize.");
    let config: DamToml = toml::from_str(&toml_content).unwrap();

    let config_toml_content = fs::read_to_string(".dam/config.toml").unwrap_or_default();
    let enforce_pwd = config_toml_content.lines().any(|l| l.trim() == "enforce_password_on_project_import = true");

    let target_profile = profile_name.unwrap_or_else(|| "full".to_string());
    let profile = config.profiles.get(&target_profile).expect("Profile not found in dam.toml");
    let includes = match build_profile_matcher(&profile.include, "include") {
        Ok(matcher) => matcher,
        Err(error) => {
            println!("❌ Invalid include pattern in profile '{}': {}", target_profile, error);
            return;
        }
    };
    let excludes = match build_profile_matcher(&profile.exclude, "exclude") {
        Ok(matcher) => matcher,
        Err(error) => {
            println!("❌ Invalid exclude pattern in profile '{}': {}", target_profile, error);
            return;
        }
    };

    let mut password = None;
    
    if enforce_pwd {
        match crate::prompts::read_configured_secret(
            "DAM_PROJECT_PASSWORD_FILE",
            "Project requires encryption. Enter password for .dam archive: ",
        ) {
            Ok(value) => password = Some(value),
            Err(error) => {
                println!("❌ Export cancelled: {error}");
                return;
            }
        }
    }

    println!("Packing project '{}' using profile '{}' ({})", config.project.name, target_profile, profile.description);

    let output_filename = format!("{}.dam", project_name);
    let output_canonical = fs::canonicalize(&output_filename).ok();

    // 1. Build the tar payload, preserving the already-compressed DAM objects without loss.
    let mut tar_buffer = Vec::new();
    {
        let mut tar = tar::Builder::new(&mut tar_buffer);

        for entry in WalkDir::new(".") {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    println!("❌ Export cancelled while scanning workspace: {}", error);
                    return;
                }
            };
            let path = entry.path();
            if entry.file_type().is_file() {
                let clean_path = match path.strip_prefix(".").ok().and_then(Path::to_str) {
                    Some(path) => path.replace('\\', "/"),
                    None => {
                        println!("❌ Export cancelled: encountered a workspace path that is not valid UTF-8.");
                        return;
                    }
                };

                if clean_path == ".dam" || clean_path.starts_with(".dam/") {
                    continue;
                }

                if is_same_output_file(path, &clean_path, &output_filename, output_canonical.as_deref()) {
                    continue;
                }

                if is_allowed(&clean_path, &includes, &excludes)
                    && append_path(&mut tar, path, &clean_path).is_err()
                {
                    println!("❌ Export cancelled: failed to add '{}' to archive.", clean_path);
                    return;
                }
            }
        }
        if let Err(error) = append_portable_dam_state(&mut tar, profile, &includes, &excludes) {
            println!("❌ Export cancelled while preserving DAM project state: {}", error);
            return;
        }
        if let Err(error) = tar.finish() {
            println!("❌ Export cancelled while finalizing the project payload: {}", error);
            return;
        }
    }

    let payload_compressed = match zstd::stream::encode_all(Cursor::new(&tar_buffer), ZSTD_COMPRESSION_LEVEL) {
        Ok(payload) => payload,
        Err(error) => {
            println!("❌ Export cancelled while compressing the project payload: {}", error);
            return;
        }
    };

    // 2. Encrypt if necessary
    let payload = if let Some(pwd) = &password {
        match crypto::encrypt(&payload_compressed, pwd) {
            Ok(payload) => payload,
            Err(error) => {
                println!("❌ Export cancelled: encryption failed: {}", error);
                return;
            }
        }
    } else {
        payload_compressed
    };

    // 3. Create Metadata
    let meta = ProjectMetadata {
        archive_version: Some(PROJECT_ARCHIVE_VERSION),
        project_name: config.project.name.clone(),
        author: std::env::var("USER").unwrap_or_else(|_| "Unknown".to_string()),
        timestamp: Utc::now().to_rfc3339(),
        provider: config.project.provider.clone(),
        profile_used: target_profile.clone(),
        setup_commands: config.setup.commands.clone(),
        is_encrypted: enforce_pwd,
        streams: profile.streams.clone().or_else(get_export_streams),
        payload_compression: Some("zstd".to_string()),
    };
    let meta_json = match serde_json::to_vec_pretty(&meta) {
        Ok(meta) => meta,
        Err(error) => {
            println!("❌ Export cancelled: could not serialize archive metadata: {}", error);
            return;
        }
    };

    // Write beside the target and rename only after the new archive is complete.
    let (temporary_path, file) = match create_private_archive_temp(Path::new(&output_filename)) {
        Ok(temp) => temp,
        Err(error) => {
            println!("❌ Could not create a private temporary export archive: {}", error);
            return;
        }
    };
    let result = (|| -> Result<(), String> {
        let mut zip = zip::ZipWriter::new(file);
        let options = FileOptions::default().compression_method(zip::CompressionMethod::Stored);
        zip.start_file("metadata.json", options).map_err(|e| e.to_string())?;
        zip.write_all(&meta_json).map_err(|e| e.to_string())?;
        let payload_name = if enforce_pwd { "payload.enc" } else { "payload.zst" };
        zip.start_file(payload_name, options).map_err(|e| e.to_string())?;
        zip.write_all(&payload).map_err(|e| e.to_string())?;
        let file = zip.finish().map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
        Ok(())
    })();
    if let Err(error) = result {
        let _ = fs::remove_file(&temporary_path);
        println!("❌ Could not write project archive '{}': {}", output_filename, error);
        return;
    }
    if let Err(error) = replace_archive_atomically(&temporary_path, Path::new(&output_filename)) {
        let _ = fs::remove_file(&temporary_path);
        println!("❌ Could not replace project archive '{}': {}", output_filename, error);
        return;
    }
    println!("Export successful! Created losslessly compressed archive: {}", output_filename);
}

fn create_private_archive_temp(target: &Path) -> std::io::Result<(PathBuf, File)> {
    let parent = target.parent().filter(|path| !path.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let name = target.file_name().unwrap_or_default().to_string_lossy();
    for attempt in 0..100u32 {
        let temporary = parent.join(format!(".{name}.dam-tmp-{}-{attempt}", std::process::id()));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&temporary) {
            Ok(file) => return Ok((temporary, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "unable to allocate a unique temporary archive"))
}

fn replace_archive_atomically(temporary: &Path, target: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    if target.exists() {
        fs::remove_file(target)?;
    }
    fs::rename(temporary, target)
}

fn append_path<W: Write>(tar: &mut tar::Builder<W>, source: &Path, archive_path: &str) -> std::io::Result<()> {
    tar.append_path_with_name(source, archive_path)
}

fn append_bytes<W: Write>(tar: &mut tar::Builder<W>, name: &str, bytes: &[u8]) -> std::io::Result<()> {
    let mut header = tar::Header::new_gnu();
    header.set_size(bytes.len() as u64);
    header.set_mode(0o600);
    header.set_cksum();
    tar.append_data(&mut header, name, Cursor::new(bytes))
}

fn append_portable_dam_state<W: Write>(
    tar: &mut tar::Builder<W>,
    profile: &ProfileConfig,
    includes: &Gitignore,
    excludes: &Gitignore,
) -> std::io::Result<()> {
    append_path(tar, Path::new("dam.toml"), "dam.toml")?;

    let reservoir_config_path = Path::new(".dam/config.toml");
    if reservoir_config_path.is_file() {
        let content = fs::read_to_string(reservoir_config_path)?;
        let portable = sanitize_reservoir_config(&content)?;
        append_bytes(tar, ".dam/config.toml", portable.as_bytes())?;
    }
    if let Ok(current) = fs::read_to_string(".dam/CURRENT") {
        let current = current.trim();
        if !current.is_empty() {
            append_bytes(tar, ".dam/CURRENT", current.as_bytes())?;
        }
    }

    let selected_streams = profile.streams.as_deref();
    append_selected_metadata_dir(tar, Path::new(".dam/streams"), ".dam/streams", selected_streams)?;
    append_selected_metadata_dir(tar, Path::new(".dam/releases"), ".dam/releases", selected_streams)?;
    append_selected_metadata_dir(tar, Path::new(".dam/stable_versions"), ".dam/stable_versions", selected_streams)?;

    let objects_dir = Path::new(".dam/objects");
    let mut selected_objects = std::collections::HashSet::new();
    let seals_dir = Path::new(".dam/seals");
    if seals_dir.is_dir() {
        for entry in fs::read_dir(seals_dir)? {
            let entry = entry?;
            if !entry.file_type()?.is_file() || entry.path().extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let seal: crate::commands::base_commands::seal::Seal = match serde_json::from_slice(&fs::read(entry.path())?) {
                Ok(seal) => seal,
                Err(_) => continue,
            };
            if selected_streams.is_some_and(|streams| !streams.contains(&seal.stream)) {
                continue;
            }
            let mut seal = seal;
            seal.files.retain(|file| {
                (file.is_dir || objects_dir.join(&file.hash).is_file())
                    && is_allowed(&file.path, includes, excludes)
            });
            for file in &seal.files {
                if !file.is_dir && is_valid_object_hash(&file.hash) {
                    selected_objects.insert(file.hash.clone());
                }
            }
            let name = format!(".dam/seals/{}.json", seal.id);
            let bytes = serde_json::to_vec_pretty(&seal).map_err(std::io::Error::other)?;
            append_bytes(tar, &name, &bytes)?;
        }
    }

    for hash in selected_objects {
        let path = objects_dir.join(&hash);
        if path.is_file() {
            append_path(tar, &path, &format!(".dam/objects/{hash}"))?;
        }
    }
    Ok(())
}

fn append_selected_metadata_dir<W: Write>(
    tar: &mut tar::Builder<W>,
    source: &Path,
    archive_prefix: &str,
    selected_streams: Option<&[String]>,
) -> std::io::Result<()> {
    if !source.is_dir() {
        return Ok(());
    }
    for entry in WalkDir::new(source).min_depth(1) {
        let entry = entry.map_err(std::io::Error::other)?;
        if entry.file_type().is_file() {
            let entry_path = entry.path();
            let relative = entry_path.strip_prefix(source).map_err(std::io::Error::other)?;
            if !is_safe_relative_metadata_path(relative) {
                continue;
            }
            let relative = relative.to_string_lossy().replace('\\', "/");
            if let Some(streams) = selected_streams {
                let path = &entry_path;
                let stream_field = fs::read(&path)
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                    .and_then(|value| value.get("stream").and_then(serde_json::Value::as_str).map(str::to_string));
                let pointer_stream = path.file_name().and_then(|name| name.to_str())
                    .and_then(|name| name.strip_prefix("latest-"))
                    .and_then(|name| name.strip_suffix(".txt"));
                let included = if let Some(stream) = stream_field {
                    streams.contains(&stream)
                } else if let Some(stream) = pointer_stream {
                    streams.iter().any(|selected| selected == stream)
                } else if source.ends_with("streams") {
                    streams.iter().any(|stream| stream == &relative)
                } else {
                    true
                };
                if !included {
                    continue;
                }
            }
            append_path(tar, &entry_path, &format!("{archive_prefix}/{relative}"))?;
        }
    }
    Ok(())
}

fn is_valid_object_hash(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn is_safe_relative_metadata_path(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && !path.is_absolute()
        && path.components().all(|component| matches!(component, std::path::Component::Normal(_)))
}

fn sanitize_reservoir_config(content: &str) -> std::io::Result<String> {
    let mut value: toml::Value = toml::from_str(content).map_err(std::io::Error::other)?;
    let reservoir = value
        .get_mut("reservoir")
        .and_then(toml::Value::as_table_mut)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "reservoir config has no [reservoir] table"))?;
    reservoir.retain(|key, _| is_portable_reservoir_setting(key));
    toml::to_string_pretty(&value).map_err(std::io::Error::other)
}

fn is_portable_reservoir_setting(key: &str) -> bool {
    matches!(
        key,
        "version"
            | "type"
            | "name"
            | "provider"
            | "github_repo"
            | "purities_overrides_impurities"
            | "impurities_overrides_purities"
            | "enforce_password_on_project_import"
    )
}

pub fn import_project(file_path: &str) {
    let file = File::open(file_path).expect("Archive not found");
    let mut archive = zip::ZipArchive::new(file).unwrap();

    // 1. Read Metadata
    let mut meta_file = archive.by_name("metadata.json").expect("Invalid .dam archive: missing metadata.json");
    let mut meta_json = String::new();
    meta_file.read_to_string(&mut meta_json).unwrap();
    let meta: ProjectMetadata = serde_json::from_str(&meta_json).unwrap();
    drop(meta_file);

    println!("Importing Project: {}", meta.project_name);
    println!("Provider: {} | Profile: {}", meta.provider, meta.profile_used);

    if !is_safe_project_name(&meta.project_name) {
        println!("❌ Import cancelled: archive contains an unsafe project folder name.");
        return;
    }

    // 2. Provider Check
    let provider = providers::get_provider(&meta.provider);
    if !provider.check_environment() {
        println!("Warning: The environment for '{}' does not seem properly configured on this machine.", meta.provider);
        if !crate::prompts::confirm("Continue anyway? (y/N): ", false, false) {
            println!("Import cancelled because the provider environment is not configured.");
            return;
        }
    }

    // 3. Resolve and decompress the payload (older archives use gzip).
    let mut payload = Vec::new();
    if meta.is_encrypted {
        let enc_file = archive.by_name("payload.enc").unwrap();
        if enc_file.size() > MAX_COMPRESSED_PROJECT_PAYLOAD {
            println!("❌ Import cancelled: project payload exceeds the 1 GiB compressed-size limit.");
            return;
        }
        let mut enc_data = Vec::new();
        if let Err(error) = enc_file.take(MAX_COMPRESSED_PROJECT_PAYLOAD + 1).read_to_end(&mut enc_data) {
            println!("❌ Import cancelled: could not read encrypted payload: {}", error);
            return;
        }
        if enc_data.len() as u64 > MAX_COMPRESSED_PROJECT_PAYLOAD {
            println!("❌ Import cancelled: project payload exceeds the 1 GiB compressed-size limit.");
            return;
        }
        
        let pwd = match crate::prompts::read_configured_secret(
            "DAM_PROJECT_PASSWORD_FILE",
            "Archive is encrypted. Enter password: ",
        ) {
            Ok(value) => value,
            Err(error) => {
                println!("❌ Import cancelled: {error}");
                return;
            }
        };
        payload = match crypto::decrypt(&enc_data, &pwd) {
            Ok(value) => value,
            Err(_) => {
                println!("❌ Import cancelled: incorrect password or corrupt archive.");
                return;
            }
        };
    } else if let Ok(zstd_file) = archive.by_name("payload.zst") {
        if zstd_file.size() > MAX_COMPRESSED_PROJECT_PAYLOAD {
            println!("❌ Import cancelled: project payload exceeds the 1 GiB compressed-size limit.");
            return;
        }
        if let Err(error) = zstd_file.take(MAX_COMPRESSED_PROJECT_PAYLOAD + 1).read_to_end(&mut payload) {
            println!("❌ Import cancelled: could not read compressed payload: {}", error);
            return;
        }
    } else if let Ok(tar_file) = archive.by_name("payload.tar.gz") {
        if tar_file.size() > MAX_COMPRESSED_PROJECT_PAYLOAD {
            println!("❌ Import cancelled: project payload exceeds the 1 GiB compressed-size limit.");
            return;
        }
        if let Err(error) = tar_file.take(MAX_COMPRESSED_PROJECT_PAYLOAD + 1).read_to_end(&mut payload) {
            println!("❌ Import cancelled: could not read legacy payload: {}", error);
            return;
        }
    } else {
        println!("❌ Import cancelled: archive has no supported project payload.");
        return;
    }

    let tar_payload = if meta.payload_compression.as_deref() == Some("zstd") {
        match decode_zstd_bounded(&payload) {
            Ok(tar_payload) => tar_payload,
            Err(error) => {
                println!("❌ Import cancelled: invalid Zstandard payload: {}", error);
                return;
            }
        }
    } else {
        let mut tar_payload = Vec::new();
        if let Err(error) = GzDecoder::new(Cursor::new(payload))
            .take(MAX_EXPANDED_PROJECT_PAYLOAD + 1)
            .read_to_end(&mut tar_payload)
        {
            println!("❌ Import cancelled: invalid legacy gzip payload: {}", error);
            return;
        }
        if tar_payload.len() as u64 > MAX_EXPANDED_PROJECT_PAYLOAD {
            println!("❌ Import cancelled: expanded payload exceeds the 2 GiB safety limit.");
            return;
        }
        tar_payload
    };

    // 4. Merge or New Folder
    let mut target_dir = std::path::PathBuf::from(&meta.project_name);
    
    if Path::new("dam.toml").exists() {
        println!("A project already exists in this directory.");
        print!("Merge into current directory (m) or create new folder (n)? [m/N]: ");
        let _ = std::io::stdout().flush();
        let mut choice = String::new();
        let _ = crate::prompts::read_line(&mut choice);
        if crate::prompts::can_prompt() && choice.trim().eq_ignore_ascii_case("m") {
            target_dir = std::path::PathBuf::from(".");
        } else {
            if let Err(error) = fs::create_dir_all(&target_dir) {
                println!("❌ Import cancelled: cannot create target directory: {}", error);
                return;
            }
        }
    } else {
        // Safe default: extract to the <proj_name> directory
        if let Err(error) = fs::create_dir_all(&target_dir) {
            println!("❌ Import cancelled: cannot create target directory: {}", error);
            return;
        }
    }

    // 5. Validate and extract to a private directory before merging any archive paths.
    let staging_dir = match create_private_import_dir() {
        Ok(path) => path,
        Err(error) => {
            println!("❌ Import cancelled: cannot create private staging directory: {}", error);
            return;
        }
    };
    let validation = validate_project_tar(&tar_payload);
    if let Err(error) = validation {
        let _ = fs::remove_dir_all(&staging_dir);
        println!("❌ Import cancelled: unsafe or invalid archive payload: {}", error);
        return;
    }
    let extraction_result = tar::Archive::new(Cursor::new(tar_payload)).unpack(&staging_dir);
    if let Err(error) = extraction_result {
        let _ = fs::remove_dir_all(&staging_dir);
        println!("❌ Import cancelled: failed to unpack project payload: {}", error);
        return;
    }
    if target_dir == Path::new(".") {
        let mut backup_paths = Vec::new();
        for entry in WalkDir::new(&staging_dir).min_depth(1) {
            let Ok(entry) = entry else { continue };
            if entry.file_type().is_file() {
                if let Ok(relative) = entry.path().strip_prefix(&staging_dir) {
                    if is_safe_relative_metadata_path(relative)
                        && !relative.starts_with(".dam")
                        && relative != Path::new(".dam/CURRENT")
                        && relative != Path::new(".dam/staging.json")
                    {
                        backup_paths.push(relative.to_path_buf());
                    }
                }
            }
        }
        match crate::core::emergency_backup::create("Before merging a project archive", &backup_paths) {
            Ok(Some(id)) => println!("Emergency backup saved as {id}. Recover with `dam recover {id}`."),
            Ok(None) => {}
            Err(error) => {
                let _ = fs::remove_dir_all(&staging_dir);
                println!("❌ Import cancelled: could not create emergency backup: {}", error);
                return;
            }
        }
    }
    if let Err(error) = merge_import_tree(&staging_dir, &target_dir) {
        let _ = fs::remove_dir_all(&staging_dir);
        println!("❌ Import incomplete: failed while copying imported files: {}", error);
        return;
    }
    let _ = fs::remove_dir_all(&staging_dir);
    if let Err(error) = restore_imported_dam_workspace(&target_dir, &meta) {
        println!("⚠️ Project files were extracted, but DAM workspace restoration failed: {}", error);
    }
    println!("Successfully extracted files to {}", target_dir.display());

    // 6. Handle Setup Commands
    // 6. Handle Setup Commands with trusted/untrusted policy
    if !meta.setup_commands.is_empty() {
        // Determine provider-allowed commands
        let allowed = providers::allowed_commands_for(&meta.provider);

        let mut trusted: Vec<String> = Vec::new();
        let mut untrusted: Vec<String> = Vec::new();

        for cmd in &meta.setup_commands {
            let mut matched = false;
            for a in &allowed {
                if cmd.trim().starts_with(a) {
                    matched = true;
                    break;
                }
            }
            if matched {
                trusted.push(cmd.clone());
            } else {
                untrusted.push(cmd.clone());
            }
        }

        println!("\nSetup Commands (provider: {})", meta.provider);
        println!("─────────────────────────────────────");
        for t in &trusted {
            println!("  ✅ Trusted : {}", t);
        }
        for u in &untrusted {
            println!("  ⚠️  Untrusted: {}", u);
        }

        // Single block: ask to run trusted commands
        if !trusted.is_empty() {
            println!("\nTrusted commands can be executed now.");
            if crate::prompts::confirm("Execute trusted commands now? (y/N): ", false, false) {
                for cmd in &trusted {
                    println!("Running: {}", cmd);
                    let status = std::process::Command::new("sh")
                        .arg("-c")
                        .arg(cmd)
                        .current_dir(&target_dir)
                        .status();
                    match status {
                        Ok(s) if s.success() => println!("  ✓ Command succeeded"),
                        Ok(s) => println!("  ❌ Command failed: exit {}",&s),
                        Err(e) => println!("  ❌ Failed to run command: {}", e),
                    }
                }
            } else {
                println!("Skipping trusted command execution.");
            }
        }

        // Always write untrusted commands to setup_untrusted.sh for review
        if !untrusted.is_empty() {
            let setup_script = target_dir.join("setup_untrusted.sh");
            let script_content = format!("#!/bin/bash\n# UNTRUSTED: Review before executing\n\n{}", untrusted.join("\n"));
            fs::write(&setup_script, script_content).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mut perms = fs::metadata(&setup_script).unwrap().permissions();
                perms.set_mode(0o750);
                let _ = fs::set_permissions(&setup_script, perms);
            }
            println!("Untrusted commands written to {}. Review before running.", setup_script.display());

            // Require explicit 'yes' to run untrusted commands immediately
            if crate::prompts::confirm_exact(
                "Type 'yes' to execute untrusted commands now, or press Enter to keep for review: ",
                "yes",
            ) {
                for cmd in &untrusted {
                    println!("Running untrusted: {}", cmd);
                    let status = std::process::Command::new("sh")
                        .arg("-c")
                        .arg(cmd)
                        .current_dir(&target_dir)
                        .status();
                    match status {
                        Ok(s) if s.success() => println!("  ✓ Command succeeded"),
                        Ok(s) => println!("  ❌ Command failed: exit {}", &s),
                        Err(e) => println!("  ❌ Failed to run command: {}", e),
                    }
                }
            } else {
                println!("Left untrusted commands in {} for manual review.", setup_script.display());
            }
        }
    }
}

fn is_safe_project_name(name: &str) -> bool {
    let path = Path::new(name);
    !name.trim().is_empty()
        && !path.is_absolute()
        && path.components().count() == 1
        && matches!(path.components().next(), Some(std::path::Component::Normal(_)))
        && !name.contains(['/', '\\'])
}

fn create_private_import_dir() -> std::io::Result<PathBuf> {
    for attempt in 0..100u32 {
        let path = std::env::temp_dir().join(format!(
            "dam-project-import-{}-{attempt}",
            std::process::id()
        ));
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        match builder.create(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "unable to allocate import staging directory"))
}

fn validate_project_tar(payload: &[u8]) -> std::io::Result<()> {
    const MAX_IMPORT_ENTRIES: usize = 200_000;
    let mut archive = tar::Archive::new(Cursor::new(payload));
    let mut count = 0usize;
    let mut expanded = 0u64;
    for entry in archive.entries()? {
        let entry = entry?;
        count += 1;
        if count > MAX_IMPORT_ENTRIES {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "archive contains too many entries"));
        }
        let path = entry.path()?;
        if path.as_os_str().is_empty()
            || path.is_absolute()
            || path.components().any(|component| !matches!(component, std::path::Component::Normal(_) | std::path::Component::CurDir))
        {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "archive contains an unsafe path"));
        }
        let kind = entry.header().entry_type();
        if !kind.is_file() && !kind.is_dir() {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "archive links and special files are not allowed"));
        }
        expanded = expanded.saturating_add(entry.size());
        if expanded > MAX_EXPANDED_PROJECT_PAYLOAD {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "archive exceeds the 2 GiB expanded-size limit"));
        }
    }
    Ok(())
}

fn decode_zstd_bounded(payload: &[u8]) -> std::io::Result<Vec<u8>> {
    let decoder = zstd::stream::read::Decoder::new(Cursor::new(payload))?;
    let mut output = Vec::new();
    decoder
        .take(MAX_EXPANDED_PROJECT_PAYLOAD + 1)
        .read_to_end(&mut output)?;
    if output.len() as u64 > MAX_EXPANDED_PROJECT_PAYLOAD {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "expanded payload exceeds 2 GiB"));
    }
    Ok(output)
}

fn merge_import_tree(source: &Path, target: &Path) -> std::io::Result<()> {
    for entry in WalkDir::new(source).min_depth(1) {
        let entry = entry.map_err(std::io::Error::other)?;
        if entry.file_type().is_symlink() {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "symbolic links are not allowed in imported archive"));
        }
        let relative = entry.path().strip_prefix(source).map_err(std::io::Error::other)?;
        if !is_safe_relative_metadata_path(relative) {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "archive path is not a safe relative path"));
        }
        let destination = target.join(relative);
        let mut ancestor = target.to_path_buf();
        for component in relative.components() {
            ancestor.push(component);
            if let Ok(metadata) = fs::symlink_metadata(&ancestor) {
                if metadata.file_type().is_symlink() {
                    return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "merge target contains a symbolic link in an imported path"));
                }
            }
        }
        if entry.file_type().is_dir() {
            fs::create_dir_all(destination)?;
        } else if entry.file_type().is_file() {
            if let Some(parent) = destination.parent() {
                fs::create_dir_all(parent)?;
            }
            if relative == Path::new(".dam/config.toml") && destination.is_file() {
                let local = fs::read_to_string(&destination)?;
                let portable = fs::read_to_string(entry.path())?;
                let merged = merge_portable_reservoir_config(&local, &portable)?;
                fs::write(destination, merged)?;
            } else if (relative == Path::new(".dam/CURRENT")
                || relative == Path::new(".dam/staging.json"))
                && destination.exists()
            {
                // Active stream and unsealed staging are local workspace state.
                continue;
            } else {
                fs::copy(entry.path(), destination)?;
            }
        }
    }
    Ok(())
}

fn restore_imported_dam_workspace(target: &Path, meta: &ProjectMetadata) -> std::io::Result<()> {
    let dam_dir = target.join(".dam");
    fs::create_dir_all(dam_dir.join("seals"))?;
    fs::create_dir_all(dam_dir.join("objects"))?;
    fs::create_dir_all(dam_dir.join("streams"))?;
    fs::create_dir_all(dam_dir.join("releases"))?;
    fs::create_dir_all(dam_dir.join("stable_versions"))?;

    let imported_config_path = dam_dir.join("config.toml");
    let current_config = fs::read_to_string(&imported_config_path).ok();
    let config = if let Some(existing) = current_config {
        validate_reservoir_config(&existing)?;
        existing
    } else {
        default_imported_reservoir_config(&meta.project_name, &meta.provider)
    };
    fs::write(&imported_config_path, config)?;

    let dam_toml = target.join("dam.toml");
    if !dam_toml.is_file() {
        let generated = providers::get_provider(&meta.provider).default_toml(&meta.project_name);
        fs::write(&dam_toml, generated)?;
        println!("Generated dam.toml using '{}' provider defaults.", meta.provider);
    }

    let current_path = dam_dir.join("CURRENT");
    if !current_path.exists() {
        let stream = meta
            .streams
            .as_ref()
            .and_then(|streams| streams.first())
            .map(String::as_str)
            .filter(|stream| is_safe_relative_metadata_path(Path::new(stream)))
            .unwrap_or("main");
        fs::write(&current_path, stream)?;
    }
    if !dam_dir.join("staging.json").exists() {
        fs::write(dam_dir.join("staging.json"), "[]")?;
    }

    let current = fs::read_to_string(&current_path).unwrap_or_else(|_| "main".to_string());
    let current = current.trim();
    if !is_safe_relative_metadata_path(Path::new(current)) || !dam_dir.join("streams").join(current).is_file() {
        let fallback = meta
            .streams
            .as_ref()
            .and_then(|streams| streams.iter().find(|stream| is_safe_relative_metadata_path(Path::new(stream))))
            .map(String::as_str)
            .unwrap_or("main");
        let fallback_stream = dam_dir.join("streams").join(fallback);
        if !fallback_stream.exists() {
            if let Some(parent) = fallback_stream.parent() {
                fs::create_dir_all(parent)?;
            }
            let stream_meta = serde_json::json!({
                "name": fallback,
                "description": "Imported project stream",
                "owner": "Unknown",
                "priority": if fallback == "main" { "High" } else { "Normal" },
                "status": "Active",
                "created_at": Utc::now().to_rfc3339(),
                "target": "main",
                "goals": [],
                "latest_seal": null
            });
            fs::write(&fallback_stream, serde_json::to_vec_pretty(&stream_meta).map_err(std::io::Error::other)?)?;
        }
        fs::write(current_path, fallback)?;
    }
    Ok(())
}

fn default_imported_reservoir_config(project_name: &str, provider: &str) -> String {
    let project_name = toml::Value::String(project_name.to_string());
    let provider = toml::Value::String(provider.to_string());
    let mut reservoir = toml::map::Map::new();
    reservoir.insert("version".into(), toml::Value::String(env!("CARGO_PKG_VERSION").to_string()));
    reservoir.insert("type".into(), toml::Value::String("native".into()));
    reservoir.insert("name".into(), project_name);
    reservoir.insert("provider".into(), provider);
    reservoir.insert("purities_overrides_impurities".into(), toml::Value::Boolean(false));
    reservoir.insert("impurities_overrides_purities".into(), toml::Value::Boolean(false));
    reservoir.insert("enforce_password_on_project_import".into(), toml::Value::Boolean(false));
    let mut root = toml::map::Map::new();
    root.insert("reservoir".into(), toml::Value::Table(reservoir));
    toml::to_string_pretty(&toml::Value::Table(root)).unwrap_or_default()
}

fn merge_portable_reservoir_config(existing: &str, portable: &str) -> std::io::Result<String> {
    let mut current: toml::Value = toml::from_str(existing).map_err(std::io::Error::other)?;
    let imported: toml::Value = toml::from_str(portable).map_err(std::io::Error::other)?;
    let imported_reservoir = imported
        .get("reservoir")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "archive config has no [reservoir] table"))?;
    let reservoir = current
        .get_mut("reservoir")
        .and_then(toml::Value::as_table_mut)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid local [reservoir] config"))?;
    for (key, value) in imported_reservoir {
        if is_portable_reservoir_setting(key) {
            reservoir.insert(key.clone(), value.clone());
        }
    }
    toml::to_string_pretty(&current).map_err(std::io::Error::other)
}

fn validate_reservoir_config(content: &str) -> std::io::Result<()> {
    let value: toml::Value = toml::from_str(content).map_err(std::io::Error::other)?;
    if value.get("reservoir").and_then(toml::Value::as_table).is_none() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "config has no [reservoir] table"));
    }
    Ok(())
}

pub fn inspect_project(file_path: &str, limit: usize) {
    let file = match File::open(file_path) {
        Ok(file) => file,
        Err(error) => {
            println!("Error: cannot open archive '{}': {}", file_path, error);
            return;
        }
    };
    let archive_size = fs::metadata(file_path).map(|metadata| metadata.len()).unwrap_or(0);
    let mut archive = match zip::ZipArchive::new(file) {
        Ok(archive) => archive,
        Err(error) => {
            println!("Error: '{}' is not a valid DAM ZIP archive: {}", file_path, error);
            return;
        }
    };

    let mut meta_json = String::new();
    let mut meta_file = match archive.by_name("metadata.json") {
        Ok(meta_file) => meta_file,
        Err(error) => {
            println!("Error: archive has no readable metadata.json: {}", error);
            return;
        }
    };
    if let Err(error) = meta_file.read_to_string(&mut meta_json) {
        println!("Error: cannot read archive metadata: {}", error);
        return;
    }
    drop(meta_file);

    let meta: ProjectMetadata = match serde_json::from_str(&meta_json) {
        Ok(meta) => meta,
        Err(error) => {
            println!("Error: archive metadata.json is invalid: {}", error);
            return;
        }
    };

    println!("\n--- DAM PROJECT ARCHIVE INSPECTION ---");
    println!("Archive             : {}", file_path);
    println!("Archive Size        : {} bytes", archive_size);
    println!("Archive Entries     : {}", archive.len());
    println!("Archive Version     : {}", meta.archive_version.unwrap_or(1));
    println!("Payload Format      : {}", meta.payload_compression.as_deref().unwrap_or(if meta.is_encrypted { "encrypted" } else { "tar.gz" }));
    println!("Project Name        : {}", meta.project_name);
    println!("Author / Exporter   : {}", if meta.author.is_empty() { "(unknown)" } else { &meta.author });
    println!("Export Timestamp    : {}", crate::commands::base_commands::settings::format_timestamp(&meta.timestamp));
    println!("Provider            : {}", meta.provider);
    println!("Profile Used        : {}", meta.profile_used);
    println!("Encrypted           : {}", meta.is_encrypted);
    let included_streams = meta.streams.as_deref().unwrap_or(&[]).join(", ");
    println!("Included Streams    : {}", if included_streams.is_empty() { "(none)" } else { &included_streams });

    println!("\nSetup Commands:");
    if meta.setup_commands.is_empty() {
        println!("  (none)");
    } else {
        for command in &meta.setup_commands {
            println!("  > {}", command);
        }
    }

    if meta.is_encrypted {
        println!("\nPayload Details:");
        println!("  Payload is encrypted. Project files and portable repository metadata require the project password to inspect.");
        println!("  Use `dam import --?` to import after providing the configured password source.");
        println!("--------------------------------------\n");
        return;
    }

    let payload = if let Ok(mut payload_file) = archive.by_name("payload.zst") {
        let mut compressed = Vec::new();
        if payload_file.read_to_end(&mut compressed).is_err() {
            println!("\nError: cannot read payload.zst");
            return;
        }
        match zstd::stream::decode_all(Cursor::new(compressed)) {
            Ok(payload) => Some(payload),
            Err(error) => {
                println!("\nError: cannot decode Zstandard payload: {}", error);
                None
            }
        }
    } else if let Ok(mut payload_file) = archive.by_name("payload.tar.gz") {
        let mut compressed = Vec::new();
        if payload_file.read_to_end(&mut compressed).is_err() {
            println!("\nError: cannot read payload.tar.gz");
            return;
        }
        let mut decoder = GzDecoder::new(Cursor::new(compressed));
        let mut payload = Vec::new();
        match decoder.read_to_end(&mut payload) {
            Ok(_) => Some(payload),
            Err(error) => {
                println!("\nError: cannot decode gzip payload: {}", error);
                None
            }
        }
    } else {
        println!("\nError: archive has no supported payload.zst or payload.tar.gz entry.");
        None
    };

    let Some(payload) = payload else {
        println!("--------------------------------------\n");
        return;
    };

    println!("Payload Size        : {} bytes (expanded)", payload.len());

    let mut tar = tar::Archive::new(Cursor::new(payload));
    let mut regular_files = Vec::new();
    let mut directories = 0usize;
    let mut seals = 0usize;
    let mut streams = Vec::new();
    let mut releases = Vec::new();
    let mut stable = Vec::new();
    let mut project_files = Vec::new();
    let mut dam_toml_value: Option<toml::Value> = None;
    let mut reservoir_config: Option<String> = None;

    match tar.entries() {
        Ok(entries) => {
            for entry in entries.flatten() {
                let Ok(path) = entry.path() else { continue };
                let path = path.to_string_lossy().replace('\\', "/");
                if entry.header().entry_type().is_dir() {
                    directories += 1;
                    continue;
                }
                if !entry.header().entry_type().is_file() { continue; }
                regular_files.push(path.clone());

                let mut mut_entry = entry;
                let mut bytes = Vec::new();
                if mut_entry.read_to_end(&mut bytes).is_err() { continue; }

                if path == "dam.toml" {
                    if let Ok(text) = String::from_utf8(bytes.clone()) {
                        dam_toml_value = toml::from_str::<toml::Value>(&text).ok();
                    }
                } else if path == ".dam/config.toml" {
                    if let Ok(text) = String::from_utf8(bytes.clone()) { reservoir_config = Some(text); }
                } else if path.starts_with(".dam/seals/") && path.ends_with(".json") {
                    seals += 1;
                } else if path.starts_with(".dam/streams/") && !path.ends_with('/') {
                    if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                        let name = value.get("name").and_then(|value| value.as_str()).unwrap_or_default().to_string();
                        if !name.is_empty() { streams.push(name); }
                    }
                } else if path.starts_with(".dam/releases/") && path.ends_with(".json") {
                    if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                        let name = value.get("name").and_then(|value| value.as_str()).or_else(|| value.get("version").and_then(|value| value.as_str())).unwrap_or_default().to_string();
                        if !name.is_empty() { releases.push(name); }
                    } else {
                        releases.push(path.rsplit('/').next().unwrap_or(&path).trim_end_matches(".json").to_string());
                    }
                } else if path.starts_with(".dam/stable_versions/") && path.ends_with(".json") {
                    if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                        let version = value.get("version").and_then(|value| value.as_str()).unwrap_or_default().to_string();
                        if !version.is_empty() { stable.push(version); }
                    }
                }

                if !path.starts_with(".dam/") && path != "dam.toml" {
                    project_files.push(path);
                }
            }
        }
        Err(error) => println!("  Warning: cannot enumerate payload entries: {}", error),
    }

    streams.sort();
    streams.dedup();
    releases.sort();
    releases.dedup();
    stable.sort();
    stable.dedup();

    println!("Payload Entries     : {} files, {} directories", regular_files.len(), directories);

    if let Some(config) = dam_toml_value {
        println!("\nProject Manifest:");
        if let Some(name) = config.get("project").and_then(|project| project.get("name")).and_then(|value| value.as_str()) {
            println!("  Name        : {}", name);
        }
        if let Some(provider) = config.get("project").and_then(|project| project.get("provider")).and_then(|value| value.as_str()) {
            println!("  Provider    : {}", provider);
        }
        if let Some(description) = config.get("project").and_then(|project| project.get("description")).and_then(|value| value.as_str()) {
            println!("  Description : {}", description);
        }
        if let Some(repository) = config.get("project").and_then(|project| project.get("github_repo")).and_then(|value| value.as_str()) {
            println!("  Repository  : {}", repository);
        }
    }

    if let Some(config) = reservoir_config {
        println!("\nPortable Reservoir:");
        print_toml_key(&config, "name", "Name");
        print_toml_key(&config, "type", "Type");
        print_toml_key(&config, "provider", "Provider");
        print_toml_key(&config, "github_repo", "Repository");
        print_toml_key(&config, "github_cred_alias", "Credential Alias");
        print_toml_key(&config, "purities_overrides_impurities", "Purities Win Conflicts");
        print_toml_key(&config, "impurities_overrides_purities", "Impurities Win Conflicts");
        print_toml_key(&config, "enforce_password_on_project_import", "Password Enforcement");
    }

    println!("\nPortable DAM State:");
    println!("  Seals           : {}", seals);
    println!("  Streams         : {}", streams.len());
    if !streams.is_empty() { println!("  Stream Names    : {}", streams.join(", ")); }
    println!("  Releases        : {}", releases.len());
    if !releases.is_empty() { println!("  Release Names   : {}", releases.join(", ")); }
    println!("  Stable Versions : {}", stable.len());
    if !stable.is_empty() { println!("  Stable Names    : {}", stable.join(", ")); }

    project_files.sort();
    project_files.dedup();
    println!("\nProject Files ({}):", project_files.len());
    if project_files.is_empty() {
        println!("  (none)");
    } else {
        for path in project_files.iter().take(limit) {
            println!("  {}", path);
        }
        if project_files.len() > limit {
            println!("  ... {} more omitted (use `dam inspect --archive FILE --limit N`)", project_files.len() - limit);
        }
    }

    println!("--------------------------------------\n");
}

fn print_toml_key(config: &str, key: &str, label: &str) {
    for line in config.lines() {
        let line = line.trim();
        if let Some((name, value)) = line.split_once('=') {
            if name.trim() == key {
                println!("  {:<19}: {}", label, value.trim().trim_matches('"'));
                return;
            }
        }
    }
}

fn get_export_streams() -> Option<Vec<String>> {
    let streams_dir = Path::new(".dam/streams");
    if !streams_dir.exists() {
        return None;
    }
    let streams = fs::read_dir(streams_dir)
        .ok()?
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect::<Vec<_>>();
    if streams.is_empty() {
        None
    } else {
        Some(streams)
    }
}

fn is_same_output_file(
    entry_path: &Path,
    clean_path: &str,
    output_filename: &str,
    output_canonical: Option<&Path>,
) -> bool {
    let normalized_output = output_filename.replace('\\', "/");
    let normalized_output = normalized_output.trim_start_matches("./");
    if clean_path == normalized_output {
        return true;
    }
    if entry_path.extension().and_then(|e| e.to_str()) == Some("dam") {
        if let (Some(target), Ok(candidate)) = (output_canonical, fs::canonicalize(entry_path)) {
            return candidate == target;
        }
    }
    false
}

fn build_profile_matcher(patterns: &[String], label: &str) -> Result<Gitignore, String> {
    let mut builder = GitignoreBuilder::new(PathBuf::from("."));
    for pattern in patterns {
        builder
            .add_line(None, pattern)
            .map_err(|error| format!("invalid {label} pattern '{pattern}': {error}"))?;
    }
    builder
        .build()
        .map_err(|error| format!("could not build {label} matcher: {error}"))
}

fn gitignore_rule_matches(matcher: &Gitignore, path: &str) -> bool {
    matches!(
        matcher.matched_path_or_any_parents(Path::new(path), false),
        Match::Ignore(_)
    )
}

fn is_allowed(path: &str, includes: &Gitignore, excludes: &Gitignore) -> bool {
    if is_sensitive_export_path(path) {
        return false;
    }
    gitignore_rule_matches(includes, path) && !gitignore_rule_matches(excludes, path)
}

fn is_sensitive_export_path(path: &str) -> bool {
    let normalized = path.replace('\\', "/");
    let lower = normalized.to_ascii_lowercase();
    let file_name = lower.rsplit('/').next().unwrap_or(&lower);
    file_name == ".env"
        || file_name.starts_with(".env.")
        || matches!(file_name, ".netrc" | ".npmrc" | ".pypirc" | "id_rsa" | "id_ed25519")
        || [".pem", ".key", ".p12", ".pfx"].iter().any(|suffix| file_name.ends_with(suffix))
        || lower.starts_with(".aws/credentials")
        || lower.starts_with(".config/gcloud/")
        || file_name.starts_with("service-account") && file_name.ends_with(".json")
}

#[cfg(test)]
mod tests {
    use super::{
        build_profile_matcher, decode_zstd_bounded, gitignore_rule_matches, is_allowed,
        is_same_output_file, is_sensitive_export_path, merge_portable_reservoir_config,
        restore_imported_dam_workspace, sanitize_reservoir_config, ProjectMetadata,
        replace_archive_atomically,
    };
    use std::fs::{self, File};
    use std::path::Path;

    #[test]
    fn skips_existing_output_archive_by_relative_name() {
        assert!(is_same_output_file(
            Path::new("./myproj.dam"),
            "myproj.dam",
            "myproj.dam",
            None,
        ));
        assert!(is_same_output_file(
            Path::new("./myproj.dam"),
            "myproj.dam",
            "./myproj.dam",
            None,
        ));
        assert!(is_same_output_file(
            Path::new("./out/myproj.dam"),
            "out/myproj.dam",
            "out\\myproj.dam",
            None,
        ));
    }

    #[test]
    fn excludes_common_secret_paths_from_all_export_profiles() {
        for path in [
            ".env",
            "config/.env.production",
            "secrets/token.pem",
            "keys/id_rsa",
            ".aws/credentials",
            ".config/gcloud/application_default_credentials.json",
            "service-account-prod.json",
        ] {
            assert!(is_sensitive_export_path(path), "should exclude {path}");
        }
        assert!(!is_sensitive_export_path("src/main.rs"));
    }

    #[test]
    fn profile_patterns_support_gitignore_wildcards_directories_and_negation() {
        let includes = build_profile_matcher(&["**/*".to_string()], "include").unwrap();
        let excludes = build_profile_matcher(
            &["build/".to_string(), "!build/keep.txt".to_string()],
            "exclude",
        )
        .unwrap();

        assert!(gitignore_rule_matches(&includes, "src/main.rs"));
        assert!(gitignore_rule_matches(&includes, "README.md"));
        assert!(gitignore_rule_matches(&excludes, "build/generated.js"));
        assert!(!gitignore_rule_matches(&excludes, "build/keep.txt"));
        assert!(is_allowed("src/main.rs", &includes, &excludes));
        assert!(!is_allowed("build/generated.js", &includes, &excludes));
        assert!(is_allowed("build/keep.txt", &includes, &excludes));
    }

    #[test]
    fn portable_reservoir_settings_exclude_local_preferences_and_secrets() {
        let config = r#"[reservoir]
version = "0.7.0"
type = "native"
name = "shared-project"
github_repo = "team/project"
github_cred_alias = "machine-token"
purities_overrides_impurities = true
enforce_password_on_project_import = true
server_mode = true
time_display = "utc"
disable_overwrite_check = true
overwrite_check_exclude = ["important.txt"]
suppress_nested_warning = true
"#;
        let portable = sanitize_reservoir_config(config).unwrap();
        let value: toml::Value = toml::from_str(&portable).unwrap();
        let reservoir = value["reservoir"].as_table().unwrap();
        assert_eq!(reservoir["name"].as_str(), Some("shared-project"));
        assert_eq!(reservoir["github_repo"].as_str(), Some("team/project"));
        assert_eq!(reservoir["purities_overrides_impurities"].as_bool(), Some(true));
        assert!(reservoir.get("github_cred_alias").is_none());
        assert!(reservoir.get("server_mode").is_none());
        assert!(reservoir.get("time_display").is_none());
        assert!(reservoir.get("disable_overwrite_check").is_none());
        assert!(reservoir.get("overwrite_check_exclude").is_none());
        assert!(reservoir.get("suppress_nested_warning").is_none());
    }

    #[test]
    fn merging_portable_config_keeps_receiving_machine_preferences() {
        let local = r#"[reservoir]
name = "old-name"
github_cred_alias = "local-alias"
server_mode = true
time_display = "utc"
disable_overwrite_check = true
"#;
        let imported = r#"[reservoir]
name = "shared-project"
github_repo = "team/shared-project"
purities_overrides_impurities = true
"#;
        let merged = merge_portable_reservoir_config(local, imported).unwrap();
        let value: toml::Value = toml::from_str(&merged).unwrap();
        let reservoir = value["reservoir"].as_table().unwrap();
        assert_eq!(reservoir["name"].as_str(), Some("shared-project"));
        assert_eq!(reservoir["github_repo"].as_str(), Some("team/shared-project"));
        assert_eq!(reservoir["github_cred_alias"].as_str(), Some("local-alias"));
        assert_eq!(reservoir["server_mode"].as_bool(), Some(true));
        assert_eq!(reservoir["time_display"].as_str(), Some("utc"));
        assert_eq!(reservoir["disable_overwrite_check"].as_bool(), Some(true));
    }

    #[test]
    fn legacy_project_import_regenerates_missing_dam_toml_and_reservoir() {
        let target = std::env::temp_dir().join(format!("dam-import-restore-{}", std::process::id()));
        let _ = fs::remove_dir_all(&target);
        fs::create_dir_all(&target).unwrap();
        let metadata = ProjectMetadata {
            archive_version: None,
            project_name: "restored-project".to_string(),
            author: "tester".to_string(),
            timestamp: "2026-12-24T00:00:00Z".to_string(),
            provider: "custom".to_string(),
            profile_used: "full".to_string(),
            setup_commands: vec![],
            is_encrypted: false,
            streams: Some(vec!["main".to_string()]),
            payload_compression: None,
        };

        restore_imported_dam_workspace(&target, &metadata).unwrap();
        assert!(target.join("dam.toml").is_file());
        assert!(target.join(".dam/config.toml").is_file());
        assert_eq!(fs::read_to_string(target.join(".dam/CURRENT")).unwrap(), "main");
        assert!(target.join(".dam/streams/main").is_file());
        let config = fs::read_to_string(target.join(".dam/config.toml")).unwrap();
        assert!(config.contains("name = \"restored-project\""));
        assert!(config.contains("provider = \"custom\""));
        fs::remove_dir_all(target).unwrap();
    }

    #[test]
    fn zstandard_payload_roundtrips_and_archive_replacement_overwrites_atomically() {
        let source = vec![b'A'; 128 * 1024];
        let compressed = zstd::stream::encode_all(std::io::Cursor::new(&source), 19).unwrap();
        assert!(compressed.len() < source.len());
        assert_eq!(decode_zstd_bounded(&compressed).unwrap(), source);

        let root = std::env::temp_dir().join(format!("dam-archive-replace-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let target = root.join("PROJECT.dam");
        let temporary = root.join(".PROJECT.dam.tmp");
        fs::write(&target, b"old archive").unwrap();
        fs::write(&temporary, b"new archive").unwrap();
        replace_archive_atomically(&temporary, &target).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"new archive");
        assert!(!temporary.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn checked_in_dam_toml_profiles_parse_and_build_matchers() {
        let config: super::DamToml = toml::from_str(include_str!("../../dam.toml"))
            .expect("checked-in dam.toml should remain valid TOML");
        for (name, profile) in config.profiles {
            let includes = build_profile_matcher(&profile.include, "include")
                .unwrap_or_else(|error| panic!("invalid include rules in {name}: {error}"));
            let excludes = build_profile_matcher(&profile.exclude, "exclude")
                .unwrap_or_else(|error| panic!("invalid exclude rules in {name}: {error}"));
            assert!(is_allowed("README.md", &includes, &excludes));
            assert!(!is_allowed(".git/config", &includes, &excludes));
        }
    }

    #[test]
    fn does_not_skip_unrelated_files() {
        assert!(!is_same_output_file(
            Path::new("./src/main.rs"),
            "src/main.rs",
            "myproj.dam",
            None,
        ));
        assert!(!is_same_output_file(
            Path::new("./other.dam"),
            "other.dam",
            "myproj.dam",
            None,
        ));
    }

    #[test]
    fn skips_existing_output_archive_by_canonical_path() {
        let temp_path = std::env::temp_dir().join("dam_issue49_test_archive.dam");
        let _ = File::create(&temp_path).expect("create temp archive");
        let canonical = fs::canonicalize(&temp_path).ok();

        assert!(is_same_output_file(
            &temp_path,
            "different/relative/view.dam",
            "some_other_form.dam",
            canonical.as_deref(),
        ));

        let _ = fs::remove_file(&temp_path);
    }
}
