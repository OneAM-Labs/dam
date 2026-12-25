use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::io::{self, IsTerminal, Read, Write};
use serde::{Deserialize, Serialize};
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use flate2::Compression;
use sha2::{Digest, Sha256};
use crate::commands::seal::{Seal, FileEntry, run as run_seal};
use crate::commands::stream::StreamMeta;

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct PendingMerge {
    pub source_stream: String,
    pub target_stream: String,
    pub base_seal: Option<String>,
    pub source_seal: String,
    pub target_seal: String,
    pub files: Vec<FileEntry>,
    pub conflicts: Vec<String>,
    #[serde(default)]
    pub conflict_paths: Vec<String>,
    #[serde(default = "default_merge_policy")]
    pub policy: String,
}

#[derive(Serialize)]
struct MergeWorkspaceManifest<'a> {
    format_version: u32,
    action: &'static str,
    current_stream: &'a str,
    destination_stream: &'a str,
    policy: &'a str,
    base_seal: &'a Option<String>,
    current_seal: &'a str,
    destination_seal: &'a str,
    files: Vec<MergeWorkspaceFile>,
}

#[derive(Serialize)]
struct MergeWorkspaceFile {
    path: String,
    change: &'static str,
    current_hash: Option<String>,
    destination_hash: Option<String>,
    proposed_hash: Option<String>,
    conflict: bool,
    resolved_conflict: bool,
    current_diff_path: Option<String>,
    proposal_diff_path: Option<String>,
    proposal_file: Option<String>,
}

fn default_merge_policy() -> String { "ask".to_string() }

pub fn run(target: Option<String>, review_saved: bool, diff_only: bool, gui: bool, policy: Option<String>) {
    if !Path::new(".dam").exists() {
        println!("No reservoir found.");
        return;
    }

    if review_saved {
        review_pending_merge(gui);
        return;
    }

    let pending_path = Path::new(".dam/pending_merge.json");
    if pending_path.exists() {
        println!("A merge proposal is already pending; refusing to replace it.");
        println!("Review it with `dam merge review` (or `dam merge review --gui`) before starting another merge.");
        println!("This also protects its shared review files from a new --diff run. To discard it, use `dam drain merge_workspace` and confirm the cleanup.");
        return;
    }

    let target_stream_name = match target {
        Some(s) => s,
        None => {
            println!("Error: specify a destination stream: `dam merge into <stream-name>`.");
            return;
        }
    };

    let policy = policy.unwrap_or_else(default_merge_policy);
    let policy = match policy.as_str() {
        "ask" => "ask".to_string(),
        "keep-target" | "keep-current" => "keep-current".to_string(),
        "prefer-current" | "prefer-incoming" => "prefer-incoming".to_string(),
        _ => { println!("Unknown merge policy '{policy}'. Choose ask, keep-target, or prefer-current."); return; }
    };

    let current_stream = fs::read_to_string(".dam/CURRENT").unwrap_or_else(|_| "main".to_string()).trim().to_string();
    if current_stream == target_stream_name {
        println!("Cannot merge stream '{}' into itself.", current_stream);
        return;
    }

    println!("\nMERGE DIRECTION — no workspace files change until approval");
    println!("  {} (current stream / source) ───────▶ {} (selected destination)", current_stream, target_stream_name);

    let current_meta = match load_stream_meta(&current_stream) {
        Ok(meta) => meta,
        Err(error) => { println!("Cannot read current stream: {error}"); return; }
    };
    let target_meta = match load_stream_meta(&target_stream_name) {
        Ok(meta) => meta,
        Err(error) => { println!("Cannot merge into destination: {error}"); return; }
    };

    let source_head = match &current_meta.latest_seal {
        Some(s) => s.clone(),
        None => {
            println!("Current stream '{}' has no historical seals yet. Commit something first.", current_stream);
            return;
        }
    };

    let target_head = match &target_meta.latest_seal {
        Some(s) => s.clone(),
        None => {
            println!("Destination stream '{}' has no seals to merge into.", target_stream_name);
            return;
        }
    };

    println!("Calculating proposal: {} → {}", current_stream, target_stream_name);

    // Identify Common Ancestor (Base Seal) by climbing the DAG back
    let base_seal_id = find_common_ancestor(&source_head, &target_head);
    if let Some(ref base) = base_seal_id {
        println!("Found common ancestor base seal: {}", base);
    } else {
        println!("No common ancestor found (merging from independent root streams).");
    }

    // Load Seals
    let active_files = match reconstruct_state(&target_head) {
        Some(files) => files,
        None => { println!("Could not reconstruct destination stream history. Merge cancelled."); return; }
    };
    let source_files = match reconstruct_state(&source_head) {
        Some(files) => files,
        None => { println!("Could not reconstruct current stream history. Merge cancelled."); return; }
    };
    let base_files = match base_seal_id.as_deref() {
        Some(id) => match reconstruct_state(id) {
            Some(files) => Some(files),
            None => { println!("Could not reconstruct common ancestor history. Merge cancelled."); return; }
        },
        None => None,
    };

    let mut resolved_files: Vec<FileEntry> = Vec::new();
    let mut conflicts: Vec<String> = Vec::new();
    let mut conflict_paths: Vec<String> = Vec::new();

    // Smart 3-way conflict resolution map
    // We map every unique path from all three inputs.
    let mut all_paths = std::collections::HashSet::new();
    if let Some(ref base) = base_files {
        for f in base { all_paths.insert(f.path.clone()); }
    }
    for f in &active_files { all_paths.insert(f.path.clone()); }
    for f in &source_files { all_paths.insert(f.path.clone()); }

    let mut all_paths: Vec<String> = all_paths.into_iter().collect();
    all_paths.sort();
    for path in all_paths {
        let base_f = base_files.as_ref().and_then(|files| files.iter().find(|f| f.path == path));
        let active_f = active_files.iter().find(|f| f.path == path);
        let source_f = source_files.iter().find(|f| f.path == path);

        match (base_f, active_f, source_f) {
            // Case 1: Existed in base, unchanged in active, changed/removed in source
            (Some(b), Some(a), Some(s)) if a.hash == b.hash && s.hash != b.hash => {
                resolved_files.push(s.clone()); // Source changes win
            }
            (Some(b), Some(a), None) if a.hash == b.hash => {
                // Deleted in source, untouched in active -> remains deleted (do not push to resolved_files)
            }

            // Case 2: Existed in base, changed/removed in active, unchanged in source
            (Some(b), Some(a), Some(s)) if s.hash == b.hash && a.hash != b.hash => {
                resolved_files.push(a.clone()); // Active changes win
            }
            (Some(b), None, Some(s)) if s.hash == b.hash => {
                // Deleted in active, untouched in source -> remains deleted
            }

            // Case 3: Existed in base, modified differently in both active and source
            (Some(b), Some(a), Some(s)) if a.hash != b.hash && s.hash != b.hash => {
                if a.hash == s.hash {
                    resolved_files.push(a.clone()); // Both did the same modification
                } else {
                    // Conflict! Differing modifications
                    conflict_paths.push(path.clone());
                    if policy == "ask" {
                        conflicts.push(path.clone());
                    }
                    resolved_files.push(if policy == "prefer-incoming" { s.clone() } else { a.clone() });
                }
            }

            // Case 4: Existed in base, deleted in both
            (Some(_), None, None) => {}

            // Case 5: New file in both streams (not in base)
            (None, Some(a), Some(s)) => {
                if a.hash == s.hash {
                    resolved_files.push(a.clone());
                } else {
                    conflict_paths.push(path.clone());
                    if policy == "ask" {
                        conflicts.push(path.clone());
                    }
                    resolved_files.push(if policy == "prefer-incoming" { s.clone() } else { a.clone() });
                }
            }

            // Case 6: New file only in source
            (None, None, Some(s)) => {
                resolved_files.push(s.clone());
            }

            // Case 7: New file only in active
            (None, Some(a), None) => {
                resolved_files.push(a.clone());
            }

            // Fallback safety
            _ => {
                if let Some(a) = active_f {
                    resolved_files.push(a.clone());
                }
            }
        }
    }

    let pending = PendingMerge {
        source_stream: current_stream.clone(),
        target_stream: target_stream_name.clone(),
        base_seal: base_seal_id,
        source_seal: source_head,
        target_seal: target_head,
        files: resolved_files,
        conflicts: conflicts.clone(),
        conflict_paths,
        policy,
    };

    println!("\nMerge proposal: {} → {}", pending.source_stream, pending.target_stream);
    println!("{} proposed file entries; {} conflicts", pending.files.len(), conflicts.len());

    if !conflicts.is_empty() {
        println!("\n⚠️  CONFLICTION DETECTED in the following paths:");
        for c in &conflicts {
            println!("  ! {}", c);
        }
        println!("\nConflicts are marked; the proposed resolution defaults to the destination stream until you choose otherwise.");
    }

    if diff_only {
        println!("Read-only comparison; no proposal saved and no workspace files changed.");
        if let Err(error) = write_review_workspace(&pending, true) { println!("Diff workspace: {error}"); }
        print_changed_files(&pending);
        return;
    }

    // Persist proposal first; it is not applied until explicitly approved.
    if let Err(error) = fs::write(".dam/pending_merge.json", serde_json::to_string_pretty(&pending).unwrap_or_default()) {
        println!("Could not save merge proposal: {error}");
        return;
    }
    println!("Review changes below. Nothing is applied unless you approve.");
    if let Err(error) = write_review_workspace(&pending, true) {
        println!("Could not prepare merge review workspace: {error}");
        return;
    }
    review_pending_merge(gui);
}

