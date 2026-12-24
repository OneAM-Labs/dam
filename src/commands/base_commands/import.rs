use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use rand::RngCore;
use std::time::{Duration, Instant};
use flate2::read::GzDecoder;
use flate2::write::ZlibEncoder;
use flate2::Compression;
use sha2::Digest;
use tar::Archive;
use walkdir::WalkDir;
use zip::ZipArchive;
use crate::commands::base_commands::releases::Release;

pub fn run(source: String, merge: bool, branch: Option<String>) {
    let is_url = source.starts_with("http://")
        || source.starts_with("https://")
        || source.starts_with("git://")
        || source.starts_with("git@")
        || source.contains("github.com:")
        || source.contains("gitlab.com:")
        || source.contains("bitbucket.org:");

    if is_url {
        if source.ends_with(".dam") || source.ends_with(".seal") || source.ends_with(".zip") {
            match download_url_to_temp(&source) {
                Some(path) => {
                    import_local_path(&path, merge);
                    let _ = fs::remove_file(&path);
                }
                None => println!("Error: Failed to download '{}'.", source),
            }
            return;
        }

        match clone_git_url(&source, branch.as_deref()) {
            Some(clone_path) => {
                handle_cloned_repo(&clone_path, merge);
                if merge {
                    let _ = fs::remove_dir_all(&clone_path);
                }
            }
            None => println!("Error: Could not clone repository '{}'. Ensure git is installed and the URL is correct.", source),
        }
        return;
    }

    import_local_path(Path::new(&source), merge);
}

fn import_local_path(path: &Path, merge: bool) {
    let source = path.display().to_string();
    if !path.exists() {
        println!("Error: Cannot locate path '{}'.", source);
        return;
    }

    if path.extension().is_some_and(|extension| extension == "dam") {
        let Some(source_str) = path.to_str() else {
            println!("Error: Cannot import a .dam path that is not valid UTF-8.");
            return;
        };
        crate::core::project::import_project(source_str);
        return;
    }

    let is_seal = path.extension().is_some_and(|extension| extension == "seal");
    let is_zip = path.extension().is_some_and(|extension| extension == "zip");
    if is_seal || is_zip {
        let temp_dir = match create_private_temp_dir() {
            Ok(path) => path,
            Err(error) => {
                println!("Failed to create private import staging directory: {}", error);
                return;
            }
        };

        let extraction = if is_seal {
            extract_tar_archive(path, &temp_dir).map(|()| integrate_from_temp(&temp_dir, false))
        } else {
            extract_zip_archive(path, &temp_dir).map(|()| integrate_from_temp(&temp_dir, true))
        };
        let _ = fs::remove_dir_all(&temp_dir);
        match extraction {
            Ok(()) => println!("Successfully imported from '{}'.", source),
            Err(error) => println!("Import archive rejected: {}", error),
        }
        return;
    }

    if path.is_dir() {
        if merge && Path::new(".dam").exists() {
            if prompt_yes("Merge this directory into the current project? (Y/n): ") {
                if let Err(error) = copy_directory_contents(path, Path::new(".")) {
                    println!("Failed to merge directory contents: {}", error);
                    return;
                }
                if prompt_yes("Convert merged files into the current DAM reservoir now? (Y/n): ") {
                    if let Err(error) = create_or_update_dam_repo(Path::new("."), true, Some("main")) {
                        println!("Failed to convert merged files into DAM: {}", error);
                    }
                }
                println!("Merged repository contents into current project.");
                return;
            }
        }

        if prompt_yes(&format!("Convert the directory at '{}' into a DAM reservoir? (Y/n): ", source)) {
            match create_or_update_dam_repo(path, false, Some("main")) {
                Ok(()) => println!("Converted directory to DAM at {}.", source),
                Err(error) => println!("Failed to convert directory '{}': {}", source, error),
            }
        } else {
            println!("Directory is available at {}. No DAM conversion performed.", source);
        }
        return;
    }

    println!("Unsupported import source. Use a directory, .dam, .seal, or .zip path.");
}

