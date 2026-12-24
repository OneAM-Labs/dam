use std::fs;
use std::path::Path;

/// All the things `drain` knows how to clear.
/// Add a new variant here and handle it in `run` to extend the command.
pub enum DrainTarget {
    /// Wipe the staging area back to an empty array.
    Collection,
    /// Remove generated merge diff/proposal files after explicit interactive confirmation.
    MergeWorkspace,
    // Future targets can go here, e.g.:
    // Cache,
    // Conflicts,
}

impl DrainTarget {
    pub fn from_str(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "collection" => Some(Self::Collection),
            "merge_workspace" | "merge-workspace" => Some(Self::MergeWorkspace),
            _ => None,
        }
    }
}

pub fn run(target: String) {
    if !Path::new(".dam").exists() {
        println!("No reservoir found.");
        return;
    }

    match DrainTarget::from_str(&target) {
        Some(DrainTarget::Collection) => drain_collection(),
        Some(DrainTarget::MergeWorkspace) => drain_merge_workspace(),
        None => {
            println!("Unknown drain target: '{}'", target);
            println!();
            println!("Available targets:");
            println!("  collection   Clear the staging area");
            println!("  merge_workspace   Remove generated merge review files (asks for confirmation)");
        }
    }
}

fn drain_merge_workspace() {
    let path = Path::new(".dam/merge_workspace");
    let pending_path = Path::new(".dam/pending_merge.json");
    let workspace_exists = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_dir() => true,
        Ok(_) => {
            println!("Refusing to drain merge workspace: .dam/merge_workspace is not a real directory.");
            return;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => {
            println!("Could not inspect merge review workspace: {error}");
            return;
        }
    };
    let pending_exists = match fs::symlink_metadata(pending_path) {
        Ok(metadata) if metadata.file_type().is_file() => true,
        Ok(_) => {
            println!("Refusing to drain merge workspace: .dam/pending_merge.json is not a regular file.");
            return;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => {
            println!("Could not inspect pending merge proposal: {error}");
            return;
        }
    };
    if !workspace_exists && !pending_exists {
        println!("Merge review workspace is already empty.");
        return;
    }

    let server_mode = crate::prompts::env_enabled("DAM_SERVER_MODE")
        || fs::read_to_string(".dam/config.toml")
            .ok()
            .and_then(|content| crate::commands::settings::get_toml_val(&content, "server_mode"))
            .is_some_and(|value| value.eq_ignore_ascii_case("true"));
    if server_mode || !crate::prompts::can_prompt() {
        println!("{}", serde_json::json!({
            "type": "refused",
            "command": "drain",
            "target": "merge_workspace",
            "message": "Destructive merge-workspace cleanup requires an interactive confirmation; no files were removed."
        }));
        return;
    }

    println!("This removes saved merge diffs and pending review proposals (.dam/pending_merge.json).");
    if !crate::prompts::confirm("Drain the merge review workspace? (y/N): ", false, false) {
        println!("Cancelled. Merge review files were kept.");
        return;
    }
    if workspace_exists {
        if let Err(error) = fs::remove_dir_all(path) {
            println!("Could not drain merge review workspace: {error}");
            return;
        }
    }
    if pending_exists {
        if let Err(error) = fs::remove_file(pending_path) {
            println!("Review files were removed, but the pending plan could not be deleted: {error}");
            return;
        }
    }
    println!("Merge review workspace drained. Project files and stream history were not changed.");
}

fn drain_collection() {
    let staging_path = ".dam/staging.json";

    let tracked: Vec<String> = serde_json::from_str(
        &fs::read_to_string(staging_path).unwrap_or_else(|_| "[]".to_string()),
    )
    .unwrap_or_default();

    if tracked.is_empty() {
        println!("Staging area is already empty.");
        return;
    }

    println!("{} item(s) currently staged:", tracked.len());
    for item in &tracked {
        println!("  - {}", item);
    }

    fs::write(staging_path, "[]").unwrap();
    println!("\nCollection drained. Staging area is now empty.");
}