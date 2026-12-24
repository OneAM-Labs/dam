use std::fs;
use std::path::Path;
use crate::commands::apply;
use crate::commands::seal;
use crate::commands::stream;

pub fn run(name: String) {
    let path = format!(".dam/streams/{}", name);

    if !Path::new(&path).exists() {
        println!("Stream does not exist. Use 'dam stream create {}' first.", name);
        return;
    }

    let staging_content = fs::read_to_string(".dam/staging.json").unwrap_or_else(|_| "[]".to_string());
    let staged_paths: Vec<String> = serde_json::from_str(&staging_content).unwrap_or_default();

    if !staged_paths.is_empty() {
        println!("\n⚠️  Unsaved continuity detected in your active workspace.");
        if crate::prompts::confirm(
            "Create temporary Continuity Snapshot (Seal) before flowing? (y/N): ",
            false,
            true,
        ) {
            let active = fs::read_to_string(".dam/CURRENT").unwrap_or_else(|_| "unknown".to_string());
            let snapshot_msg = format!("Continuity auto-snapshot before flowing from {} to {}", active.trim(), name);
            if seal::run(snapshot_msg, Vec::new()).is_empty() {
                println!("Flow cancelled. Could not seal staged work.");
                return;
            }
        } else {
            println!("Flow cancelled. Seal staged work or clear staging before switching streams.");
            return;
        }
    }

    let meta = stream::get_or_create_meta(&name);
    if let Some(seal_id) = meta.latest_seal {
        let restore_outcome = apply::run_with_outcome(seal_id, false);
        if restore_outcome == apply::ApplyOutcome::Failed {
            println!("Flow cancelled. You are still on the current stream.");
            return;
        }
        fs::write(".dam/CURRENT", &name).unwrap();
        if restore_outcome == apply::ApplyOutcome::DeclinedOverwrite {
            println!(
                "🌊 Flow moved to stream: {} (workspace unchanged; restore skipped)",
                name
            );
        } else {
            println!("🌊 Flow successfully moved to stream: {}", name);
        }
    } else {
        fs::write(".dam/CURRENT", &name).unwrap();
        println!("🌊 Flow moved to stream: {} (no snapshot to restore; workspace unchanged)", name);
    }
}