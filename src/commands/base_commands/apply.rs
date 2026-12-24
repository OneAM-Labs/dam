use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::collections::HashSet;
use std::collections::HashMap;
use std::time::UNIX_EPOCH;
use serde_json;
use serde::{Deserialize, Serialize};
use crate::commands::seal;
use crate::commands::stream;
use crate::commands::base_commands::settings::get_toml_val;
use chrono::{DateTime, FixedOffset};
use flate2::read::ZlibDecoder;
use sha2::{Digest, Sha256};

struct PreparedEntry {
    target: PathBuf,
    contents: Option<Vec<u8>>,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
struct HashCacheEntry {
    hash: String,
    mtime: i64,
    size: u64,
}

fn cache_path() -> &'static str {
    ".dam/hash_cache.json"
}

fn load_hash_cache() -> HashMap<String, HashCacheEntry> {
    if let Ok(s) = fs::read_to_string(cache_path()) {
        if let Ok(map) = serde_json::from_str(&s) {
            return map;
        }
    }
    HashMap::new()
}

fn save_hash_cache(map: &HashMap<String, HashCacheEntry>) {
    if let Ok(s) = serde_json::to_string_pretty(map) {
        let _ = fs::create_dir_all(".dam");
        let _ = fs::write(cache_path(), s);
    }
}

fn hash_file_with_cache(path: &Path, cache: &mut HashMap<String, HashCacheEntry>) -> Option<String> {
    let meta = path.metadata().ok()?;
    let mtime = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs() as i64;
    let size = meta.len();
    let key = path.to_string_lossy().to_string();

    let mut file = File::open(path).ok()?;
    let mut hasher = Sha256::new();
    io::copy(&mut file, &mut hasher).ok()?;
    let computed = format!("{:x}", hasher.finalize());

    cache.insert(key, HashCacheEntry { hash: computed.clone(), mtime, size });
    Some(computed)
}

fn prepare_seal_entries(seal: &seal::Seal) -> Result<Vec<PreparedEntry>, String> {
    let root = std::env::current_dir().map_err(|error| error.to_string())?;
    let canonical_root = fs::canonicalize(&root).map_err(|error| error.to_string())?;
    let mut seen = HashSet::new();
    let mut prepared = Vec::with_capacity(seal.files.len());

    for entry in &seal.files {
        let relative = Path::new(&entry.path);
        if relative.as_os_str().is_empty()
            || relative.is_absolute()
            || relative.components().any(|component| {
                matches!(component, Component::ParentDir | Component::RootDir | Component::Prefix(_))
            })
        {
            return Err(format!("unsafe path '{}' is not a relative workspace path", entry.path));
        }
        if relative
            .components()
            .next()
            .is_some_and(|component| component.as_os_str() == ".dam")
        {
            return Err(format!("refusing to overwrite DAM metadata at '{}'", entry.path));
        }
        if !seen.insert(relative.to_path_buf()) {
            return Err(format!("duplicate workspace path '{}'", entry.path));
        }

        let target = root.join(relative);
        let mut existing = target.as_path();
        let canonical_existing = loop {
            if fs::symlink_metadata(existing).is_ok() {
                break fs::canonicalize(existing)
                    .map_err(|_| format!("cannot safely resolve '{}'", entry.path))?;
            }
            existing = existing
                .parent()
                .ok_or_else(|| format!("cannot resolve parent for '{}'", entry.path))?;
        };
        if !canonical_existing.starts_with(&canonical_root) {
            return Err(format!("path '{}' resolves outside the workspace", entry.path));
        }
        if fs::symlink_metadata(&target).is_ok() {
            let resolved_metadata = fs::metadata(&target)
                .map_err(|_| format!("cannot safely inspect '{}'", entry.path))?;
            if entry.is_dir && !resolved_metadata.is_dir() {
                return Err(format!("directory entry '{}' conflicts with a non-directory", entry.path));
            }
            if !entry.is_dir && !resolved_metadata.is_file() {
                return Err(format!("file entry '{}' targets a non-regular file", entry.path));
            }
        }

        let contents = if entry.is_dir {
            None
        } else {
            if entry.hash.len() != 64 || !entry.hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err(format!("invalid object hash for '{}'", entry.path));
            }
            let object_path = Path::new(".dam/objects").join(&entry.hash);
            let object_file = File::open(&object_path)
                .map_err(|_| format!("missing object '{}' for '{}'", entry.hash, entry.path))?;
            let mut decoder = ZlibDecoder::new(object_file);
            let mut data = Vec::new();
            decoder
                .read_to_end(&mut data)
                .map_err(|_| format!("corrupt compressed object '{}'", entry.hash))?;
            let actual_hash = format!("{:x}", Sha256::digest(&data));
            if actual_hash != entry.hash {
                return Err(format!("object hash verification failed for '{}'", entry.path));
            }
            Some(data)
        };

        prepared.push(PreparedEntry { target, contents });
    }
    Ok(prepared)
}