fn review_pending_merge(gui: bool) {
    let pending_path = Path::new(".dam/pending_merge.json");
    if !pending_path.exists() {
        println!("No pending merge found to review. Start one with `dam merge into <destination>`.");
        return;
    }

    let content = match fs::read_to_string(pending_path) {
        Ok(content) => content,
        Err(error) => { println!("Could not read merge proposal: {error}"); return; }
    };
    let mut pending: PendingMerge = match serde_json::from_str(&content) {
        Ok(pending) => pending,
        Err(error) => { println!("Merge proposal is invalid: {error}"); return; }
    };

    let server_mode = crate::prompts::env_enabled("DAM_SERVER_MODE")
        || fs::read_to_string(".dam/config.toml").ok()
            .and_then(|content| crate::commands::settings::get_toml_val(&content, "server_mode"))
            .is_some_and(|value| value.eq_ignore_ascii_case("true"));
    if gui && server_mode {
        println!("GUI merge review is unavailable in server mode; continuing with server-safe behavior.");
    } else if gui && !(io::stdin().is_terminal() && io::stdout().is_terminal()) {
        println!("GUI merge review requires a terminal user session; continuing without opening a folder.");
    }
    if server_mode && (!pending.conflict_paths.is_empty() || !pending.conflicts.is_empty()) {
        println!("Merge stopped: {} conflict(s); server mode never merges conflicting changes.", pending.conflict_paths.len());
        return;
    }
    if server_mode {
        println!("Server mode: conflict-free merge proposal passed its configured policy; approving automatically.");
        apply_pending_merge(pending);
        return;
    }
    if !crate::prompts::can_prompt() {
        if gui {
            println!("GUI merge review requires an interactive user session; the proposal remains pending.");
        }
        println!("Merge proposal saved but not approved. Run `dam merge review` in an interactive terminal to review it.");
        return;
    }

    if let Err(error) = write_review_workspace(&pending, false) {
        println!("Could not prepare merge review workspace: {error}");
        return;
    }
    if gui {
        if let Err(error) = open_review_folder() {
            println!("Could not open merge review folder: {error}");
        }
    }
    let mut show_file_list = true;
    loop {
        println!("\nReview merge: {} → {} | {} unresolved conflicts", pending.source_stream, pending.target_stream, pending.conflicts.len());
        println!("Quit or decline approval to leave workspace unchanged.");
        println!("Review folder: .dam/merge_workspace/current (manifest.json, files.txt, diffs/, proposal/)");
        let target_files = reconstruct_state(&pending.target_seal).unwrap_or_default();
        let visible_files = changed_entries(&pending, &target_files);
        if show_file_list {
            print_changed_files(&pending);
            show_file_list = false;
        }
        println!("Commands: <number> diff | list | e <number> edit | r <number> target|current | g open folder | refresh | a approve | q quit");
        print!("merge-review> ");
        let _ = io::stdout().flush();
        let mut input = String::new();
        match crate::prompts::read_line(&mut input) {
            Ok(0) => { println!("Input ended; proposal remains pending and unapplied."); return; }
            Ok(_) => {}
            Err(error) => { println!("Input failed ({error}); proposal remains pending."); return; }
        }
        let mut parts = input.split_whitespace();
        match parts.next().unwrap_or("").to_ascii_lowercase().as_str() {
            "list" | "l" => {
                print_changed_files(&pending);
            }
            "g" | "open" => {
                match open_review_folder() {
                    Ok(()) => println!("Opened .dam/merge_workspace/current in the default folder app."),
                    Err(error) => println!("Could not open merge review folder: {error}"),
                }
            }
            "refresh" => {
                match import_reviewed_proposal_files(&mut pending) {
                    Ok(()) => match persist_pending_merge(pending_path, &pending) {
                        Ok(()) => println!("Imported edited proposal files and refreshed review diffs."),
                        Err(error) => println!("Could not save refreshed proposal: {error}"),
                    },
                    Err(error) => println!("Could not refresh edited proposal files: {error}"),
                }
            }
            "a" | "approve" => {
                if let Err(error) = import_reviewed_proposal_files(&mut pending) {
                    println!("Could not finalize reviewed proposal: {error}");
                    continue;
                }
                if let Err(error) = persist_pending_merge(pending_path, &pending) {
                    println!("Could not persist finalized proposal: {error}");
                    return;
                }
                if !pending.conflicts.is_empty() {
                    println!("Approval blocked: resolve every conflict first.");
                    continue;
                }
                if !crate::prompts::confirm("Approve and apply this reviewed merge? (y/N): ", false, false) {
                    println!("Merge remains pending.");
                    continue;
                }
                if let Err(error) = persist_pending_merge(pending_path, &pending) {
                    println!("Could not persist reviewed proposal: {error}");
                    return;
                }
                apply_pending_merge(pending);
                return;
            }
            "q" | "quit" => { println!("Merge remains pending and unapplied."); return; }
            "e" | "edit" => {
                if let Some(number) = parts.next().and_then(|value| value.parse::<usize>().ok()) {
                    let proposal_index = visible_files.iter().find(|(visible, _)| *visible == number)
                        .and_then(|(_, entry)| pending.files.iter().position(|file| file.path == entry.path));
                    let Some(proposal_index) = proposal_index else { println!("No changed file #{number} in this proposal."); continue; };
                    if let Err(error) = edit_proposal_file(&mut pending, proposal_index + 1) { println!("Edit failed: {error}"); }
                    else if let Err(error) = persist_pending_merge(pending_path, &pending) { println!("Could not save edited proposal: {error}"); }
                    else if let Err(error) = write_review_workspace(&pending, false) { println!("Could not refresh review files: {error}"); }
                } else { println!("Usage: e <file-number>"); }
            }
            "r" | "resolve" => {
                let number = parts.next().and_then(|value| value.parse::<usize>().ok());
                let choice = parts.next().unwrap_or("");
                if let Some(number) = number {
                    let conflict_number = visible_files.iter().find(|(visible, entry)| *visible == number && pending.conflicts.contains(&entry.path))
                        .and_then(|(_, entry)| pending.conflicts.iter().position(|path| path == &entry.path))
                        .map(|index| index + 1);
                    let Some(conflict_number) = conflict_number else { println!("File #{number} is not an unresolved conflict."); continue; };
                    if let Err(error) = resolve_conflict(&mut pending, conflict_number, choice) { println!("Resolution failed: {error}"); }
                    else if let Err(error) = persist_pending_merge(pending_path, &pending) { println!("Could not save conflict resolution: {error}"); }
                    else if let Err(error) = write_review_workspace(&pending, false) { println!("Could not refresh review files: {error}"); }
                } else { println!("Usage: r <file-number> target|current"); }
            }
            value => {
                if let Ok(number) = value.parse::<usize>() { show_file_diff(&mut pending, number); }
                else { println!("Unknown command."); }
            }
        }
    }
}

