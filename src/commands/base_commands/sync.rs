use crate::platforms;
use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::sync::{atomic::{AtomicBool, Ordering}, Arc};
use std::thread;
use std::time::Duration;

fn log_verbose(verbose: bool, message: &str) {
    if verbose {
        println!("{}", message);
    }
}

fn server_mode_enabled() -> bool {
    crate::prompts::env_enabled("DAM_SERVER_MODE")
        || fs::read_to_string(".dam/config.toml")
            .ok()
            .and_then(|content| crate::commands::base_commands::settings::get_toml_val(&content, "server_mode"))
            .is_some_and(|value| value.eq_ignore_ascii_case("true"))
}

fn report_sync_error(operation: &str, stream: &str, error: &dyn std::fmt::Display) {
    if server_mode_enabled() {
        println!(
            "{}",
            serde_json::json!({
                "type": "error",
                "command": "sync",
                "operation": operation,
                "stream": stream,
                "message": error.to_string(),
            })
        );
    } else {
        println!("❌ {} failed for '{}': {}", operation, stream, error);
    }
}

fn push_requires_force(remote_commits_missing_locally: usize, force: bool) -> bool {
    remote_commits_missing_locally > 0 && !force
}

fn count_local_seal_chain(latest: Option<String>, seals_dir: &Path) -> usize {
    let mut next = latest;
    let mut seen = std::collections::HashSet::new();
    let mut count = 0;

    while let Some(id) = next {
        if !seen.insert(id.clone()) {
            break;
        }
        let seal_path = seals_dir.join(format!("{id}.json"));
        let seal = fs::read_to_string(seal_path)
            .ok()
            .and_then(|content| serde_json::from_str::<crate::commands::seal::Seal>(&content).ok())
            .filter(|seal| seal.id == id);
        let Some(seal) = seal else {
            break;
        };
        count += 1;
        next = seal.parents.first().cloned();
    }

    count
}

fn with_spinner<R, F: FnOnce() -> R>(verbose: bool, message: &str, f: F) -> R {
    if verbose {
        println!("{}", message);
        return f();
    }

    print!("{} ", message);
    io::stdout().flush().unwrap();

    let running = Arc::new(AtomicBool::new(true));
    let spinner_running = running.clone();
    let message_owned = message.to_string();
    let message_for_spinner = message_owned.clone();

    let handle = thread::spawn(move || {
        let frames = ['|', '/', '-', '\\'];
        let mut idx = 0;
        while spinner_running.load(Ordering::Relaxed) {
            print!("\r{} {}", message_for_spinner, frames[idx]);
            io::stdout().flush().unwrap();
            idx = (idx + 1) % frames.len();
            thread::sleep(Duration::from_millis(120));
        }
    });

    let result = f();
    running.store(false, Ordering::Relaxed);
    let _ = handle.join();
    print!("\r{} done\n", message_owned);
    io::stdout().flush().unwrap();
    result
}

/// Plain output with no spinner: push prints its own per-file progress, and a spinner's
/// `\r` redraw would overwrite it (and print "done" even when the push failed).
fn with_progress<R, F: FnOnce() -> R>(message: &str, f: F) -> R {
    println!("{}", message);
    f()
}

fn without_spinner<R, F: FnOnce() -> R>(verbose: bool, message: &str, f: F) -> R {
    if verbose {
        println!("{}", message);
        return f();
    }

    print!("{} ", message);
    io::stdout().flush().unwrap();
    let result = f();
    println!("done");
    io::stdout().flush().unwrap();
    result
}