fn download_url_to_temp(url: &str) -> Option<PathBuf> {
    const MAX_DOWNLOAD_BYTES: u64 = 256 * 1024 * 1024;
    let client = match reqwest::blocking::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(15))
        .timeout(std::time::Duration::from_secs(120))
        .build()
    {
        Ok(client) => client,
        Err(e) => {
            println!("Failed to configure download client: {}", e);
            return None;
        }
    };

    let response = match client.get(url).send() {
        Ok(r) => r,
        Err(e) => {
            println!("Download request failed: {}", e);
            return None;
        }
    };

    if !response.status().is_success() {
        println!("Download failed with status: {}", response.status());
        return None;
    }

    if response.content_length().is_some_and(|length| length > MAX_DOWNLOAD_BYTES) {
        println!("Download exceeds the 256 MiB size limit.");
        return None;
    }

    let suffix = [".dam", ".seal", ".zip"]
        .into_iter()
        .find(|suffix| url.ends_with(suffix))
        .unwrap_or(".tmp");
    let (temp_path, mut file) = match create_private_temp_file(suffix) {
        Ok(file) => file,
        Err(e) => {
            println!("Failed to create a private temporary file: {}", e);
            return None;
        }
    };

    let mut limited_response = response.take(MAX_DOWNLOAD_BYTES + 1);
    let copied = match io::copy(&mut limited_response, &mut file) {
        Ok(copied) => copied,
        Err(e) => {
            println!("Failed to read or write downloaded content: {}", e);
            drop(file);
            let _ = fs::remove_file(&temp_path);
            return None;
        }
    };
    if copied > MAX_DOWNLOAD_BYTES {
        println!("Download exceeds the 256 MiB size limit.");
        drop(file);
        let _ = fs::remove_file(&temp_path);
        return None;
    }

    Some(temp_path)
}

fn create_private_temp_file(suffix: &str) -> io::Result<(PathBuf, File)> {
    create_private_file_in(&env::temp_dir(), suffix)
}

fn create_private_file_in(directory: &Path, suffix: &str) -> io::Result<(PathBuf, File)> {
    for _ in 0..10 {
        let mut random = [0u8; 16];
        rand::rngs::OsRng.fill_bytes(&mut random);
        let name = format!("dam-import-{}{}", random.iter().map(|b| format!("{b:02x}")).collect::<String>(), suffix);
        let path = directory.join(name);
        let mut options = OpenOptions::new();
        options.write(true).read(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "could not allocate a unique temporary file"))
}

fn create_private_temp_dir() -> io::Result<PathBuf> {
    for _ in 0..10 {
        let mut random = [0u8; 16];
        rand::rngs::OsRng.fill_bytes(&mut random);
        let name = format!("dam-import-{}", random.iter().map(|b| format!("{b:02x}")).collect::<String>());
        let path = env::temp_dir().join(name);
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        match builder.create(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "could not allocate a unique staging directory"))
}

const MAX_ARCHIVE_ENTRIES: usize = 100_000;
const MAX_ARCHIVE_EXPANDED_BYTES: u64 = 1024 * 1024 * 1024;

fn validate_archive_path(name: &str) -> io::Result<()> {
    let path = Path::new(name);
    if name.is_empty()
        || name.contains('\\')
        || name.contains(':')
        || path.is_absolute()
        || path.components().any(|component| !matches!(component, std::path::Component::Normal(_) | std::path::Component::CurDir))
    {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "archive contains an unsafe path"));
    }
    Ok(())
}

fn extract_tar_archive(path: &Path, destination: &Path) -> io::Result<()> {
    let file = File::open(path)?;
    let decoder = GzDecoder::new(file);
    let mut archive = Archive::new(decoder);
    let mut count = 0usize;
    let mut expanded = 0u64;
    for entry in archive.entries()? {
        let entry = entry?;
        count += 1;
        if count > MAX_ARCHIVE_ENTRIES {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "archive has too many entries"));
        }
        let entry_path = entry.path()?;
        let path_name = entry_path.to_str().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "archive path is not valid UTF-8"))?;
        validate_archive_path(path_name)?;
        let kind = entry.header().entry_type();
        if !kind.is_file() && !kind.is_dir() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "archive links and special files are not allowed"));
        }
        expanded = expanded.saturating_add(entry.size());
        if expanded > MAX_ARCHIVE_EXPANDED_BYTES {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "archive exceeds the 1 GiB expanded-size limit"));
        }
    }

    let file = File::open(path)?;
    Archive::new(GzDecoder::new(file)).unpack(destination)
}