fn apply_pending_merge(pending: PendingMerge) {
    let pending_path = Path::new(".dam/pending_merge.json");
    if !pending.conflicts.is_empty() {
        println!("Merge aborted: unresolved conflicts remain.");
        return;
    }

    let active_stream = fs::read_to_string(".dam/CURRENT").unwrap_or_else(|_| "main".to_string()).trim().to_string();
    let current_meta = load_stream_meta(&pending.source_stream);
    let destination_meta = load_stream_meta(&pending.target_stream);
    if active_stream != pending.source_stream
        || current_meta.as_ref().ok().and_then(|meta| meta.latest_seal.as_deref()) != Some(&pending.source_seal)
        || destination_meta.as_ref().ok().and_then(|meta| meta.latest_seal.as_deref()) != Some(&pending.target_seal)
    {
        println!("Merge aborted: stream heads changed since this proposal was created. Recalculate with `dam merge into <destination>`. ");
        return;
    }

    let mut prepared = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let workspace_root = match std::env::current_dir().and_then(|path| fs::canonicalize(path)) {
        Ok(path) => path,
        Err(error) => { println!("Merge aborted: could not resolve workspace: {error}"); return; }
    };
    for entry in &pending.files {
        let relative = match safe_relative_path(&entry.path) {
            Ok(path) => path,
            Err(error) => { println!("Merge aborted: {error}"); return; }
        };
        if !seen.insert(relative.clone()) {
            println!("Merge aborted: duplicate workspace path '{}'.", entry.path);
            return;
        }
        if let Err(error) = validate_merge_destination(&workspace_root, &relative, entry.is_dir) {
            println!("Merge aborted: {error}");
            return;
        }
        let contents = if entry.is_dir { None } else {
            match load_object(&entry.hash) {
                Ok(contents) => Some(contents),
                Err(error) => { println!("Merge aborted: {error}"); return; }
            }
        };
        prepared.push((relative, contents, entry.is_dir));
    }

    let backup_paths: Vec<PathBuf> = pending.files.iter()
        .filter(|entry| !entry.is_dir)
        .map(|entry| PathBuf::from(&entry.path))
        .collect();
    match crate::core::emergency_backup::create(
        &format!("Before applying merge from {}", pending.source_stream),
        &backup_paths,
    ) {
        Ok(Some(id)) => println!("Emergency backup saved as {id}. Recover with `dam recover {id}`."),
        Ok(None) => {}
        Err(error) => {
            println!("Merge aborted: could not create emergency backup: {error}");
            return;
        }
    }
 
    // Restore workspace files from the objects pool matching the merge resolution
    for (relative, contents, is_dir) in &prepared {
        if *is_dir {
            if let Err(error) = fs::create_dir_all(relative) {
                println!("Merge aborted while creating {}: {error}", relative.display());
                return;
            }
            continue;
        }
        if let Some(parent) = relative.parent() {
            if let Err(error) = fs::create_dir_all(parent) {
                println!("Merge aborted while creating {}: {error}", parent.display());
                return;
            }
        }
        if let Some(contents) = contents {
            if let Err(error) = fs::write(relative, contents) {
                println!("Merge aborted while writing {}: {error}", relative.display());
                return;
            }
        }
    }

    // Keep unrelated user staging intact around the merge seal.
    let original_staging = fs::read(".dam/staging.json").unwrap_or_else(|_| b"[]".to_vec());
    let paths_json: Vec<String> = pending.files.iter().map(|f| f.path.clone()).collect();
    if let Err(error) = fs::write(".dam/staging.json", serde_json::to_vec(&paths_json).unwrap_or_default()) {
        println!("Could not prepare merge seal: {error}");
        return;
    }

    // The target stream becomes active so the merge seal advances its head and has both histories as parents.
    if let Err(error) = fs::write(".dam/CURRENT", &pending.target_stream) {
        let _ = fs::write(".dam/staging.json", original_staging);
        println!("Could not activate merge destination '{}': {error}", pending.target_stream);
        return;
    }
    let msg = format!("Merge current stream '{}' into '{}'", pending.source_stream, pending.target_stream);
    let new_seal_id = run_seal(msg, vec![pending.source_seal.clone()]);
    let _ = fs::write(".dam/staging.json", original_staging);

    // Clean up candidate file
    fs::remove_file(pending_path).ok();

    println!("🌊 Successfully merged {} into {}; now on '{}' (seal {}).", pending.source_stream, pending.target_stream, pending.target_stream, new_seal_id);
}

