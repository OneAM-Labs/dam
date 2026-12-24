use ignore::gitignore::{GitignoreBuilder, Gitignore};
use ignore::Match;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

pub fn run(
    mut show_rules: bool,
    mut show_tracked: bool,
    mut show_ignored: bool,
    mut show_files: bool,
    show_full: bool,
    limit: usize,
    target: Option<String>,
    archive: Option<String>,
) {
    if let Some(ref archive_path) = archive {
        crate::core::project::inspect_project(archive_path, limit);
        return;
    }
    if let Some(ref t) = target {
        if t.ends_with(".dam") {
            crate::core::project::inspect_project(t, limit);
            return;
        }
    }

    if !Path::new(".dam").exists() {
        println!("No reservoir found. Run 'dam source' to begin.");
        return;
    }

    show_rules = show_rules || show_full;
    show_tracked = show_tracked || show_full;
    show_ignored = show_ignored || show_full;
    show_files = show_files || show_full;

    let current_stream = fs::read_to_string(".dam/CURRENT")
        .unwrap_or_else(|_| "unknown".to_string())
        .trim()
        .to_string();
    println!("Current Flowing Stream: {}", current_stream);

    let staging: Vec<String> = fs::read_to_string(".dam/staging.json")
        .ok()
        .and_then(|content| serde_json::from_str(&content).ok())
        .unwrap_or_default();

    println!("\nCollected items inside staging area:");
    if staging.is_empty() {
        println!("  (Staging pool is dry. No files collected)");
    } else {
        print_grouped_paths("  [Staged]", &staging, limit);
    }

    let counts = reservoir_counts();
    println!("\nReservoir Summary:");
    println!("  Seals:           {}", counts.seals);
    println!("  Streams:         {}", counts.streams);
    println!("  Releases:        {}", counts.releases);
    println!("  Stable versions: {}", counts.stable);

    let workspace = workspace_inventory();
    println!("\nWorkspace Inventory:");
    println!("  Regular files:   {}", workspace.files);
    println!("  Directories:     {}", workspace.directories);
    println!("  .purities files: {}", workspace.purities);
    println!("  .impurities:     {}", workspace.impurities);

    let latest = current_stream_latest_seal(&current_stream);
    println!("\nLatest Seal for '{}':", current_stream);
    match &latest {
        None => println!("  (none)"),
        Some((id, seal)) => {
            println!("  {} | {} files", id, seal.files.len());
            if show_tracked {
                let paths: Vec<String> = seal.files.iter().map(|file| file.path.replace('\\', "/")).collect();
                println!("Tracked files from latest seal:");
                if paths.is_empty() {
                    println!("  (none)");
                } else {
                    print_grouped_paths("  [Tracked]", &paths, limit);
                }
            }
        }
    }

    if show_tracked && latest.is_none() {
        println!("Tracked files from latest seal:");
        println!("  (none)");
    }

    if show_ignored {
        let ignored = find_ignored_files();
        println!("\nIgnored Workspace Files:");
        if ignored.is_empty() {
            println!("  (none)");
        } else {
            print_simple_limited("  [Ignored]", &ignored, limit);
        }
    }

    if show_files {
        println!("\nWorkspace Files:");
        print_simple_limited("  [File]", &workspace.file_paths, limit);
    }

    if show_rules {
        println!("\n--- [RULE STRUCTURE: PURITIES & IMPURITIES] ---");
        let mut purities_count = 0;
        let mut impurities_count = 0;
        let mut purity_patterns = 0;
        let mut impurity_patterns = 0;

        println!("Active Rule Files in Reservoir:");
        scan_rules(
            Path::new("."),
            &mut purities_count,
            &mut impurities_count,
            &mut purity_patterns,
            &mut impurity_patterns,
        );

        if purities_count == 0 && impurities_count == 0 {
            println!("  (No .purities or .impurities files found in this workspace)");
        }

        println!("\nSummary:");
        println!("  Total .purities files found:  {} ({} patterns)", purities_count, purity_patterns);
        println!("  Total .impurities files found: {} ({} patterns)", impurities_count, impurity_patterns);
    }
}

