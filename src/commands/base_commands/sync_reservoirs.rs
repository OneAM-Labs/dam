use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub fn run(
    root: &Path,
    select_all: bool,
    stream: String,
    action: Option<String>,
    platform: Option<String>,
    force: bool,
    diff: bool,
    verbose: bool,
    stop_on_error: bool,
    no_input: bool,
    assume_yes: bool,
    base_server_mode: bool,
) -> bool {
    let reservoirs = match crate::commands::reservoirs::refresh(root) {
        Ok(reservoirs) => reservoirs,
        Err(error) => {
            eprintln!("Unable to refresh reservoir list: {error}");
            return false;
        }
    };

    println!("Found {} known reservoir(s).", reservoirs.len());
    if reservoirs.is_empty() {
        println!("Nothing to sync.");
        return true;
    }

    let selected = if select_all {
        reservoirs.clone()
    } else {
        match prompt_selection(&reservoirs) {
            Some(indices) => indices
                .into_iter()
                .map(|index| reservoirs[index].clone())
                .collect(),
            None => {
                println!("No reservoirs selected; nothing was synced.");
                return false;
            }
        }
    };

    let original_dir = match std::env::current_dir() {
        Ok(path) => path,
        Err(error) => {
            eprintln!("Unable to read current directory: {error}");
            return false;
        }
    };
    let mut results = Vec::new();

    for reservoir in &selected {
        println!("\n=== Syncing reservoir: {} ===", reservoir.display());
        let server_mode = crate::prompts::env_enabled("DAM_SERVER_MODE")
            || fs::read_to_string(reservoir.join(".dam/config.toml"))
                .ok()
                .and_then(|content| {
                    crate::commands::settings::get_toml_val(&content, "server_mode")
                })
                .is_some_and(|value| value.eq_ignore_ascii_case("true"));
        crate::prompts::configure(no_input || server_mode, assume_yes);

        let result = match std::env::set_current_dir(reservoir) {
            Ok(()) => crate::commands::sync::run(
                Some(stream.clone()),
                action.clone(),
                platform.clone(),
                force,
                diff,
                verbose,
                None,
            ),
            Err(error) => {
                println!("❌ Could not enter reservoir: {error}");
                false
            }
        };
        if let Err(error) = std::env::set_current_dir(&original_dir) {
            eprintln!("Unable to return to the starting directory: {error}");
            return false;
        }

        println!(
            "{} {}",
            if result { "✅" } else { "❌" },
            reservoir.display()
        );
        results.push((reservoir.clone(), result));
        if !result && stop_on_error {
            println!("Stopping after the first failed reservoir as requested.");
            break;
        }
    }

    crate::prompts::configure(no_input || base_server_mode, assume_yes);

    let succeeded = results.iter().filter(|(_, ok)| *ok).count();
    let failed = results.len() - succeeded;
    let skipped = selected.len().saturating_sub(results.len());
    println!("\n--- Global sync report ({stream}) ---");
    println!(
        "Selected: {}; attempted: {}; succeeded: {succeeded}; failed: {failed}; not attempted: {skipped}.",
        selected.len(),
        results.len()
    );
    if failed > 0 {
        println!("Failed reservoirs:");
        for (path, ok) in &results {
            if !ok {
                println!("  - {}", path.display());
            }
        }
    }
    failed == 0
}

fn prompt_selection(reservoirs: &[PathBuf]) -> Option<Vec<usize>> {
    println!("Select reservoirs to sync by number (comma-separated), or enter 'all':");
    for (index, reservoir) in reservoirs.iter().enumerate() {
        println!("  {}. {}", index + 1, reservoir.display());
    }

    if !crate::prompts::can_prompt() {
        println!("No input is available. Re-run with --all to sync every known reservoir.");
        return None;
    }
    print!("Selection (empty to cancel): ");
    let _ = io::stdout().flush();
    let mut input = String::new();
    if crate::prompts::read_line(&mut input).is_err() {
        return None;
    }
    parse_selection(&input, reservoirs.len())
}

fn parse_selection(input: &str, count: usize) -> Option<Vec<usize>> {
    let input = input.trim();
    if input.eq_ignore_ascii_case("all") {
        return Some((0..count).collect());
    }
    if input.is_empty() {
        return None;
    }

    let mut indices = Vec::new();
    for item in input.split(',') {
        let number = item.trim().parse::<usize>().ok()?;
        if number == 0 || number > count {
            return None;
        }
        let index = number - 1;
        if !indices.contains(&index) {
            indices.push(index);
        }
    }
    Some(indices)
}

#[cfg(test)]
mod tests {
    use super::parse_selection;

    #[test]
    fn parses_selection_indices_and_all() {
        assert_eq!(parse_selection("1, 3,1", 3), Some(vec![0, 2]));
        assert_eq!(parse_selection("ALL", 2), Some(vec![0, 1]));
        assert_eq!(parse_selection("", 2), None);
        assert_eq!(parse_selection("0", 2), None);
        assert_eq!(parse_selection("3", 2), None);
        assert_eq!(parse_selection("one", 2), None);
    }
}