fn load_stream_meta(name: &str) -> Result<StreamMeta, String> {
    let mut components = Path::new(name).components();
    if !matches!(components.next(), Some(std::path::Component::Normal(_))) || components.next().is_some() {
        return Err(format!("invalid stream name '{name}'"));
    }
    let path = Path::new(".dam/streams").join(name);
    let metadata = fs::symlink_metadata(&path).map_err(|error| format!("stream '{name}' does not exist: {error}"))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(format!("stream '{name}' is not a regular stream record"));
    }
    let content = fs::read_to_string(path).map_err(|error| error.to_string())?;
    serde_json::from_str(&content).map_err(|error| format!("invalid stream record '{name}': {error}"))
}

fn persist_pending_merge(path: &Path, pending: &PendingMerge) -> Result<(), String> {
    let serialized = serde_json::to_vec_pretty(pending).map_err(|error| error.to_string())?;
    fs::write(path, serialized).map_err(|error| error.to_string())
}

fn import_reviewed_proposal_files(pending: &mut PendingMerge) -> Result<(), String> {
    let destination = reconstruct_state(&pending.target_seal)
        .ok_or_else(|| "destination stream state is missing or invalid".to_string())?;
    let changed_paths: std::collections::HashSet<_> = changed_entries(pending, &destination)
        .into_iter().map(|(_, entry)| entry.path.clone()).collect();
    let root = Path::new(".dam/merge_workspace/current/proposal");
    for entry in pending.files.iter_mut().filter(|entry| changed_paths.contains(&entry.path) && !entry.is_dir) {
        let path = root.join(safe_relative_path(&entry.path)?);
        let metadata = fs::symlink_metadata(&path)
            .map_err(|error| format!("proposal for '{}' is unavailable: {error}", entry.path))?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(format!("proposal for '{}' is not a regular file", entry.path));
        }
        let contents = fs::read(&path).map_err(|error| error.to_string())?;
        let hash = format!("{:x}", Sha256::digest(&contents));
        let object_path = Path::new(".dam/objects").join(&hash);
        match fs::symlink_metadata(&object_path) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
                return Err(format!("object destination for '{}' is not a regular file", entry.path));
            }
            Ok(_) => { load_object(&hash)?; }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let file = fs::File::create(&object_path).map_err(|error| error.to_string())?;
                let mut encoder = ZlibEncoder::new(file, Compression::default());
                encoder.write_all(&contents).map_err(|error| error.to_string())?;
                encoder.finish().map_err(|error| error.to_string())?;
            }
            Err(error) => return Err(error.to_string()),
        }
        if hash != entry.hash {
            entry.hash = hash;
            pending.conflicts.retain(|conflict| conflict != &entry.path);
        }
    }
    write_review_workspace(pending, false)
}