#[derive(Default)]
struct ReservoirCounts {
    seals: usize,
    streams: usize,
    releases: usize,
    stable: usize,
}

fn count_json_files(path: &str) -> usize {
    fs::read_dir(path)
        .ok()
        .map(|entries| entries.flatten().filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json")).count())
        .unwrap_or(0)
}

fn reservoir_counts() -> ReservoirCounts {
    ReservoirCounts {
        seals: count_json_files(".dam/seals"),
        streams: fs::read_dir(".dam/streams").ok().map(|entries| entries.flatten().count()).unwrap_or(0),
        releases: count_json_files(".dam/releases"),
        stable: count_json_files(".dam/stable_versions"),
    }
}

struct WorkspaceInventory {
    files: usize,
    directories: usize,
    purities: usize,
    impurities: usize,
    file_paths: Vec<String>,
}

fn workspace_inventory() -> WorkspaceInventory {
    let mut result = WorkspaceInventory { files: 0, directories: 0, purities: 0, impurities: 0, file_paths: Vec::new() };
    scan_workspace(Path::new("."), &mut result);
    result.file_paths.sort();
    result
}

fn scan_workspace(dir: &Path, result: &mut WorkspaceInventory) {
    if dir.components().any(|component| {
        matches!(component.as_os_str().to_string_lossy().as_ref(), ".dam" | ".git")
    }) {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(metadata) = fs::symlink_metadata(&path) else { continue };
        if metadata.file_type().is_symlink() {
            continue;
        }
        if metadata.is_dir() {
            result.directories += 1;
            scan_workspace(&path, result);
        } else if metadata.is_file() {
            result.files += 1;
            let relative = path.to_string_lossy().replace('\\', "/");
            let relative = relative.strip_prefix("./").unwrap_or(&relative).to_string();
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            if name == ".purities" { result.purities += 1; }
            if name == ".impurities" { result.impurities += 1; }
            result.file_paths.push(relative);
        }
    }
}

fn current_stream_latest_seal(stream: &str) -> Option<(String, crate::commands::seal::Seal)> {
    let meta_path = format!(".dam/streams/{stream}");
    let meta: crate::commands::stream::StreamMeta = fs::read_to_string(meta_path)
        .ok()
        .and_then(|content| serde_json::from_str(&content).ok())?;
    let id = meta.latest_seal?;
    let seal = fs::read_to_string(format!(".dam/seals/{id}.json"))
        .ok()
        .and_then(|content| serde_json::from_str(&content).ok())?;
    Some((id, seal))
}

fn print_grouped_paths(prefix: &str, paths: &[String], limit: usize) {
    let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for path in paths {
        let clean = path.trim_start_matches("./").replace('\\', "/");
        if let Some((folder, name)) = clean.rsplit_once('/') {
            groups.entry(folder.to_string()).or_default().push(name.to_string());
        } else {
            groups.entry("(root)".to_string()).or_default().push(clean);
        }
    }
    let mut shown = 0;
    for (folder, mut names) in groups {
        names.sort();
        names.dedup();
        println!("  {}/", folder);
        for name in names {
            if shown >= limit {
                println!("  ... more files omitted (use --limit to change)");
                return;
            }
            println!("{} {}", prefix, if folder == "(root)" { name } else { format!("{folder}/{name}") });
            shown += 1;
        }
    }
}

fn print_simple_limited(prefix: &str, paths: &[String], limit: usize) {
    let mut sorted = paths.to_vec();
    sorted.sort();
    sorted.dedup();
    let total = sorted.len();
    for path in sorted.iter().take(limit) {
        println!("{} {}", prefix, path);
    }
    if total > limit {
        println!("  ... {} more omitted (use --limit to change)", total - limit);
    }
}

fn find_ignored_files() -> Vec<String> {
    let mut matchers: Vec<(Gitignore, PathBuf)> = Vec::new();
    scan_impurity_matchers(Path::new("."), &mut matchers);
    if matchers.is_empty() {
        return Vec::new();
    }
    let mut ignored = Vec::new();
    scan_ignored_files(Path::new("."), &matchers, &mut ignored);
    ignored.sort();
    ignored.dedup();
    ignored
}

fn scan_impurity_matchers(dir: &Path, matchers: &mut Vec<(Gitignore, PathBuf)>) {
    if dir.components().any(|component| matches!(component.as_os_str().to_string_lossy().as_ref(), ".dam" | ".git")) {
        return;
    }
    let rule_path = dir.join(".impurities");
    if let Ok(content) = fs::read_to_string(&rule_path) {
        let mut builder = GitignoreBuilder::new(dir);
        let mut found = false;
        for line in content.lines() {
            if builder.add_line(None, line).is_ok() { found = true; }
        }
        if found {
            if let Ok(matcher) = builder.build() { matchers.push((matcher, dir.to_path_buf())); }
        }
    }
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() { scan_impurity_matchers(&path, matchers); }
        }
    }
}