fn extract_zip_archive(path: &Path, destination: &Path) -> io::Result<()> {
    let file = File::open(path)?;
    let mut archive = ZipArchive::new(file).map_err(io::Error::other)?;
    let mut expanded = 0u64;
    if archive.len() > MAX_ARCHIVE_ENTRIES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "archive has too many entries"));
    }
    for index in 0..archive.len() {
        let entry = archive.by_index(index).map_err(io::Error::other)?;
        validate_archive_path(entry.name())?;
        let file_type = entry.unix_mode().unwrap_or(0) & 0o170000;
        if file_type != 0 && file_type != 0o100000 && file_type != 0o040000 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "archive links and special files are not allowed"));
        }
        expanded = expanded.saturating_add(entry.size());
        if expanded > MAX_ARCHIVE_EXPANDED_BYTES {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "archive exceeds the 1 GiB expanded-size limit"));
        }
    }

    let file = File::open(path)?;
    let mut archive = ZipArchive::new(file).map_err(io::Error::other)?;
    archive.extract(destination).map_err(io::Error::other)
}

fn git_repo_name_from_url(url: &str) -> String {
    let trimmed = url.trim_end_matches('/');
    let last_segment = if let Some(pos) = trimmed.rfind('/') {
        &trimmed[pos + 1..]
    } else if let Some(pos) = trimmed.rfind(':') {
        &trimmed[pos + 1..]
    } else {
        trimmed
    };
    let name = last_segment.trim_end_matches(".git");
    if name.is_empty()
        || name == "."
        || name == ".."
        || !name.chars().all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.'))
    {
        "imported-repo".to_string()
    } else {
        name.to_string()
    }
}

fn unique_clone_target(repo_name: &str) -> PathBuf {
    let mut target = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    target.push(repo_name);
    let mut suffix = 1;
    while target.exists() {
        target = env::current_dir().unwrap_or_else(|_| PathBuf::from(".")).join(format!("{}_import_{}", repo_name, suffix));
        suffix += 1;
    }
    target
}

fn is_git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

fn clone_git_url(url: &str, branch: Option<&str>) -> Option<PathBuf> {
    if !is_git_available() {
        println!("Git is not available in your PATH. Git-backed import is unsupported in this environment.");
        println!("Please use a `.dam`, `.seal`, or `.zip` archive instead, or install Git and retry.");
        return None;
    }

    let repo_name = git_repo_name_from_url(url);
    let clone_path = unique_clone_target(&repo_name);

    let mut cmd = Command::new("git");
    cmd.arg("clone").arg("--no-single-branch");
    if let Some(br) = branch {
        cmd.arg("--branch").arg(br);
    }
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "Never")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .arg("--config")
        .arg("http.connectTimeout=15")
        .arg("--config")
        .arg("http.lowSpeedLimit=1000")
        .arg("--config")
        .arg("http.lowSpeedTime=30")
        .arg(url)
        .arg(&clone_path);

    println!("Cloning {} into {}...", url, clone_path.display());
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            println!("Failed to execute git: {}", e);
            return None;
        }
    };
    let deadline = Instant::now() + Duration::from_secs(300);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Some(clone_path),
            Ok(Some(status)) => {
                println!("Git clone failed with status {}.", status);
                let _ = fs::remove_dir_all(&clone_path);
                return None;
            }
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(200)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = fs::remove_dir_all(&clone_path);
                println!("Git clone timed out after 300 seconds.");
                return None;
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = fs::remove_dir_all(&clone_path);
                println!("Failed while waiting for Git clone: {}", error);
                return None;
            }
        }
    }
}

fn handle_cloned_repo(clone_path: &Path, merge: bool) {
    let repo_dir = clone_path;
    if merge && Path::new(".dam").exists() {
        if prompt_yes("Merge cloned repository into current project? (Y/n): ") {
            if let Err(error) = copy_directory_contents(repo_dir, Path::new(".")) {
                println!("Failed to merge cloned repository contents: {}", error);
                return;
            }
            if prompt_yes("Convert merged files into the current DAM reservoir now? (Y/n): ") {
                if let Err(error) = create_or_update_dam_repo(Path::new("."), true, Some("main")) {
                    println!("Failed to convert merged files into DAM: {}", error);
                }
            }
            return;
        }
    }

    if prompt_yes(&format!("Convert cloned repository at '{}' into a DAM reservoir? (Y/n): ", repo_dir.display())) {
        match convert_git_repo_to_dam(repo_dir) {
            Ok(()) => println!("Converted cloned repository to DAM at {}.", repo_dir.display()),
            Err(error) => println!("Failed to convert cloned repository at '{}': {}", repo_dir.display(), error),
        }
    } else {
        println!("Cloned repository is available at {}.", repo_dir.display());
    }
}

