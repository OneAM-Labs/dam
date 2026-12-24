use chrono::Utc;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use flate2::Compression;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const BACKUP_ROOT: &str = ".dam/emergency_backups";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BackupEntry {
    pub path: String,
    pub sha256: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BackupManifest {
    pub version: u32,
    pub id: String,
    pub created_at: String,
    pub reason: String,
    pub files: Vec<BackupEntry>,
}

pub struct PreparedRecovery {
    pub manifest: BackupManifest,
    files: Vec<(PathBuf, Vec<u8>)>,
}

/// Save the existing regular files from a pending workspace write set.
/// Returns `None` when there are no existing files to preserve.
pub fn create(reason: &str, relative_paths: &[PathBuf]) -> Result<Option<String>, String> {
    let limit = configured_limit();
    if limit == 0 {
        return Ok(None);
    }
    let root = std::env::current_dir().map_err(|error| error.to_string())?;
    let mut entries = Vec::new();
    let mut contents = Vec::new();

    for relative in relative_paths {
        validate_relative_path(relative)?;
        let target = root.join(relative);
        let metadata = match fs::symlink_metadata(&target) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(format!("cannot inspect '{}': {error}", relative.display())),
        };
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(format!(
                "refusing to back up non-regular or symbolic-link target '{}'",
                relative.display()
            ));
        }
        let bytes = fs::read(&target)
            .map_err(|error| format!("cannot read '{}' for emergency backup: {error}", relative.display()))?;
        let hash = format!("{:x}", Sha256::digest(&bytes));
        entries.push(BackupEntry {
            path: relative.to_string_lossy().replace('\\', "/"),
            sha256: hash,
        });
        contents.push(bytes);
    }

    if entries.is_empty() {
        return Ok(None);
    }

    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| error.to_string())?
        .as_nanos();
    let id = format!("backup_{timestamp}");
    let backup_dir = Path::new(BACKUP_ROOT).join(&id);
    create_private_dir(&backup_dir)?;
    create_private_dir(&backup_dir.join("objects"))?;

    for (entry, bytes) in entries.iter().zip(&contents) {
        let compressed = compress(bytes)?;
        let blob_path = backup_dir.join("objects").join(format!("{}.z", entry.sha256));
        if !blob_path.exists() {
            write_private_file(&blob_path, &compressed)?;
        }
    }

    let manifest = BackupManifest {
        version: 1,
        id: id.clone(),
        created_at: Utc::now().to_rfc3339(),
        reason: reason.to_string(),
        files: entries,
    };
    let manifest_bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|error| format!("cannot serialize emergency backup manifest: {error}"))?;
    write_private_file(&backup_dir.join("manifest.json"), &manifest_bytes)?;
    prune_oldest(limit)?;
    Ok(Some(id))
}

pub fn list() -> Result<Vec<BackupManifest>, String> {
    let root = Path::new(BACKUP_ROOT);
    if !root.exists() {
        return Ok(Vec::new());
    }
    let entries = fs::read_dir(root)
        .map_err(|error| format!("cannot read emergency backups: {error}"))?;
    let mut backups = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path().join("manifest.json");
        let Ok(bytes) = fs::read(path) else { continue };
        let Ok(manifest) = serde_json::from_slice::<BackupManifest>(&bytes) else { continue };
        if manifest.version == 1 && valid_backup_id(&manifest.id) {
            backups.push(manifest);
        }
    }
    backups.sort_by(|left, right| right.created_at.cmp(&left.created_at));
    Ok(backups)
}