fn safe_relative_path(value: &str) -> Result<PathBuf, String> {
    let path = Path::new(value);
    if path.as_os_str().is_empty() || path.is_absolute()
        || path.components().any(|component| !matches!(component, std::path::Component::Normal(_)))
        || path.components().next().is_some_and(|component| component.as_os_str() == ".dam")
    {
        return Err(format!("unsafe merge path '{value}'"));
    }
    Ok(path.to_path_buf())
}

fn validate_merge_destination(root: &Path, relative: &Path, is_dir: bool) -> Result<(), String> {
    let components: Vec<_> = relative.components().collect();
    let mut current = root.to_path_buf();
    for (index, component) in components.iter().enumerate() {
        current.push(component.as_os_str());
        let is_final = index + 1 == components.len();
        if let Ok(metadata) = fs::symlink_metadata(&current) {
            if metadata.file_type().is_symlink() {
                return Err(format!("'{}' traverses a symbolic link", relative.display()));
            }
            if !is_final && !metadata.is_dir() {
                return Err(format!("parent of '{}' is not a directory", relative.display()));
            }
            if is_final && is_dir && !metadata.is_dir() {
                return Err(format!("directory '{}' conflicts with a non-directory", relative.display()));
            }
            if is_final && !is_dir && !metadata.is_file() {
                return Err(format!("file '{}' is not a regular file", relative.display()));
            }
        }
    }
    Ok(())
}

fn ensure_review_directory(path: &Path) -> Result<(), String> {
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component.as_os_str());
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
                return Err(format!("review path '{}' is not a safe directory", current.display()));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&current).map_err(|error| error.to_string())?;
            }
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(())
}

fn load_object(hash: &str) -> Result<Vec<u8>, String> {
    if hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(format!("invalid object hash '{hash}'"));
    }
    let object_path = Path::new(".dam/objects").join(hash);
    let metadata = fs::symlink_metadata(&object_path)
        .map_err(|error| format!("missing object {hash}: {error}"))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(format!("object {hash} is not a regular file"));
    }
    let file = fs::File::open(&object_path).map_err(|error| format!("missing object {hash}: {error}"))?;
    let mut decoder = ZlibDecoder::new(file);
    let mut contents = Vec::new();
    decoder.read_to_end(&mut contents).map_err(|error| format!("corrupt object {hash}: {error}"))?;
    if format!("{:x}", Sha256::digest(&contents)) != hash {
        return Err(format!("object hash verification failed for {hash}"));
    }
    Ok(contents)
}

fn entry_for_path(files: &[FileEntry], path: &str) -> Option<FileEntry> {
    files.iter().find(|entry| entry.path == path).cloned()
}

fn diff_text_labeled(path: &str, old: Option<&[u8]>, new: Option<&[u8]>, old_label: &str, new_label: &str) -> String {
    let mut output = format!("--- {old_label}/{path}\n+++ {new_label}/{path}\n");
    let old_text = old.and_then(|bytes| std::str::from_utf8(bytes).ok());
    let new_text = new.and_then(|bytes| std::str::from_utf8(bytes).ok());
    match (old_text, new_text) {
        (Some(old), Some(new)) if old == new => return String::new(),
        (Some(old), Some(new)) => {
            let old_lines: Vec<_> = old.lines().collect();
            let new_lines: Vec<_> = new.lines().collect();
            let operations = line_diff_operations(&old_lines, &new_lines);
            append_changed_hunks(&mut output, &operations);
        }
        (None, Some(new)) => {
            let new_lines: Vec<_> = new.lines().collect();
            output.push_str(&format!("@@ -0,0 +1,{} @@\n", new_lines.len()));
            for line in new_lines { output.push_str(&format!("+{line}\n")); }
        }
        (Some(old), None) => {
            let old_lines: Vec<_> = old.lines().collect();
            output.push_str(&format!("@@ -1,{} +0,0 @@\n", old_lines.len()));
            for line in old_lines { output.push_str(&format!("-{line}\n")); }
        }
        (None, None) => output.push_str("(no text diff available)\n"),
    }
    output
}