fn convert_git_repo_to_dam(repo_dir: &Path) -> io::Result<()> {
    let mut branches = Vec::new();
    let mut tags = Vec::new();

    let branch_output = Command::new("git")
        .current_dir(repo_dir)
        .args(["for-each-ref", "--format=%(refname:short)", "refs/heads", "refs/remotes/origin"])
        .output()
        .ok();

    if let Some(output) = branch_output {
        if output.status.success() {
            let stdout = String::from_utf8_lossy(&output.stdout);
            for line in stdout.lines() {
                let branch = line.trim();
                if branch.is_empty() || branch == "HEAD" || branch.starts_with("origin/HEAD") {
                    continue;
                }
                let clean = branch.trim_start_matches("origin/");
                if !branches.contains(&clean.to_string()) {
                    branches.push(clean.to_string());
                }
            }
        }
    }

    let tag_output = Command::new("git")
        .current_dir(repo_dir)
        .args(["tag", "--list"])
        .output()
        .ok();
    if let Some(output) = tag_output {
        if output.status.success() {
            let stdout = String::from_utf8_lossy(&output.stdout);
            for line in stdout.lines() {
                let tag = line.trim();
                if !tag.is_empty() {
                    tags.push(tag.to_string());
                }
            }
        }
    }

    if branches.is_empty() {
        if let Ok(output) = Command::new("git")
            .current_dir(repo_dir)
            .args(["branch", "--show-current"])
            .output()
        {
            let current = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if output.status.success() && !current.is_empty() {
                branches.push(current);
            }
        }
        if branches.is_empty() {
            return Err(io::Error::new(io::ErrorKind::NotFound, "Git clone contains no importable branches"));
        }
    }

    let default_branch = branches
        .iter()
        .find(|b| b.as_str() == "main" || b.as_str() == "master")
        .cloned()
        .unwrap_or_else(|| branches[0].clone());

    let mut created_streams = Vec::new();
    for branch in &branches {
        let branch_name = branch.trim();
        let checkout = Command::new("git")
            .current_dir(repo_dir)
            .args(["checkout", "-q", branch_name])
            .status();
        if !matches!(checkout, Ok(status) if status.success()) {
            eprintln!("Warning: skipping Git branch '{}' because it could not be checked out.", branch_name);
            continue;
        }

        let stream_name = branch_name.trim_start_matches("origin/");
        let existing = !created_streams.is_empty();
        create_or_update_dam_repo(repo_dir, existing, Some(stream_name))?;
        created_streams.push(stream_name.to_string());
    }

    if created_streams.is_empty() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "none of the cloned Git branches could be checked out"));
    }

    let _ = Command::new("git")
        .current_dir(repo_dir)
        .args(["checkout", "-q", &default_branch])
        .status();

    let current_stream = if created_streams.contains(&default_branch) {
        default_branch.clone()
    } else {
        created_streams.first().cloned().unwrap_or_else(|| "main".to_string())
    };

    write_import_file(&repo_dir.join(".dam/CURRENT"), current_stream.as_bytes())?;
    // Write stream metadata files into the imported repository's .dam/streams directory
    let _ = fs::create_dir_all(repo_dir.join(".dam/streams"));
    for stream_name in &created_streams {
        let meta_path = repo_dir.join(".dam/streams").join(stream_name);

        // Try to load existing meta from the imported repo, otherwise build a new one
        let mut meta = if let Ok(content) = fs::read_to_string(&meta_path) {
            serde_json::from_str::<crate::commands::stream::StreamMeta>(&content).unwrap_or_default()
        } else {
            crate::commands::stream::StreamMeta::default()
        };

        meta.name = stream_name.to_string();
        meta.target = Some("main".to_string());
        meta.description = Some(format!("Imported Git branch '{}' as DAM stream", stream_name));
        meta.status = "Active".to_string();
        meta.owner = std::env::var("USER").unwrap_or_else(|_| "Unknown".to_string());
        meta.created_at = chrono::Utc::now().to_rfc3339();

        write_json_file(&meta_path, &meta)?;
    }

    // Read active stream meta from the imported repo, not the caller CWD
    let active_meta_path = repo_dir.join(format!(".dam/streams/{}", current_stream));
    let default_seal = if let Ok(content) = fs::read_to_string(active_meta_path) {
        if let Ok(meta) = serde_json::from_str::<crate::commands::stream::StreamMeta>(&content) {
            meta.latest_seal.clone()
        } else { None }
    } else { None };

    if !tags.is_empty() {
        fs::create_dir_all(repo_dir.join(".dam/releases"))?;
    }

    for tag in &tags {
        let release = Release {
            name: tag.clone(),
            version: tag.clone(),
            description: Some(format!("Imported Git tag '{}' from repository import", tag)),
            tags: vec!["git-tag".to_string()],
            created_at: chrono::Utc::now().to_rfc3339(),
            seal_id: default_seal.clone().unwrap_or_else(|| "seal_import_tag".to_string()),
            stream: current_stream.clone(),
        };

        let release_path = repo_dir.join(".dam/releases").join(format!("{}.json", tag));
        write_json_file(&release_path, &release)?;
    }

    let _ = Command::new("git")
        .current_dir(repo_dir)
        .args(["checkout", "-q", &current_stream])
        .status();

    if let Err(error) = ensure_imported_dam_toml(repo_dir) {
        eprintln!("Warning: could not generate dam.toml for imported Git repository: {}", error);
    }

    Ok(())
}