fn find_latest_global_seal() -> Option<String> {
    let seals_dir = Path::new(".dam/seals");
    if !seals_dir.exists() {
        return None;
    }

    let mut latest_id = None;
    let mut latest_ts: Option<DateTime<FixedOffset>> = None;

    for entry in fs::read_dir(seals_dir).unwrap().flatten() {
        let path = entry.path();
        if path.extension().map_or(false, |ext| ext == "json") {
            if let Ok(content) = fs::read_to_string(&path) {
                if let Ok(seal) = serde_json::from_str::<seal::Seal>(&content) {
                    if let Ok(ts) = DateTime::parse_from_rfc3339(&seal.timestamp) {
                        if latest_ts.as_ref().map_or(true, |current| ts > *current) {
                            latest_ts = Some(ts);
                            latest_id = Some(seal.id.clone());
                        }
                    } else if latest_id.is_none() {
                        latest_id = Some(seal.id.clone());
                    }
                }
            }
        }
    }

    latest_id
}

pub fn run_latest(preview: bool) {
    let current_stream = fs::read_to_string(".dam/CURRENT").unwrap_or_else(|_| "main".to_string()).trim().to_string();
    let stream_meta = stream::get_or_create_meta(&current_stream);

    if let Some(latest) = stream_meta.latest_seal {
        run(latest, preview);
    } else {
        println!("Error: No latest seal found in the current stream '{}'.", current_stream);
    }
}

pub fn run_latest_global(preview: bool) {
    if let Some(latest) = find_latest_global_seal() {
        run(latest, preview);
    } else {
        println!("Error: No seals found in the repository.");
    }
}

pub fn run_release(name: Option<String>, latest: bool, preview: bool) {
    match crate::commands::releases::resolve_release_seal(name.as_deref(), latest) {
        Ok(seal_id) => {
            println!("Applying release snapshot from seal '{}'...", seal_id);
            run(seal_id, preview);
        }
        Err(error) => println!("Error: {}", error),
    }
}

pub fn run_stable(version: Option<String>, latest: bool, stream: Option<String>, preview: bool) {
    match crate::commands::stable::resolve_stable_seal(
        version.as_deref(),
        latest,
        stream.as_deref(),
    ) {
        Ok(seal_id) => {
            println!("Applying stable snapshot from seal '{}'...", seal_id);
            run(seal_id, preview);
        }
        Err(error) => println!("Error: {}", error),
    }
}

pub fn run(seal_id: String, preview: bool) {
    let _ = run_with_result(seal_id, preview);
}

#[derive(Debug, PartialEq, Eq)]
pub enum ApplyOutcome {
    Applied,
    DeclinedOverwrite,
    Failed,
}

/// Applies a seal and returns whether the operation completed.
/// This lets callers such as `flowinto` avoid changing streams after an aborted restore.
pub fn run_with_result(seal_id: String, preview: bool) -> bool {
    matches!(run_with_outcome(seal_id, preview), ApplyOutcome::Applied)
}

pub fn run_with_result_force(seal_id: String, preview: bool, force: bool) -> bool {
    matches!(
        run_with_force_outcome(seal_id, preview, force),
        ApplyOutcome::Applied
    )
}

pub fn run_with_outcome(seal_id: String, preview: bool) -> ApplyOutcome {
    run_with_force_outcome(seal_id, preview, false)
}