#[derive(Clone, Copy)]
enum DiffOp<'a> {
    Equal,
    Delete(usize, &'a str),
    Insert(usize, &'a str),
}

fn line_diff_operations<'a>(old: &[&'a str], new: &[&'a str]) -> Vec<DiffOp<'a>> {
    if old.len().saturating_mul(new.len()) > 20_000 {
        let prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count();
        let suffix = old[prefix..].iter().rev().zip(new[prefix..].iter().rev())
            .take_while(|(a, b)| a == b).count();
        let mut operations = Vec::new();
        operations.extend((0..prefix).map(|_| DiffOp::Equal));
        operations.extend((prefix..old.len().saturating_sub(suffix)).map(|index| DiffOp::Delete(index + 1, old[index])));
        operations.extend((prefix..new.len().saturating_sub(suffix)).map(|index| DiffOp::Insert(index + 1, new[index])));
        for _ in 0..suffix {
            operations.push(DiffOp::Equal);
        }
        return operations;
    }

    let mut lcs = vec![vec![0usize; new.len() + 1]; old.len() + 1];
    for i in (0..old.len()).rev() {
        for j in (0..new.len()).rev() {
            lcs[i][j] = if old[i] == new[j] {
                lcs[i + 1][j + 1] + 1
            } else {
                lcs[i + 1][j].max(lcs[i][j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut operations = Vec::new();
    while i < old.len() || j < new.len() {
        if i < old.len() && j < new.len() && old[i] == new[j] {
            operations.push(DiffOp::Equal);
            i += 1;
            j += 1;
        } else if i < old.len() && (j == new.len() || lcs[i + 1][j] >= lcs[i][j + 1]) {
            operations.push(DiffOp::Delete(i + 1, old[i]));
            i += 1;
        } else {
            operations.push(DiffOp::Insert(j + 1, new[j]));
            j += 1;
        }
    }
    operations
}

fn append_changed_hunks(output: &mut String, operations: &[DiffOp<'_>]) {
    let mut index = 0;
    while index < operations.len() {
        if matches!(operations[index], DiffOp::Equal) {
            index += 1;
            continue;
        }
        let start = index;
        while index < operations.len() && !matches!(operations[index], DiffOp::Equal) { index += 1; }
        let hunk = &operations[start..index];
        let old_start = hunk.iter().find_map(|op| match op { DiffOp::Delete(line, _) => Some(*line), _ => None })
            .or_else(|| hunk.iter().find_map(|op| match op { DiffOp::Insert(line, _) => Some(line.saturating_sub(1)), _ => None })).unwrap_or(0);
        let new_start = hunk.iter().find_map(|op| match op { DiffOp::Insert(line, _) => Some(*line), _ => None })
            .or_else(|| hunk.iter().find_map(|op| match op { DiffOp::Delete(line, _) => Some(line.saturating_sub(1)), _ => None })).unwrap_or(0);
        let old_count = hunk.iter().filter(|op| matches!(op, DiffOp::Delete(..))).count();
        let new_count = hunk.iter().filter(|op| matches!(op, DiffOp::Insert(..))).count();
        output.push_str(&format!("@@ -{old_start},{old_count} +{new_start},{new_count} @@\n"));
        for op in hunk {
            match op {
                DiffOp::Delete(_, line) => output.push_str(&format!("-{line}\n")),
                DiffOp::Insert(_, line) => output.push_str(&format!("+{line}\n")),
                DiffOp::Equal => unreachable!(),
            }
        }
    }
}

fn entry_contents(entry: Option<&FileEntry>) -> Result<Option<Vec<u8>>, String> {
    entry.filter(|entry| !entry.is_dir).map(|entry| load_object(&entry.hash)).transpose()
}

fn write_review_workspace(pending: &PendingMerge, reset_proposals: bool) -> Result<(), String> {
    let root = Path::new(".dam/merge_workspace/current");
    let proposal_root = root.join("proposal");
    let diffs_root = root.join("diffs");
    ensure_review_directory(root)?;
    ensure_review_directory(&proposal_root)?;
    if reset_proposals {
        fs::remove_dir_all(&proposal_root).map_err(|error| error.to_string())?;
        ensure_review_directory(&proposal_root)?;
    }
    match fs::symlink_metadata(&diffs_root) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            return Err("merge diffs path is not a real directory".into());
        }
        Ok(_) => fs::remove_dir_all(&diffs_root).map_err(|error| error.to_string())?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.to_string()),
    }
    ensure_review_directory(&diffs_root)?;
    let target = reconstruct_state(&pending.target_seal).ok_or_else(|| "target state is missing or invalid".to_string())?;
    let source = reconstruct_state(&pending.source_seal).ok_or_else(|| "source state is missing or invalid".to_string())?;
    let mut manifest_files = Vec::new();
    let mut summary = format!("{} → {}\n", pending.source_stream, pending.target_stream);
    let changed = changed_entries(pending, &target);
    for (index, entry) in changed {
        let relative = safe_relative_path(&entry.path)?;
        let destination_entry = entry_for_path(&target, &entry.path);
        let current_entry = entry_for_path(&source, &entry.path);
        let destination = entry_contents(destination_entry.as_ref())?;
        let current = entry_contents(current_entry.as_ref())?;
        let proposal = entry_contents(Some(entry))?;
        let current_diff = diff_text_labeled(
            &entry.path, destination.as_deref(), current.as_deref(),
            &pending.target_stream, &pending.source_stream,
        );
        let proposal_diff = diff_text_labeled(
            &entry.path, destination.as_deref(), proposal.as_deref(),
            &pending.target_stream, "merged-proposal",
        );

        let current_diff_relative = PathBuf::from("diffs").join(format!("{}.current.diff", relative.display()));
        let proposal_diff_relative = PathBuf::from("diffs").join(format!("{}.proposal.diff", relative.display()));
        for (relative_diff, text) in [(&current_diff_relative, &current_diff), (&proposal_diff_relative, &proposal_diff)] {
            let path = root.join(relative_diff);
            if let Some(parent) = path.parent() { ensure_review_directory(parent)?; }
            fs::write(path, text).map_err(|error| error.to_string())?;
        }

        let proposal_relative = if entry.is_dir { None } else { Some(PathBuf::from("proposal").join(&relative)) };
        if let Some(relative_proposal) = &proposal_relative {
            let path = root.join(relative_proposal);
            if let Some(parent) = path.parent() { ensure_review_directory(parent)?; }
            if fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
                return Err(format!("proposal path '{}' is a symbolic link", entry.path));
            }
            if reset_proposals || !path.exists() {
                fs::write(path, proposal.unwrap_or_default()).map_err(|error| error.to_string())?;
            }
        }

        let is_conflict = pending.conflict_paths.contains(&entry.path);
        let is_unresolved = pending.conflicts.contains(&entry.path);
        let change = if is_conflict && is_unresolved { "unresolved-conflict" }
            else if is_conflict { "resolved-conflict" }
            else if destination_entry.is_none() { "added" }
            else { "modified" };
        summary.push_str(&format!("{index}. {change}: {}{}\n", entry.path,
            if pending.conflicts.contains(&entry.path) { " [unresolved]" } else { "" }));
        manifest_files.push(MergeWorkspaceFile {
            path: entry.path.clone(),
            change,
            current_hash: current_entry.as_ref().map(|file| file.hash.clone()),
            destination_hash: destination_entry.as_ref().map(|file| file.hash.clone()),
            proposed_hash: Some(entry.hash.clone()),
            conflict: is_conflict,
            resolved_conflict: is_conflict && !is_unresolved,
            current_diff_path: Some(format!("diffs/{}.current.diff", entry.path)),
            proposal_diff_path: Some(format!("diffs/{}.proposal.diff", entry.path)),
            proposal_file: proposal_relative.map(|_| format!("proposal/{}", entry.path)),
        });
    }
    if manifest_files.is_empty() { summary.push_str("No changed files.\n"); }
    let manifest = MergeWorkspaceManifest {
        format_version: 1,
        action: "merge_current_into_destination",
        current_stream: &pending.source_stream,
        destination_stream: &pending.target_stream,
        policy: &pending.policy,
        base_seal: &pending.base_seal,
        current_seal: &pending.source_seal,
        destination_seal: &pending.target_seal,
        files: manifest_files,
    };
    let manifest_path = root.join("manifest.json");
    if fs::symlink_metadata(&manifest_path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        return Err("merge manifest is a symbolic link".into());
    }
    fs::write(&manifest_path, serde_json::to_vec_pretty(&manifest).map_err(|error| error.to_string())?)
        .map_err(|error| error.to_string())?;
    let files_path = root.join("files.txt");
    if fs::symlink_metadata(&files_path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        return Err("merge file list is a symbolic link".into());
    }
    fs::write(files_path, summary).map_err(|error| error.to_string())
}

fn changed_entries<'a>(pending: &'a PendingMerge, destination: &[FileEntry]) -> Vec<(usize, &'a FileEntry)> {
    pending.files.iter().enumerate().filter(|(_, entry)| {
        pending.conflicts.contains(&entry.path) || pending.conflict_paths.contains(&entry.path) || !destination.iter().any(|current| {
            current.path == entry.path && current.is_dir == entry.is_dir && current.hash == entry.hash
        })
    }).enumerate().map(|(visible_index, (_, entry))| (visible_index + 1, entry)).collect()
}

fn print_changed_files(_pending: &PendingMerge) {
    match fs::read_to_string(".dam/merge_workspace/current/files.txt") {
        Ok(report) => print!("{report}"),
        Err(_) => println!("Changed-file list unavailable; inspect the saved merge proposal."),
    }
}

fn open_review_folder() -> Result<(), String> {
    if !(io::stdin().is_terminal() && io::stdout().is_terminal()) {
        return Err("opening the review folder requires an interactive terminal".into());
    }
    let path = Path::new(".dam/merge_workspace/current");
    #[cfg(target_os = "windows")]
    let status = std::process::Command::new("explorer").arg(path).status();
    #[cfg(target_os = "macos")]
    let status = std::process::Command::new("open").arg(path).status();
    #[cfg(all(unix, not(target_os = "macos")))]
    let status = std::process::Command::new("xdg-open").arg(path).status();
    #[cfg(not(any(unix, target_os = "windows")))]
    let status: Result<std::process::ExitStatus, io::Error> = Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "opening folders is not supported on this platform",
    ));

    let status = status.map_err(|error| format!("could not start the system folder opener: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("system folder opener exited with {status}"))
    }
}

fn show_file_diff(pending: &mut PendingMerge, number: usize) {
    let target = reconstruct_state(&pending.target_seal).unwrap_or_default();
    let Some((_, entry)) = changed_entries(pending, &target).into_iter().find(|(visible, _)| *visible == number) else {
        println!("No file #{number} in this proposal.");
        return;
    };
    let selected_path = entry.path.clone();
    match import_reviewed_proposal_files(pending) {
        Ok(()) => {
            if let Ok(manifest) = fs::read_to_string(".dam/merge_workspace/current/manifest.json") {
                if let Ok(value) = serde_json::from_str::<serde_json::Value>(&manifest) {
                    if let Some(file) = value["files"].as_array().and_then(|files| files.iter().find(|file| file["path"] == selected_path)) {
                        for key in ["current_diff_path", "proposal_diff_path"] {
                            if let Some(relative) = file[key].as_str() {
                                println!("{}", if key == "current_diff_path" { "Current stream changes:" } else { "Final proposal changes:" });
                                match fs::read_to_string(Path::new(".dam/merge_workspace/current").join(relative)) {
                                    Ok(diff) if !diff.is_empty() => print!("{diff}"),
                                    Ok(_) => println!("  (no text changes)"),
                                    Err(error) => println!("  Could not read diff: {error}"),
                                }
                            }
                        }
                    }
                }
            }
            println!("Proposal file: .dam/merge_workspace/current/proposal/{}", selected_path);
        }
        Err(error) => println!("Could not load diff: {error}"),
    }
}

fn resolve_conflict(pending: &mut PendingMerge, number: usize, choice: &str) -> Result<(), String> {
    let path = pending.conflicts.get(number.checked_sub(1).ok_or("conflict numbers start at 1")?)
        .ok_or_else(|| format!("no conflict #{number}"))?.clone();
    let selected = match choice {
        "target" => reconstruct_state(&pending.target_seal).and_then(|files| entry_for_path(&files, &path)),
        "current" | "incoming" => reconstruct_state(&pending.source_seal).and_then(|files| entry_for_path(&files, &path)),
        _ => return Err("choose 'target' or 'current'".into()),
    };
    if let Some(existing) = pending.files.iter_mut().find(|entry| entry.path == path) {
        if let Some(selected) = selected { *existing = selected; }
        else { pending.files.retain(|entry| entry.path != path); }
    } else if let Some(selected) = selected { pending.files.push(selected); }
    pending.conflicts.retain(|conflict| conflict != &path);
    if let Some(entry) = pending.files.iter().find(|entry| entry.path == path) {
        write_proposal_entry(entry)?;
    } else {
        let proposal_path = Path::new(".dam/merge_workspace/current/proposal").join(safe_relative_path(&path)?);
        match fs::remove_file(proposal_path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(())
}

fn write_proposal_entry(entry: &FileEntry) -> Result<(), String> {
    if entry.is_dir { return Ok(()); }
    let relative = safe_relative_path(&entry.path)?;
    let path = Path::new(".dam/merge_workspace/current/proposal").join(relative);
    if let Some(parent) = path.parent() { ensure_review_directory(parent)?; }
    if fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        return Err(format!("proposal path '{}' is a symbolic link", entry.path));
    }
    fs::write(path, load_object(&entry.hash)?).map_err(|error| error.to_string())
}

fn edit_proposal_file(pending: &mut PendingMerge, number: usize) -> Result<(), String> {
    let index = number.checked_sub(1).ok_or("file numbers start at 1")?;
    let entry = pending.files.get(index).ok_or_else(|| format!("no file #{number}"))?.clone();
    if entry.is_dir { return Err("directory entries cannot be edited".into()); }
    let relative = safe_relative_path(&entry.path)?;
    let path = Path::new(".dam/merge_workspace/current/proposal").join(relative);
    let parent = path.parent().ok_or("proposal file has no parent")?;
    ensure_review_directory(parent)?;
    if fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        return Err("proposal file is a symbolic link".into());
    }
    let editor = std::env::var("VISUAL").or_else(|_| std::env::var("EDITOR"))
        .map_err(|_| "set EDITOR or VISUAL to edit proposed files".to_string())?;
    let mut parts = editor.split_whitespace();
    let program = parts.next().ok_or("EDITOR is empty")?;
    let status = std::process::Command::new(program).args(parts).arg(&path).status()
        .map_err(|error| format!("could not launch editor: {error}"))?;
    if !status.success() { return Err(format!("editor exited with {status}")); }
    let contents = fs::read(&path).map_err(|error| error.to_string())?;
    let hash = format!("{:x}", Sha256::digest(&contents));
    let object = Path::new(".dam/objects").join(&hash);
    if !object.exists() {
        let file = fs::File::create(&object).map_err(|error| error.to_string())?;
        let mut encoder = ZlibEncoder::new(file, Compression::default());
        encoder.write_all(&contents).map_err(|error| error.to_string())?;
        encoder.finish().map_err(|error| error.to_string())?;
    }
    pending.files[index].hash = hash;
    pending.conflicts.retain(|conflict| conflict != &entry.path);
    Ok(())
}

fn load_seal(id: &str) -> Option<Seal> {
    if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-') {
        return None;
    }
    let path = format!(".dam/seals/{}.json", id);
    if let Ok(content) = fs::read_to_string(path) {
        serde_json::from_str::<Seal>(&content).ok()
    } else {
        None
    }
}