fn infer_project_provider(repo_dir: &Path) -> &'static str {
    if repo_dir.join("pubspec.yaml").is_file() {
        "flutter"
    } else if repo_dir.join("firebase.json").is_file() {
        "firebase"
    } else if repo_dir.join("Cargo.toml").is_file() {
        "rust"
    } else if repo_dir.join("package.json").is_file() {
        "js"
    } else if repo_dir.join("pyproject.toml").is_file() || repo_dir.join("requirements.txt").is_file() {
        "python"
    } else {
        "custom"
    }
}

fn ensure_imported_dam_toml(repo_dir: &Path) -> io::Result<()> {
    let path = repo_dir.join("dam.toml");
    if path.exists() {
        return Ok(());
    }
    let project_name = repo_dir
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.trim().is_empty())
        .unwrap_or("imported-project");
    let provider_name = infer_project_provider(repo_dir);
    let contents = crate::providers::get_provider(provider_name).default_toml(project_name);
    fs::write(path, contents)
}

fn write_json_file<T: serde::Serialize>(path: &Path, value: &T) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        ensure_import_directory(parent)?;
    }
    let content = serde_json::to_vec_pretty(value).map_err(io::Error::other)?;
    write_import_file(path, &content)
}

fn write_import_file(path: &Path, content: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        ensure_import_directory(parent)?;
    }
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => {}
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{} exists but is not a regular file", path.display()),
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let mut file = OpenOptions::new().write(true).create(true).truncate(true).open(path)?;
    file.write_all(content)
}

fn prompt_yes(question: &str) -> bool {
    print!("{}", question);
    if let Err(error) = io::stdout().flush() {
        eprintln!("Could not display import prompt: {}", error);
        return false;
    }
    let mut input = String::new();
        let _ = crate::prompts::read_line(&mut input);
    let trimmed = input.trim().to_lowercase();
        trimmed.eq_ignore_ascii_case("y") || trimmed.eq_ignore_ascii_case("yes")
}

fn copy_directory_contents(src: &Path, dst: &Path) -> io::Result<()> {
    for entry in WalkDir::new(src) {
        let entry = entry.map_err(io::Error::other)?;
        let path = entry.path();
        let rel = path.strip_prefix(src).map_err(io::Error::other)?;

        if rel.as_os_str().is_empty() {
            continue;
        }
        if rel.starts_with(".git") || rel.starts_with(".dam") || entry.file_type().is_symlink() {
            continue;
        }

        let dest_path = dst.join(rel);
        if entry.file_type().is_dir() {
            fs::create_dir_all(&dest_path)?;
            continue;
        }

        if let Some(parent) = dest_path.parent() {
            fs::create_dir_all(parent)?;
        }

        fs::copy(path, &dest_path)?;
    }
    Ok(())
}

fn ensure_import_directory(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_dir() => Ok(()),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} exists but is not a real directory", path.display()),
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let parent = path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            ensure_import_directory(parent)?;
            match fs::create_dir(path) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    ensure_import_directory(path)
                }
                Err(error) => Err(error),
            }
        }
        Err(error) => Err(error),
    }
}