pub fn run(
    stream: Option<String>,
    action: Option<String>,
    platform_arg: Option<String>,
    force: bool,
    diff_only: bool,
    verbose: bool,
    clone_url: Option<String>,
) -> bool {
    let verbose = verbose || server_mode_enabled();
    let mut succeeded = true;
    let provider_name = platform_arg.unwrap_or_else(|| "github".to_string());
    println!(
        "\n--- [DAM CLOUD SYNC: {}] ---",
        provider_name.to_uppercase()
    );

    let streams_to_sync = if let Some(ref s) = stream {
        let path = format!(".dam/streams/{}", s);
        if !Path::new(&path).exists() {
            println!(
                "❌ Error: Stream '{}' does not exist. Aborting synchronization.",
                s
            );
            return false;
        }
        vec![s.clone()]
    } else {
        let current = fs::read_to_string(".dam/CURRENT")
            .unwrap_or_else(|_| "main".to_string())
            .trim()
            .to_string();
        vec![current]
    };

    log_verbose(verbose, &format!("Sync target resolved: provider={}, force={}, stream={:?}, clone={:?}", provider_name, force, stream, clone_url));

    if let Some(clone_source) = clone_url {
        println!("🔄 Clone-based sync requested. Importing URL/Repo: {}", clone_source);
        crate::commands::import::run(clone_source, false, None);
        return true;
    }

    if action
        .as_deref()
        .is_some_and(|action| action.eq_ignore_ascii_case("push"))
    {
        for stream_name in &streams_to_sync {
            let latest_seal = crate::commands::stream::get_or_create_meta(stream_name).latest_seal;
            if count_local_seal_chain(latest_seal, Path::new(".dam/seals")) == 0 {
                println!("❌ Cannot push stream '{}': it has no valid local seals. Create a seal first.", stream_name);
                return false;
            }
        }
    }

    let provider = platforms::get_provider(&provider_name);

    for s in streams_to_sync {
        if s == "main" && !force && !diff_only {
            println!("\n⚠️  You are about to synchronize the main Stream.");
            println!(
                "This is generally discouraged because it is intended to remain your stable development Stream."
            );
            if !crate::prompts::confirm("Continue? (y/N): ", false, false) {
                println!("Skipping main stream.");
                if server_mode_enabled() {
                    succeeded = false;
                }
                continue;
            }
        }

        println!("\n🔄 Synchronizing Stream: {}", s);

        if diff_only {
            if let Err(error) = provider.show_diff(&s) {
                report_sync_error("diff", &s, error.as_ref());
                succeeded = false;
            }
            continue;
        }

        if let Some(ref act) = action {
            match act.to_lowercase().as_str() {
                "push" => {
                    if !force {
                        match provider.check_diff(&s) {
                            Ok((_, behind)) if push_requires_force(behind, force) => {
                                if server_mode_enabled() {
                                    println!("{}", serde_json::json!({
                                        "type": "conflict",
                                        "command": "sync",
                                        "operation": "push",
                                        "stream": s,
                                        "remote_changes_missing_locally": behind,
                                        "message": "Push refused to avoid overwriting remote history.",
                                        "next": ["dam sync --diff", "dam sync --action pull", "dam sync --action push --force"]
                                    }));
                                } else {
                                    println!("Remote history has {behind} change(s) not present locally. Push was not attempted.");
                                    println!("Review with 'dam sync --diff'; use 'dam sync --action push --force' only if you intend to replace remote history.");
                                }
                                succeeded = false;
                                continue;
                            }
                            Err(error) => {
                                report_sync_error("pre-push check", &s, error.as_ref());
                                succeeded = false;
                                continue;
                            }
                            _ => {}
                        }
                    }
                    let result = with_progress(&format!("Pushing stream '{}'...", s), || provider.push(&s, force));
                    if let Err(e) = result {
                        report_sync_error("push", &s, e.as_ref());
                        succeeded = false;
                    } else {
                        crate::commands::stream::mark_synced(&s, "push", &provider_name);
                    }
                }
                "pull" => {
                    let previous = crate::commands::stream::get_or_create_meta(&s).latest_seal;
                    let result = without_spinner(verbose, &format!("Pulling stream '{}'...", s), || provider.pull(&s, force));
                    if let Err(e) = result {
                        report_sync_error("pull", &s, e.as_ref());
                        succeeded = false;
                    } else {
                        crate::commands::stream::mark_synced(&s, "pull", &provider_name);
                        let current = crate::commands::stream::get_or_create_meta(&s).latest_seal;
                        if current != previous || force {
                            apply_workspace_if_current(&s, verbose, force);
                            verify_sync_status(&*provider, &s, verbose);
                        } else {
                            println!("Remote history was downloaded; local active seal was preserved.");
                        }
                    }
                }
                _ => {
                    println!("Error: Unknown action '{}'.", act);
                    succeeded = false;
                }
            }
            continue;
        }

        // Interactive Diff
        let diff_result = with_spinner(verbose, &format!("Checking remote diff for '{}'...", s), || provider.check_diff(&s));
        match diff_result {
            Ok((ahead, behind)) => {
                if ahead == 0 && behind == 0 {
                    println!("✅ Stream '{}' is completely up to date.", s);
                    continue;
                }

                println!("📊 State Diff for {}:", s);
                if ahead > 0 {
                    println!("  ↑ {} local seal(s) ahead.", ahead);
                }
                if behind > 0 {
                    println!("  ↓ {} remote change(s) missing.", behind);
                }

                if ahead > 0 && behind > 0 {
                    println!("⚠️  DIVERGENT HISTORIES in '{}'", s);
                    println!("  [1] Pull remote history (then choose which timeline stays active)");
                    println!("  [2] Show file-level diff");
                    println!("  [3] Skip (no changes to the active timeline)");
                    print!("Choice [1/2/3]: ");
                    let _ = io::stdout().flush();
                    let mut choice = String::new();
                    let _ = crate::prompts::read_line(&mut choice);

                    if choice.trim() == "1" {
                        let previous = crate::commands::stream::get_or_create_meta(&s).latest_seal;
                        let result = without_spinner(verbose, &format!("Pulling stream '{}'...", s), || provider.pull(&s, force));
                        if let Err(e) = result {
                            report_sync_error("pull", &s, e.as_ref());
                            succeeded = false;
                        } else {
                            crate::commands::stream::mark_synced(&s, "pull", &provider_name);
                            let current = crate::commands::stream::get_or_create_meta(&s).latest_seal;
                            if current != previous || force {
                                apply_workspace_if_current(&s, verbose, force);
                                verify_sync_status(&*provider, &s, verbose);
                            } else {
                                println!("Remote history was downloaded; local active seal was preserved.");
                            }
                        }
                    } else if choice.trim() == "2" {
                        if let Err(error) = provider.show_diff(&s) {
                            report_sync_error("diff", &s, error.as_ref());
                            succeeded = false;
                        }
                    }
                } else if ahead > 0 {
                    if crate::prompts::confirm(
                        &format!("Push local seals for '{}'? (y/N): ", s),
                        false,
                        true,
                    ) {
                        let result = with_progress(&format!("Pushing stream '{}'...", s), || provider.push(&s, force));
                        if let Err(e) = result {
                            report_sync_error("push", &s, e.as_ref());
                            succeeded = false;
                        } else {
                            crate::commands::stream::mark_synced(&s, "push", &provider_name);
                            verify_sync_status(&*provider, &s, verbose);
                        }
                    }
                } else if behind > 0 {
                    if crate::prompts::confirm(
                        &format!("Pull latest changes for '{}'? (y/N): ", s),
                        false,
                        true,
                    ) {
                        let previous = crate::commands::stream::get_or_create_meta(&s).latest_seal;
                        let result = without_spinner(verbose, &format!("Pulling stream '{}'...", s), || provider.pull(&s, force));
                        if let Err(e) = result {
                            report_sync_error("pull", &s, e.as_ref());
                            succeeded = false;
                        } else {
                            crate::commands::stream::mark_synced(&s, "pull", &provider_name);
                            let current = crate::commands::stream::get_or_create_meta(&s).latest_seal;
                            if current != previous || force {
                                apply_workspace_if_current(&s, verbose, force);
                                verify_sync_status(&*provider, &s, verbose);
                            } else {
                                println!("Remote history was downloaded; local active seal was preserved.");
                            }
                        }
                    }
                }
            }
            Err(e) => {
                report_sync_error("diff", &s, e.as_ref());
                succeeded = false;
            }
        }
    }
    succeeded
}