pub fn run_with_force_outcome(seal_id: String, preview: bool, force: bool) -> ApplyOutcome {
    let seal_meta_path = format!(".dam/seals/{}.json", seal_id);
    if !Path::new(&seal_meta_path).exists() {
        println!("Error: Seal '{}' not found.", seal_id);
        return ApplyOutcome::Failed;
    }

    let meta_content = match fs::read_to_string(&seal_meta_path) {
        Ok(content) => content,
        Err(error) => {
            println!("Error: Could not read seal metadata: {}", error);
            return ApplyOutcome::Failed;
        }
    };
    let seal: seal::Seal = match serde_json::from_str(&meta_content) {
        Ok(seal) => seal,
        Err(error) => {
            println!("Error: Seal '{}' has invalid metadata: {}", seal_id, error);
            return ApplyOutcome::Failed;
        }
    };
    let prepared = match prepare_seal_entries(&seal) {
        Ok(entries) => entries,
        Err(error) => {
            println!("Error: Cannot apply seal '{}': {}", seal_id, error);
            return ApplyOutcome::Failed;
        }
    };

    if preview {
        println!("\n--- Preview of Restoration [{}] ---", seal_id);
        println!("Description: {}", seal.message);
        for file in &seal.files {
            println!("  →  {}", file.path);
        }
        return ApplyOutcome::Applied;
    }

    // Safety Intercept: Verify if workspace tracking has items collected
    let staging_content = fs::read_to_string(".dam/staging.json").unwrap_or_else(|_| "[]".to_string());
    let staged_files: Vec<String> = serde_json::from_str(&staging_content).unwrap_or_default();

    if !staged_files.is_empty() && !force {
        println!("\nWARNING: Unsaved changes detected in your staging area.");
        println!("Restoring may permanently overwrite adjustments made to those files.");
        if crate::prompts::confirm(
            "Would you like to auto-seal your current work before restoring? (y/N): ",
            false,
            true,
        ) {
            print!("Enter safety seal message: ");
            let _ = io::stdout().flush();
            let mut msg = String::new();
            let _ = crate::prompts::read_line(&mut msg);
            let msg = msg.trim();
            let fallback_msg = format!("Pre-apply snapshot for {}", seal_id);
            
            let final_msg = if msg.is_empty() { &fallback_msg } else { msg };
            if seal::run(final_msg.to_string(), Vec::new()).is_empty() {
                println!("Aborted. Could not create a safety seal; workspace was not changed.");
                return ApplyOutcome::Failed;
            }
        } else {
            println!("Aborted. Seal staged work or clear staging before applying.");
            return ApplyOutcome::Failed;
        }
    }

    let config_content = fs::read_to_string(".dam/config.toml").unwrap_or_default();
    let overwrite_check_disabled = get_toml_val(&config_content, "disable_overwrite_check")
        .unwrap_or_else(|| "false".to_string())
        == "true";
    let overwrite_check_exclude: Vec<String> = get_toml_val(&config_content, "overwrite_check_exclude")
        .map(|v| {
            v.split(',')
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty())
                .collect()
        })
        .unwrap_or_default();

    // Load hash cache to speed up repeated hash computations on large repos
    let mut hash_cache = load_hash_cache();

    if !overwrite_check_disabled && !force {
        let mut changed_locally = Vec::new();
        for (entry, prepared_entry) in seal.files.iter().zip(&prepared) {
            if entry.is_dir || overwrite_check_exclude.contains(&entry.path) {
                continue;
            }
            let workspace_target = &prepared_entry.target;
            if workspace_target.exists() {
                if let Some(current_hash) = hash_file_with_cache(workspace_target, &mut hash_cache) {
                    if current_hash != entry.hash {
                        changed_locally.push(entry.path.clone());
                    }
                }
            }
        }

        if !changed_locally.is_empty() {
            println!(
                "\n⚠️  WARNING: The following files have local changes that don't match seal {}:",
                seal_id
            );
            for path in &changed_locally {
                println!("  - {}", path);
            }
            if !crate::prompts::confirm(
                "Overwrite these files anyway? (y/N): ",
                false,
                false,
            ) {
                println!("Aborted. No files were changed.");
                // Save partial cache updates so subsequent runs benefit
                save_hash_cache(&hash_cache);
                return ApplyOutcome::DeclinedOverwrite;
            }
        }
    }

    let backup_paths: Vec<PathBuf> = seal
        .files
        .iter()
        .zip(&prepared)
        .filter(|(entry, prepared_entry)| !entry.is_dir && prepared_entry.target.exists())
        .map(|(entry, _)| PathBuf::from(&entry.path))
        .collect();
    match crate::core::emergency_backup::create(
        &format!("Before applying seal {seal_id}"),
        &backup_paths,
    ) {
        Ok(Some(backup_id)) => println!(
            "Emergency backup saved as {backup_id}. Recover with `dam recover {backup_id}`."
        ),
        Ok(None) => {}
        Err(error) => {
            println!("Error: Cannot safely overwrite workspace files: {error}");
            return ApplyOutcome::Failed;
        }
    }

    println!("Restoring workspace files to matches from {}...", seal_id);

    for (entry, prepared_entry) in seal.files.iter().zip(prepared) {
        let workspace_target = prepared_entry.target;

        if entry.is_dir {
            if let Err(error) = fs::create_dir_all(&workspace_target) {
                println!("Error creating directory '{}': {}", workspace_target.display(), error);
                return ApplyOutcome::Failed;
            }
            println!("  ✓ Applied Directory: {}", entry.path);
        } else {
            if let Some(parent) = workspace_target.parent() {
                if let Err(error) = fs::create_dir_all(parent) {
                    println!("Error creating parent directory '{}': {}", parent.display(), error);
                    return ApplyOutcome::Failed;
                }
            }

            let Some(contents) = prepared_entry.contents else {
                println!("Error: No prepared contents for '{}'.", entry.path);
                return ApplyOutcome::Failed;
            };
            if let Err(error) = fs::write(&workspace_target, contents) {
                println!("Error writing '{}': {}", entry.path, error);
                return ApplyOutcome::Failed;
            }
            println!("  ✓ Applied: {}", entry.path);
        }
    }
    // Save updated hash cache for future runs
    save_hash_cache(&hash_cache);

    println!("\nStream successfully brought back to state: {}", seal_id);
    ApplyOutcome::Applied
}