fn store_compressed_object(source: &Path, objects_dir: &Path) -> io::Result<String> {
    let (temp_path, temp_file) = create_private_file_in(objects_dir, ".tmp")?;
    let result = (|| {
        let mut source_file = File::open(source)?;
        let mut encoder = ZlibEncoder::new(temp_file, Compression::default());
        let mut hasher = sha2::Sha256::new();
        let mut buffer = [0u8; 64 * 1024];
        loop {
            let bytes_read = source_file.read(&mut buffer)?;
            if bytes_read == 0 {
                break;
            }
            hasher.update(&buffer[..bytes_read]);
            encoder.write_all(&buffer[..bytes_read])?;
        }
        encoder.finish()?;
        let hash = format!("{:x}", hasher.finalize());
        let object_path = objects_dir.join(&hash);
        if let Ok(metadata) = fs::symlink_metadata(&object_path) {
            if !metadata.file_type().is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{} exists but is not a regular object file", object_path.display()),
                ));
            }
            fs::remove_file(&temp_path)?;
        } else {
            fs::rename(&temp_path, object_path)?;
        }
        Ok(hash)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp_path);
    }
    result
}

fn create_or_update_dam_repo(target: &Path, existing: bool, stream_name: Option<&str>) -> io::Result<()> {
    let stream_label = stream_name.unwrap_or("main");
    let dam_dir = target.join(".dam");
    ensure_import_directory(&dam_dir)?;
    ensure_import_directory(&dam_dir.join("seals"))?;
    ensure_import_directory(&dam_dir.join("objects"))?;
    ensure_import_directory(&dam_dir.join("streams"))?;

    let config_path = dam_dir.join("config.toml");
    if let Ok(metadata) = fs::symlink_metadata(&config_path) {
        if !metadata.file_type().is_file() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "DAM config path is not a regular file"));
        }
    }

    if !config_path.exists() {
        write_import_file(&dam_dir.join("CURRENT"), stream_label.as_bytes())?;

        let config = format!(r#"[reservoir]
version = "{}"
type = "native"
name = "{}"
suppress_nested_warning = false
purities_overrides_impurities = false
impurities_overrides_purities = false
enforce_password_on_project_import = false
disable_overwrite_check = false
server_mode = false
time_display = "local"
overwrite_check_exclude = []
"#, env!("CARGO_PKG_VERSION"), target.file_name().and_then(|n| n.to_str()).unwrap_or("imported-project"));
        write_import_file(&config_path, config.as_bytes())?;
    }

    let mut files_meta = Vec::new();
    let mut id_hasher = sha2::Sha256::new();
    for entry in WalkDir::new(target) {
        let entry = entry.map_err(io::Error::other)?;
        let path = entry.path();
        let rel = path.strip_prefix(target).map_err(io::Error::other)?;

        if rel.as_os_str().is_empty() {
            continue;
        }
        if rel.starts_with(".dam") || rel.starts_with(".git") {
            continue;
        }

        if entry.file_type().is_symlink() {
            eprintln!("Warning: skipping symbolic link during import: {}", path.display());
            continue;
        }
        if entry.file_type().is_dir() {
            continue;
        }

        let hash = store_compressed_object(path, &dam_dir.join("objects"))?;

        let path_str = rel.to_string_lossy().replace("\\", "/");
        id_hasher.update(path_str.as_bytes());
        id_hasher.update(hash.as_bytes());

        files_meta.push(crate::commands::base_commands::seal::FileEntry {
            path: path_str,
            hash,
            is_dir: false,
        });
    }

    let id_hash = format!("{:x}", id_hasher.finalize());
    let seal_id = format!("seal_import_{}_{}", stream_label, &id_hash[..8]);
    let message = if existing {
        format!("Imported repository branch '{}' into existing DAM reservoir.", stream_label)
    } else {
        format!("Converted repository branch '{}' into a new DAM reservoir.", stream_label)
    };
    let timestamp = chrono::Utc::now().to_rfc3339();

    let parents = if existing {
        let stream_meta_path = dam_dir.join("streams").join(stream_label);
        let latest_seal = fs::read_to_string(stream_meta_path)
            .ok()
            .and_then(|content| serde_json::from_str::<crate::commands::stream::StreamMeta>(&content).ok())
            .and_then(|meta| meta.latest_seal);
        if let Some(latest) = latest_seal {
            vec![latest.clone()]
        } else {
            vec![]
        }
    } else {
        vec![]
    };

    let seal = crate::commands::base_commands::seal::Seal {
        id: seal_id.clone(),
        message,
        timestamp,
        files: files_meta,
        stream: stream_label.to_string(),
        parents,
    };

    write_json_file(&dam_dir.join("seals").join(format!("{}.json", seal_id)), &seal)?;
    let stream_path = dam_dir.join("streams").join(stream_label);

    // Write stream metadata into the target repository rather than the current CWD.
    // Construct a StreamMeta and write it to <target>/.dam/streams/<stream_label>
    let stream_meta = crate::commands::stream::StreamMeta {
        name: stream_label.to_string(),
        description: Some(format!("Imported Git branch '{}' as DAM stream", stream_label)),
        owner: std::env::var("USER").unwrap_or_else(|_| "Unknown".to_string()),
        priority: if stream_label == "main" { "High".to_string() } else { "Normal".to_string() },
        status: "Active".to_string(),
        created_at: chrono::Utc::now().to_rfc3339(),
        target: Some("main".to_string()),
        goals: vec![],
        notes: None,
        latest_seal: Some(seal_id.clone()),
        last_synced_at: None,
        last_sync_action: None,
        last_sync_remote: None,
    };

    write_json_file(&stream_path, &stream_meta)?;
    write_import_file(&dam_dir.join("staging.json"), b"[]")?;

    println!("Created DAM seal {} for imported repository branch '{}'.", seal_id, stream_label);
    Ok(())
}