fn reconstruct_state(head: &str) -> Option<Vec<FileEntry>> {
    let mut chain = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut current = Some(head.to_string());
    while let Some(id) = current {
        if !seen.insert(id.clone()) { return None; }
        let seal = load_seal(&id)?;
        current = seal.parents.first().cloned();
        chain.push(seal);
    }
    let mut state = std::collections::BTreeMap::new();
    for seal in chain.into_iter().rev() {
        for entry in seal.files {
            state.insert(entry.path.clone(), entry);
        }
    }
    Some(state.into_values().collect())
}

// Climb backward tracking parent lines using standard breath-first search to find intersection
fn find_common_ancestor(a: &str, b: &str) -> Option<String> {
    fn distances(head: &str) -> std::collections::HashMap<String, usize> {
        let mut distances = std::collections::HashMap::new();
        let mut queue = std::collections::VecDeque::from([(head.to_string(), 0usize)]);
        while let Some((id, distance)) = queue.pop_front() {
            if distances.contains_key(&id) { continue; }
            distances.insert(id.clone(), distance);
            if let Some(seal) = load_seal(&id) {
                for parent in seal.parents {
                    queue.push_back((parent, distance + 1));
                }
            }
        }
        distances
    }

    let a_distances = distances(a);
    let b_distances = distances(b);
    a_distances
        .iter()
        .filter_map(|(id, a_distance)| {
            b_distances.get(id).map(|b_distance| {
                (id.clone(), a_distance + b_distance, (*a_distance).max(*b_distance))
            })
        })
        .min_by_key(|(_, total_distance, depth)| (*total_distance, *depth))
        .map(|(id, _, _)| id)
}