pub fn prepare_restore(id: &str) -> Result<PreparedRecovery, String> {
    if !valid_backup_id(id) {
        return Err("invalid emergency backup ID".to_string());
    }
    let backup_dir = Path::new(BACKUP_ROOT).join(id);
    let manifest_path = backup_dir.join("manifest.json");
    let bytes = fs::read(&manifest_path)
        .map_err(|error| format!("cannot read emergency backup '{id}': {error}"))?;
    let manifest: BackupManifest = serde_json::from_slice(&bytes)
        .map_err(|error| format!("invalid emergency backup manifest: {error}"))?;
    if manifest.version != 1 || manifest.id != id {
        return Err("emergency backup manifest version or ID does not match".to_string());
    }

    let root = std::env::current_dir().map_err(|error| error.to_string())?;
    let canonical_root = fs::canonicalize(&root).map_err(|error| error.to_string())?;
    let mut seen = std::collections::HashSet::new();
    let mut files = Vec::with_capacity(manifest.files.len());
    for entry in &manifest.files {
        let relative = Path::new(&entry.path);
        validate_relative_path(relative)?;
        if !seen.insert(relative.to_path_buf()) {
            return Err(format!("duplicate path '{}' in backup", entry.path));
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
            return Err(format!("backup path '{}' resolves outside the workspace", entry.path));
        }
        if fs::symlink_metadata(&target).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
            return Err(format!("refusing to restore through symbolic link '{}'", entry.path));
        }

        let blob_path = backup_dir.join("objects").join(format!("{}.z", entry.sha256));
        let blob = File::open(&blob_path)
            .map_err(|error| format!("missing compressed backup object for '{}': {error}", entry.path))?;
        let mut decoder = ZlibDecoder::new(blob);
        let mut content = Vec::new();
        decoder
            .read_to_end(&mut content)
            .map_err(|error| format!("cannot decompress backup object for '{}': {error}", entry.path))?;
        let actual_hash = format!("{:x}", Sha256::digest(&content));
        if actual_hash != entry.sha256 {
            return Err(format!("backup hash verification failed for '{}'", entry.path));
        }
        files.push((target, content));
    }
    Ok(PreparedRecovery { manifest, files })
}

pub fn write_restore(recovery: PreparedRecovery) -> Result<(), String> {
    for (target, content) in recovery.files {
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("cannot create '{}' during recovery: {error}", parent.display()))?;
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&target)
            .map_err(|error| format!("cannot restore '{}': {error}", target.display()))?;
        file.write_all(&content)
            .map_err(|error| format!("cannot restore '{}': {error}", target.display()))?;
    }
    Ok(())
}

fn validate_relative_path(path: &Path) -> Result<(), String> {
    if path.as_os_str().is_empty()
        || path.is_absolute()
        || path.components().any(|component| {
            matches!(component, Component::ParentDir | Component::RootDir | Component::Prefix(_))
        })
        || path.components().next().is_some_and(|component| component.as_os_str() == ".dam")
    {
        return Err(format!("unsafe emergency backup path '{}'", path.display()));
    }
    Ok(())
}

fn valid_backup_id(id: &str) -> bool {
    id.strip_prefix("backup_")
        .is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_digit()))
}

fn compress(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(bytes)
        .map_err(|error| format!("cannot compress emergency backup: {error}"))?;
    encoder
        .finish()
        .map_err(|error| format!("cannot finish emergency backup compression: {error}"))
}

fn create_private_dir(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder
            .create(path)
            .or_else(|error| if error.kind() == std::io::ErrorKind::AlreadyExists { Ok(()) } else { Err(error) })
            .map_err(|error| format!("cannot create emergency backup directory '{}': {error}", path.display()))?;
    }
    #[cfg(not(unix))]
    fs::create_dir_all(path)
        .map_err(|error| format!("cannot create emergency backup directory '{}': {error}", path.display()))?;
    Ok(())
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|error| format!("cannot create emergency backup file '{}': {error}", path.display()))?;
    file.write_all(bytes)
        .map_err(|error| format!("cannot write emergency backup file '{}': {error}", path.display()))?;
    file.sync_all()
        .map_err(|error| format!("cannot sync emergency backup file '{}': {error}", path.display()))
}

fn configured_limit() -> usize {
    fs::read_to_string(".dam/config.toml")
        .ok()
        .and_then(|content| {
            content.lines().find_map(|line| {
                let line = line.trim();
                let (key, value) = line.split_once('=')?;
                if key.trim() == "emergency_backup_limit" {
                    value.trim().parse::<usize>().ok()
                } else {
                    None
                }
            })
        })
        .unwrap_or(10)
}

fn prune_oldest(limit: usize) -> Result<(), String> {
    if limit == 0 {
        return Ok(());
    }
    let mut backups = list().unwrap_or_default();
    backups.sort_by(|left, right| left.created_at.cmp(&right.created_at));
    if backups.len() <= limit {
        return Ok(());
    }
    let remove_count = backups.len() - limit;
    for backup in backups.into_iter().take(remove_count) {
        fs::remove_dir_all(Path::new(BACKUP_ROOT).join(&backup.id))
            .map_err(|error| format!("cannot prune emergency backup '{}': {error}", backup.id))?;
    }
    Ok(())
}