fn integrate_from_temp(temp_dir: &Path, compress_objects: bool) {
    for entry in fs::read_dir(temp_dir).unwrap().flatten() {
        let name = entry.file_name().into_string().unwrap();

        if name == "streams" {
            let _ = fs::create_dir_all(".dam/streams");
            for s in fs::read_dir(entry.path()).unwrap().flatten() {
                let dest = Path::new(".dam/streams").join(s.file_name());
                let _ = fs::copy(s.path(), dest);
            }
            continue;
        }

        if name == "releases" {
            let _ = fs::create_dir_all(".dam/releases");
            for r in fs::read_dir(entry.path()).unwrap().flatten() {
                let dest = Path::new(".dam/releases").join(r.file_name());
                let _ = fs::copy(r.path(), dest);
            }
            continue;
        }

        if name.ends_with(".json") {
            // Try to determine whether this JSON is a Seal or a Release
            if let Ok(content) = fs::read_to_string(entry.path()) {
                if serde_json::from_str::<crate::commands::base_commands::seal::Seal>(&content).is_ok() {
                    let _ = fs::create_dir_all(".dam/seals");
                    let _ = fs::copy(entry.path(), Path::new(".dam/seals").join(&name));
                    continue;
                }
                if serde_json::from_str::<crate::commands::base_commands::releases::Release>(&content).is_ok() {
                    let _ = fs::create_dir_all(".dam/releases");
                    let _ = fs::copy(entry.path(), Path::new(".dam/releases").join(&name));
                    continue;
                }
            }
            // Fallback: copy into seals
            let _ = fs::create_dir_all(".dam/seals");
            let _ = fs::copy(entry.path(), Path::new(".dam/seals").join(&name));
        } else if name == "objects" && !compress_objects {
            for obj in fs::read_dir(entry.path()).unwrap().flatten() {
                let dest = Path::new(".dam/objects").join(obj.file_name());
                if !dest.exists() {
                    fs::copy(obj.path(), dest).unwrap();
                }
            }
        }
    }

    if compress_objects {
        if let Some(json_file) = fs::read_dir(temp_dir).unwrap().flatten().find(|e| e.file_name().to_string_lossy().ends_with(".json")) {
            let meta_content = fs::read_to_string(json_file.path()).unwrap();
            if let Ok(seal) = serde_json::from_str::<crate::commands::base_commands::seal::Seal>(&meta_content) {
                for file_meta in seal.files {
                    if !file_meta.is_dir {
                        let extracted_raw_file = temp_dir.join(&file_meta.path);
                        if extracted_raw_file.exists() {
                            let dest_obj = Path::new(".dam/objects").join(&file_meta.hash);
                            if !dest_obj.exists() {
                                let mut raw = File::open(extracted_raw_file).unwrap();
                                let compressed_file = File::create(dest_obj).unwrap();
                                let mut encoder = ZlibEncoder::new(compressed_file, Compression::default());
                                io::copy(&mut raw, &mut encoder).unwrap();
                                encoder.finish().unwrap();
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_paths_allow_normal_and_current_directory_components_only() {
        assert!(validate_archive_path("dam/seals/seal.json").is_ok());
        assert!(validate_archive_path("./dam/seals/seal.json").is_ok());
        for unsafe_path in ["", "../outside", "dam/../../outside", "/absolute", "C:/outside", "dam\\outside"] {
            assert!(validate_archive_path(unsafe_path).is_err(), "accepted unsafe path: {unsafe_path}");
        }
    }

    #[test]
    fn git_repo_names_cannot_escape_the_import_directory() {
        assert_eq!(git_repo_name_from_url("https://example.com/team/project.git"), "project");
        assert_eq!(git_repo_name_from_url("git@example.com:team/project.git"), "project");
        assert_eq!(git_repo_name_from_url("https://example.com/team/project?.git"), "imported-repo");
    }

    #[test]
    fn git_import_generates_missing_project_manifest_without_overwriting_existing_one() {
        let root = create_private_temp_dir().unwrap();
        fs::write(root.join("package.json"), "{}\n").unwrap();
        assert_eq!(infer_project_provider(&root), "js");
        ensure_imported_dam_toml(&root).unwrap();
        let generated = fs::read_to_string(root.join("dam.toml")).unwrap();
        assert!(generated.contains("provider = \"js\""));

        fs::write(root.join("dam.toml"), "custom project configuration\n").unwrap();
        ensure_imported_dam_toml(&root).unwrap();
        assert_eq!(fs::read_to_string(root.join("dam.toml")).unwrap(), "custom project configuration\n");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn imported_file_objects_are_hashed_and_compressed_without_buffering_whole_file() {
        let root = create_private_temp_dir().unwrap();
        let source = root.join("source.bin");
        let objects = root.join("objects");
        fs::create_dir(&objects).unwrap();
        fs::write(&source, b"streamed object contents").unwrap();

        let hash = store_compressed_object(&source, &objects).unwrap();
        let compressed = File::open(objects.join(&hash)).unwrap();
        let mut decoded = Vec::new();
        flate2::read::ZlibDecoder::new(compressed).read_to_end(&mut decoded).unwrap();
        assert_eq!(decoded, b"streamed object contents");

        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn imported_metadata_writer_rejects_symlink_targets() {
        use std::os::unix::fs::symlink;

        let root = create_private_temp_dir().unwrap();
        let external = root.join("external.txt");
        let linked = root.join("linked.txt");
        fs::write(&external, "unchanged").unwrap();
        symlink(&external, &linked).unwrap();

        assert!(write_import_file(&linked, b"must not follow the link").is_err());
        assert_eq!(fs::read_to_string(external).unwrap(), "unchanged");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn private_import_temporary_files_are_unique_and_owner_only() {
        let (first_path, first_file) = create_private_temp_file(".zip").unwrap();
        let (second_path, second_file) = create_private_temp_file(".zip").unwrap();
        assert_ne!(first_path, second_path);
        assert!(first_path.file_name().unwrap().to_string_lossy().ends_with(".zip"));
        drop((first_file, second_file));
        fs::remove_file(first_path).unwrap();
        fs::remove_file(second_path).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let (path, file) = create_private_temp_file(".tmp").unwrap();
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
            drop(file);
            fs::remove_file(path).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn private_import_staging_directories_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let path = create_private_temp_dir().unwrap();
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o700);
        fs::remove_dir(path).unwrap();
    }

    #[test]
    fn zip_import_rejects_traversal_before_writing_outside_staging() {
        let root = create_private_temp_dir().unwrap();
        let staging = root.join("staging");
        fs::create_dir(&staging).unwrap();
        let (archive_path, archive_file) = create_private_temp_file(".zip").unwrap();
        let mut writer = zip::ZipWriter::new(archive_file);
        writer.start_file("../escaped.txt", zip::write::FileOptions::default()).unwrap();
        writer.write_all(b"must not be extracted").unwrap();
        writer.finish().unwrap();

        assert!(extract_zip_archive(&archive_path, &staging).is_err());
        assert!(!root.join("escaped.txt").exists());

        fs::remove_file(archive_path).unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn tar_import_rejects_symlink_members() {
        let root = create_private_temp_dir().unwrap();
        let archive_path = root.join("link.seal");
        let file = File::create(&archive_path).unwrap();
        let encoder = flate2::write::GzEncoder::new(file, Compression::default());
        let mut builder = tar::Builder::new(encoder);
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        header.set_mode(0o777);
        header.set_link_name("../outside").unwrap();
        header.set_cksum();
        builder.append_data(&mut header, "link", io::empty()).unwrap();
        builder.into_inner().unwrap().finish().unwrap();

        let staging = root.join("staging");
        fs::create_dir(&staging).unwrap();
        assert!(extract_tar_archive(&archive_path, &staging).is_err());
        assert!(!root.join("outside").exists());

        fs::remove_dir_all(root).unwrap();
    }
}