#[cfg(test)]
mod tests {
    use super::{diff_text_labeled, safe_relative_path};
    use std::path::PathBuf;

    #[test]
    fn line_diff_shows_current_and_proposed_changes() {
        let diff = diff_text_labeled("note.txt", Some(b"old\nstays\n"), Some(b"new\nstays\n"), "source", "merged");
        assert!(diff.contains("--- source/note.txt"));
        assert!(diff.contains("+++ merged/note.txt"));
        assert!(diff.contains("@@ -1,1 +1,1 @@"));
        assert!(diff.contains("-old"));
        assert!(diff.contains("+new"));
        assert!(!diff.contains("stays"));
    }

    #[test]
    fn identical_files_have_no_diff_output() {
        assert!(diff_text_labeled("same.txt", Some(b"same\n"), Some(b"same\n"), "source", "merged").is_empty());
    }

    #[test]
    fn large_text_replacement_does_not_dump_unchanged_lines() {
        let old = (0..200).map(|line| format!("line {line}\n")).collect::<String>();
        let new = old.replace("line 100\n", "updated 100\n");
        let diff = diff_text_labeled("large.txt", Some(old.as_bytes()), Some(new.as_bytes()), "source", "merged");
        assert!(diff.contains("@@ -101,1 +101,1 @@"));
        assert!(diff.contains("-line 100"));
        assert!(diff.contains("+updated 100"));
        assert!(!diff.contains("line 99"));
    }

    #[test]
    fn unsafe_merge_paths_are_rejected() {
        assert!(safe_relative_path("../outside").is_err());
        assert!(safe_relative_path(".dam/config.toml").is_err());
        assert!(safe_relative_path("/absolute").is_err());
        assert_eq!(safe_relative_path("src/main.rs").unwrap(), PathBuf::from("src/main.rs"));
    }
}