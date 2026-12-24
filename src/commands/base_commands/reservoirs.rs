use std::fs;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

const MAX_DISCOVERY_DEPTH: usize = 2;

fn registry_path() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .ok_or_else(|| {
            "Could not determine the user home directory for the reservoir list.".to_string()
        })?;
    Ok(home.join(".dam-reservoirs.json"))
}

fn is_reservoir(path: &Path) -> bool {
    fs::symlink_metadata(path.join(".dam")).is_ok_and(|metadata| metadata.file_type().is_dir())
}

fn canonical_reservoir(path: &Path) -> Option<PathBuf> {
    if is_reservoir(path) {
        path.canonicalize().ok()
    } else {
        None
    }
}

fn read_registry() -> Result<Vec<PathBuf>, String> {
    let path = registry_path()?;
    let contents = match fs::read_to_string(&path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    let paths: Vec<PathBuf> = serde_json::from_str(&contents)
        .map_err(|error| format!("Invalid reservoir list {}: {error}", path.display()))?;

    Ok(paths
        .into_iter()
        .filter_map(|path| canonical_reservoir(&path))
        .collect())
}

fn write_registry(paths: &[PathBuf]) -> Result<(), String> {
    let registry = registry_path()?;
    let parent = registry
        .parent()
        .ok_or_else(|| "Invalid user home directory for the reservoir list.".to_string())?;
    fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    let serialized = serde_json::to_vec_pretty(paths)
        .map_err(|error| format!("Could not encode reservoir list: {error}"))?;
    fs::write(&registry, serialized).map_err(|error| format!("{}: {error}", registry.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&registry, fs::Permissions::from_mode(0o600))
            .map_err(|error| format!("{}: {error}", registry.display()))?;
    }
    Ok(())
}

fn discover(root: &Path) -> Result<Vec<PathBuf>, String> {
    let root = root
        .canonicalize()
        .map_err(|error| format!("{}: {error}", root.display()))?;
    if !root.is_dir() {
        return Err(format!("{} is not a directory", root.display()));
    }

    let mut found = Vec::new();
    if let Some(path) = canonical_reservoir(&root) {
        found.push(path);
    }

    for entry in WalkDir::new(&root)
        .max_depth(MAX_DISCOVERY_DEPTH)
        .into_iter()
        .filter_entry(|entry| entry.depth() == 0 || entry.file_name() != ".dam")
    {
        let entry = entry.map_err(|error| error.to_string())?;
        if entry.depth() == 0 || !entry.file_type().is_dir() {
            continue;
        }
        if let Some(path) = canonical_reservoir(entry.path()) {
            found.push(path);
        }
    }
    found.sort();
    found.dedup();
    Ok(found)
}

/// Refresh known reservoirs using a depth-limited scan, remove stale entries, persist, and return the list.
pub fn refresh(root: &Path) -> Result<Vec<PathBuf>, String> {
    let discovered = discover(root)?;
    let mut known = read_registry()?;
    known.extend(discovered);
    known.sort();
    known.dedup();
    write_registry(&known)?;
    Ok(known)
}

pub fn run(root: &Path) -> bool {
    match refresh(root) {
        Ok(paths) => {
            println!("Known reservoirs (refreshed from {}):", root.display());
            if paths.is_empty() {
                println!("  No reservoirs found.");
            } else {
                for path in paths {
                    println!("  {}", path.display());
                }
            }
            true
        }
        Err(error) => {
            eprintln!("Unable to refresh reservoir list: {error}");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{discover, MAX_DISCOVERY_DEPTH};
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

    fn temp_dir() -> std::path::PathBuf {
        let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("dam-reservoir-list-{}-{id}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn discovery_is_bounded_and_includes_root_reservoir() {
        assert_eq!(MAX_DISCOVERY_DEPTH, 2);
        let root = temp_dir();
        fs::create_dir_all(root.join(".dam")).unwrap();
        fs::create_dir_all(root.join("child/.dam")).unwrap();
        fs::create_dir_all(root.join("child/grandchild/.dam")).unwrap();
        fs::create_dir_all(root.join("child/grandchild/great-grandchild/.dam")).unwrap();

        let found = discover(&root).unwrap();
        let relative: Vec<_> = found
            .iter()
            .map(|path| path.strip_prefix(&root).unwrap().to_path_buf())
            .collect();
        assert_eq!(
            relative,
            [
                std::path::PathBuf::new(),
                std::path::PathBuf::from("child"),
                std::path::PathBuf::from("child/grandchild"),
            ]
        );
        fs::remove_dir_all(root).unwrap();
    }
}