fn verify_sync_status(provider: &dyn platforms::SyncProvider, stream: &str, verbose: bool) {
    println!("\n🔍 Verifying DAM sync state for '{}'...", stream);
    // Retry verification a few times to account for remote eventual consistency after pushes.
    let mut attempt = 0;
    let max_attempts = 5;
    loop {
        attempt += 1;
        match with_spinner(verbose, &format!("Verifying sync status for '{}' (attempt {}/{})...", stream, attempt, max_attempts), || provider.check_diff(stream)) {
            Ok((ahead, behind)) => {
                if ahead == 0 && behind == 0 {
                    println!("✅ Verification succeeded: '{}' is synchronized.", stream);
                    return;
                } else {
                    println!("⚠️ Verification detected remaining differences for '{}':", stream);
                    if ahead > 0 {
                        println!("  ↑ {} local seal(s) still ahead.", ahead);
                    }
                    if behind > 0 {
                        println!("  ↓ {} remote DAM-formatted change(s) still missing.", behind);
                    }
                    if attempt >= max_attempts {
                        println!("  Suggestion: re-run 'dam sync --action pull' or inspect the remote repository history.");
                        return;
                    }
                    // Wait briefly before retrying to allow GitHub eventual consistency
                    std::thread::sleep(std::time::Duration::from_millis(600));
                    continue;
                }
            }
            Err(e) => {
                println!("❌ Verification failed for '{}': {}", stream, e);
                return;
            }
        }
    }
}