fn scan_ignored_files(dir: &Path, matchers: &[(Gitignore, PathBuf)], ignored: &mut Vec<String>) {
    if dir.components().any(|component| matches!(component.as_os_str().to_string_lossy().as_ref(), ".dam" | ".git")) {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(metadata) = fs::symlink_metadata(&path) else { continue };
        if metadata.file_type().is_symlink() { continue; }
        if metadata.is_dir() { scan_ignored_files(&path, matchers, ignored); continue; }
        if !metadata.is_file() { continue; }
        let relative = path.to_string_lossy().replace('\\', "/");
        let relative = relative.strip_prefix("./").unwrap_or(&relative);
        let mut is_ignored = false;
        for (matcher, base) in matchers {
            if let Ok(relative_to_rule) = Path::new(relative).strip_prefix(base) {
                if matches!(matcher.matched_path_or_any_parents(relative_to_rule, false), Match::Ignore(_)) {
                    is_ignored = true;
                }
            }
        }
        if is_ignored { ignored.push(relative.to_string()); }
    }
}

fn scan_rules(
    dir: &Path,
    p_count: &mut usize,
    i_count: &mut usize,
    purity_patterns: &mut usize,
    impurity_patterns: &mut usize,
) {
    if dir.components().any(|component| matches!(component.as_os_str().to_string_lossy().as_ref(), ".dam" | ".git")) {
        return;
    }
    let mut subdirs = Vec::new();
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                if name == ".purities" {
                    *p_count += 1;
                    if let Ok(content) = fs::read_to_string(&path) {
                        *purity_patterns += content.lines().filter(|line| {
                            let line = line.trim();
                            !line.is_empty() && !line.starts_with('#')
                        }).count();
                    }
                    println!("  [Purity]   {}", display_rule_path(&path));
                } else if name == ".impurities" {
                    *i_count += 1;
                    if let Ok(content) = fs::read_to_string(&path) {
                        *impurity_patterns += content.lines().filter(|line| {
                            let line = line.trim();
                            !line.is_empty() && !line.starts_with('#')
                        }).count();
                    }
                    println!("  [Impurity] {}", display_rule_path(&path));
                }
            } else if path.is_dir() {
                subdirs.push(path);
            }
        }
    }
    subdirs.sort();
    for subdir in subdirs {
        scan_rules(&subdir, p_count, i_count, purity_patterns, impurity_patterns);
    }
}

fn display_rule_path(path: &Path) -> String {
    let display = path.to_string_lossy().replace('\\', "/");
    display.strip_prefix("./").unwrap_or(&display).to_string()
}