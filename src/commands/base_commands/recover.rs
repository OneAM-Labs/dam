use crate::core::emergency_backup;
use std::path::Path;

pub fn run(backup_id: Option<String>, list: bool, preview: bool) {
    if !Path::new(".dam").is_dir() {
        println!("No reservoir found.");
        return;
    }

    if list {
        match emergency_backup::list() {
            Ok(backups) if backups.is_empty() => println!("No emergency backups found."),
            Ok(backups) => {
                println!("\n--- Emergency Backups (Newest First) ---");
                for backup in backups {
                    println!(
                        "  {} | {} | {} file(s) | {}",
                        backup.id,
                        backup.created_at,
                        backup.files.len(),
                        backup.reason
                    );
                }
                println!("\nRecover one with: dam recover <BACKUP_ID>");
            }
            Err(error) => println!("Error listing emergency backups: {error}"),
        }
        return;
    }

    let Some(backup_id) = backup_id else {
        println!("Choose a backup ID or use `dam recover --list`.");
        return;
    };
    let recovery = match emergency_backup::prepare_restore(&backup_id) {
        Ok(recovery) => recovery,
        Err(error) => {
            println!("Error preparing recovery: {error}");
            return;
        }
    };

    println!("\nEmergency backup {} ({})", recovery.manifest.id, recovery.manifest.created_at);
    println!("Reason: {}", recovery.manifest.reason);
    for entry in &recovery.manifest.files {
        println!("  {}", entry.path);
    }
    if preview {
        println!("Preview only; no files were changed.");
        return;
    }
    if !crate::prompts::confirm(
        "Restore these files, overwriting current workspace contents? (y/N): ",
        false,
        false,
    ) {
        println!("Recovery cancelled; no files were changed.");
        return;
    }

    let current_paths: Vec<_> = recovery
        .manifest
        .files
        .iter()
        .map(|entry| std::path::PathBuf::from(&entry.path))
        .collect();
    match emergency_backup::create(&format!("Before recovery {}", backup_id), &current_paths) {
        Ok(Some(id)) => println!("Saved current files as emergency backup {id}."),
        Ok(None) => {}
        Err(error) => {
            println!("Recovery cancelled: could not back up current files: {error}");
            return;
        }
    }
    match emergency_backup::write_restore(recovery) {
        Ok(()) => println!("Emergency backup restored successfully."),
        Err(error) => println!("Recovery stopped after a write error: {error}"),
    }
}