/// Helper function to automatically update workspace files on disk after pulling active stream
fn apply_workspace_if_current(stream: &str, verbose: bool, force: bool) {
    let current_stream = fs::read_to_string(".dam/CURRENT")
        .unwrap_or_else(|_| "main".to_string())
        .trim()
        .to_string();
    if stream == &current_stream {
        let meta = crate::commands::stream::get_or_create_meta(stream);
        if let Some(ref latest) = meta.latest_seal {
            println!("📂 Pulled seal '{}' is available.", latest);
            if force || crate::prompts::confirm("Apply pulled seal to workspace files now? (y/N): ", false, false) {
                println!(
                    "📂 Applying pulled seal '{}' to active workspace files...",
                    latest
                );
                crate::commands::apply::run_with_result_force(latest.clone(), false, force);
            } else {
                println!("Skipped applying pulled seal '{}'.", latest);
            }
            // After attempting to pull & optionally apply, re-check remote diff to detect divergence
            let provider = crate::platforms::get_provider(&std::env::var("DAM_SYNC_PROVIDER").unwrap_or_else(|_| "github".to_string()));
            let check_result = with_spinner(verbose, &format!("Re-checking remote diff for '{}'...", stream), || provider.check_diff(stream));
            if let Ok((_ahead, behind)) = check_result {
                if behind > 0 {
                    println!("\n⚠️  Detected that remote still has changes ({} commits behind).", behind);
                    println!("The local latest seal was preserved. Review with 'dam sync --diff'; only use --force if replacing one history with the other is intended.");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{count_local_seal_chain, push_requires_force};
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

    fn temp_seals_dir() -> PathBuf {
        let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("dam-sync-seals-{}-{id}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn divergent_push_requires_explicit_force() {
        assert!(push_requires_force(1, false));
        assert!(!push_requires_force(0, false));
        assert!(!push_requires_force(5, true));
    }

    #[test]
    fn empty_or_missing_local_seal_chain_counts_as_zero() {
        let seals_dir = temp_seals_dir();
        assert_eq!(count_local_seal_chain(None, &seals_dir), 0);
        assert_eq!(count_local_seal_chain(Some("missing".to_string()), &seals_dir), 0);
        fs::remove_dir_all(seals_dir).unwrap();
    }

    #[test]
    fn local_seal_chain_counts_valid_seals_and_stops_at_invalid_parent() {
        let seals_dir = temp_seals_dir();
        fs::write(
            seals_dir.join("latest.json"),
            r#"{"id":"latest","message":"m","timestamp":"t","files":[],"stream":"main","parents":["older"]}"#,
        )
        .unwrap();
        fs::write(
            seals_dir.join("older.json"),
            r#"{"id":"older","message":"m","timestamp":"t","files":[],"stream":"main","parents":[]}"#,
        )
        .unwrap();

        assert_eq!(count_local_seal_chain(Some("latest".to_string()), &seals_dir), 2);
        assert_eq!(count_local_seal_chain(Some("unknown".to_string()), &seals_dir), 0);
        fs::remove_dir_all(seals_dir).unwrap();
    }
}