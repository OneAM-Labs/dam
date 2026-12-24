use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::Path;
use chrono::DateTime;
use crate::commands::seal::Seal;
use crate::commands::stream::{get_or_create_meta, StreamMeta};

pub fn run(
    graph_flag: bool,
    mode: Option<String>,
    limit: Option<usize>,
    since: Option<String>,
    streams: Vec<String>,
    all_streams: bool,
) {
    if !Path::new(".dam").exists() {
        println!("No reservoir found.");
        return;
    }

    if graph_flag {
        render_ascii_dag(mode, limit, since, streams, all_streams);
        return;
    }

    let current_stream = fs::read_to_string(".dam/CURRENT").unwrap_or_else(|_| "main".to_string()).trim().to_string();
    let stream_meta = get_or_create_meta(&current_stream);

    println!(" Reservoir Timeline History ({})", current_stream);
    println!("============================================");

    if stream_meta.latest_seal.is_none() {
        println!("(No history recorded in this stream yet)");
        return;
    }

    let mut queue = VecDeque::new();
    if let Some(ref head) = stream_meta.latest_seal {
        queue.push_back(head.clone());
    }
    let mut visited = HashSet::new();
    let mut shown = 0;
    let max_normal = limit.unwrap_or(20);

    while let Some(seal_id) = queue.pop_front() {
        if shown >= max_normal { break; }
        if !visited.insert(seal_id.clone()) { continue; }
        let path = format!(".dam/seals/{seal_id}.json");
        match fs::read_to_string(&path) {
            Ok(content) => match serde_json::from_str::<Seal>(&content) {
                Ok(seal) => {
                    if !streams.is_empty() && !streams.iter().any(|name| name == &seal.stream) {
                        continue;
                    }
                    println!("{}  {}  {}  {}", seal.id, crate::commands::base_commands::settings::format_timestamp(&seal.timestamp), seal.stream, seal.message);
                    println!("  {} file(s)", seal.files.len());
                    if seal.parents.len() > 1 {
                        println!("  merge: {}", seal.parents.join(", "));
                    }
                    for parent in &seal.parents {
                        if !Path::new(&format!(".dam/seals/{parent}.json")).exists() {
                            println!("  broken parent: {}", parent);
                        }
                    }
                    shown += 1;
                    for parent in &seal.parents {
                        if Path::new(&format!(".dam/seals/{parent}.json")).exists() {
                            queue.push_back(parent.clone());
                        }
                    }
                }
                Err(error) => println!("Error parsing seal {}: {}", seal_id, error),
            },
            Err(error) => println!("Warning: broken continuity chain: {} ({})", path, error),
        }
    }

    print_sync_status(&stream_meta);
    println!("  {} seal(s) shown", shown);
}

// Dynamic ASCII DAG visualizer with stream lanes and merge/divergence context
fn render_ascii_dag(
    mode: Option<String>,
    limit: Option<usize>,
    since: Option<String>,
    stream_filters: Vec<String>,
    all_streams: bool,
) {
    let seals_dir = Path::new(".dam/seals");
    if !seals_dir.is_dir() {
        println!("No seals exist yet.");
        return;
    }

    let mut seals: HashMap<String, Seal> = HashMap::new();
    if let Ok(entries) = fs::read_dir(seals_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|extension| extension == "json") {
                if let Ok(content) = fs::read_to_string(&path) {
                    if let Ok(seal) = serde_json::from_str::<Seal>(&content) {
                        seals.insert(seal.id.clone(), seal);
                    }
                }
            }
        }
    }

    if seals.is_empty() {
        println!("No timeline records to display.");
        return;
    }

    if let Some(ref threshold) = since {
        seals.retain(|_, seal| seal_is_at_or_after(&seal.timestamp, threshold));
    }
    if !all_streams && !stream_filters.is_empty() {
        seals.retain(|_, seal| stream_filters.iter().any(|name| name == &seal.stream));
    }

    if seals.is_empty() {
        println!("No timeline records match the requested filters.");
        return;
    }

    let active_stream = fs::read_to_string(".dam/CURRENT")
        .unwrap_or_else(|_| "main".to_string())
        .trim()
        .to_string();

    let mut lanes = vec![active_stream.clone()];
    if all_streams {
        lanes.clear();
        if let Ok(entries) = fs::read_dir(".dam/streams") {
            let mut names = Vec::new();
            for entry in entries.flatten() {
                if let Ok(content) = fs::read_to_string(entry.path()) {
                    if let Ok(meta) = serde_json::from_str::<StreamMeta>(&content) {
                        names.push(meta.name);
                    }
                }
            }
            names.sort();
            lanes.extend(names);
        }
        let mut seal_names: Vec<String> = seals.values().map(|seal| seal.stream.clone()).collect();
        seal_names.sort();
        seal_names.dedup();
        lanes.extend(seal_names);
    } else if !stream_filters.is_empty() {
        lanes = stream_filters.clone();
    } else {
        if !lanes.contains(&"main".to_string()) {
            lanes.insert(0, "main".to_string());
        }
        lanes.sort_by(|left, right| {
            if left == &active_stream { std::cmp::Ordering::Less }
            else if right == &active_stream { std::cmp::Ordering::Greater }
            else { left.cmp(right) }
        });
        lanes.dedup();
    }

    // Below: discovered stream metadata and seal streams are appended only for --all or explicit filters.
    let mut heads: HashMap<String, Vec<String>> = HashMap::new();
    if let Ok(entries) = fs::read_dir(".dam/streams") {
        for entry in entries.flatten() {
            if let Ok(content) = fs::read_to_string(entry.path()) {
                if let Ok(meta) = serde_json::from_str::<StreamMeta>(&content) {
                    if let Some(head) = meta.latest_seal {
                        heads.entry(head).or_default().push(meta.name);
                    }
                }
            }
        }
    }

    let mut children: HashMap<String, Vec<String>> = HashMap::new();
    let mut indegree: HashMap<String, usize> = HashMap::new();
    for (id, seal) in &seals {
        let mut unique_parents = HashSet::new();
        for parent in &seal.parents {
            if seals.contains_key(parent) {
                unique_parents.insert(parent.clone());
                children.entry(parent.clone()).or_default().push(id.clone());
            }
        }
        indegree.insert(id.clone(), unique_parents.len());
    }

    let timestamp_then_id = |left: &String, right: &String| {
        let left_seal = &seals[left];
        let right_seal = &seals[right];
        DateTime::parse_from_rfc3339(&left_seal.timestamp)
            .ok()
            .cmp(&DateTime::parse_from_rfc3339(&right_seal.timestamp).ok())
            .then_with(|| left.cmp(right))
    };

    let mut ready: Vec<String> = indegree
        .iter()
        .filter(|(_, degree)| **degree == 0)
        .map(|(id, _)| id.clone())
        .collect();
    ready.sort_by(timestamp_then_id);
    let mut oldest_first = Vec::new();
    let mut processed = HashSet::new();

    while let Some(id) = ready.pop() {
        if !processed.insert(id.clone()) {
            continue;
        }
        oldest_first.push(id.clone());
        let mut released: Vec<String> = Vec::new();
        if let Some(child_ids) = children.get(&id) {
            for child_id in child_ids {
                if let Some(degree) = indegree.get_mut(child_id) {
                    *degree = degree.saturating_sub(1);
                    if *degree == 0 {
                        released.push(child_id.clone());
                    }
                }
            }
        }
        released.sort_by(timestamp_then_id);
        for child_id in released {
            ready.push(child_id);
        }
    }

    let mut cycles = Vec::new();
    let cycle_detected = processed.len() != seals.len();
    if cycle_detected {
        for id in seals.keys() {
            if !processed.contains(id) {
                cycles.push(id.clone());
            }
        }
        cycles.sort_by(timestamp_then_id);
        oldest_first.extend(cycles);
    }

    let selected_mode = mode.as_deref().unwrap_or("lanes");
    let max_seals = limit.unwrap_or(30);
    let mut newest_ids: Vec<String> = oldest_first.iter().rev().take(max_seals).cloned().collect();
    newest_ids.retain(|id| seals.contains_key(id));

    if selected_mode == "compact" {
        println!("\n📊 Reservoir Timeline (Compact, newest first)");
        println!("================================================");
        for id in &newest_ids {
            let seal = &seals[id];
            let tag = if seal.parents.len() > 1 { " MERGE" } else { "" };
            println!("{}  {}  {}{}  {}", seal.id, crate::commands::base_commands::settings::format_timestamp(&seal.timestamp), seal.stream, tag, seal.message);
        }
        println!("\nShowing {} of {} matching seals.", newest_ids.len(), seals.len());
        return;
    }

    if selected_mode == "lanes" {
        println!("\n📊 Reservoir Stream Lanes (Newest First)");
        println!("================================================");
        for lane in &lanes {
            let mut lane_seals: Vec<&Seal> = newest_ids.iter()
                .filter_map(|id| seals.get(id))
                .filter(|seal| &seal.stream == lane)
                .collect();
            lane_seals.sort_by(|left, right| right.timestamp.cmp(&left.timestamp).then_with(|| left.id.cmp(&right.id)));
            let lane_name = lane_label(lane, &active_stream);
            if lane_seals.is_empty() {
                println!("{lane_name:<16} (no matching seals)");
                continue;
            }
            let nodes = lane_seals.iter().map(|seal| {
                let symbol = if seal.parents.len() > 1 { "◆" } else { "●" };
                format!("{}{}", symbol, seal.id)
            }).collect::<Vec<_>>().join(" ── ");
            println!("{lane_name:<16} {}", nodes);
            for seal in lane_seals {
                if seal.parents.len() > 1 {
                    println!("{:>16}  merge {} <- {}", "", seal.id, seal.parents.join(" + "));
                }
            }
        }
        println!("\nShowing {} newest matching seals. Use --mode full for parent details.", newest_ids.len());
        if cycle_detected { println!("⚠️  CYCLE detected in stored history."); }
        return;
    }

    println!("\n📊 Reservoir Continuity Graph (Newest First)");
    println!("================================================");
    println!("Lanes: {}", lanes.iter().map(|lane| {
        if lane == &active_stream { format!("{lane}*") } else { lane.clone() }
    }).collect::<Vec<_>>().join("  |  "));

    let mut divergence_count = 0;
    let mut merge_count = 0;
    for id in &newest_ids {
        let seal = &seals[id];

        let lane = lanes.iter().position(|lane| lane == &seal.stream).unwrap_or(lanes.len().saturating_sub(1));
        let lane_marker = if lane < lanes.len() {
            format!("{:<14}", lane_label(&lanes[lane], &active_stream))
        } else {
            format!("{:<14}", "unassigned")
        };

        let symbol = if seal.parents.len() > 1 {
            "◆"
        } else if heads.contains_key(&seal.id) {
            if heads[&seal.id].iter().any(|stream| stream == &active_stream) { "●" } else { "◉" }
        } else {
            "○"
        };
        if seal.parents.len() > 1 {
            merge_count += 1;
        }

        let tags = if seal.parents.len() > 1 {
            format!(" [MERGE {} parents]", seal.parents.len())
        } else if children.get(&seal.id).is_some_and(|child_ids| child_ids.len() > 1) {
            let child_count = children[&seal.id].len();
            divergence_count += 1;
            format!(" [DIVERGED: {} direct children]", child_count)
        } else if heads.contains_key(&seal.id) {
            " [STREAM HEAD]".to_string()
        } else {
            String::new()
        };

        let time = crate::commands::base_commands::settings::format_timestamp(&seal.timestamp);
        println!("{} {} {} {}{} \"{}\"", lane_marker, symbol, seal.id, time, tags, seal.message);

        if seal.parents.is_empty() {
            println!("{:<15}└─ root", "");
        } else {
            for (index, parent) in seal.parents.iter().enumerate() {
                let connector = if index + 1 == seal.parents.len() { "└─" } else { "├─" };
                if seals.contains_key(parent) {
                    println!("{:<15}{} parent {}", "", connector, parent);
                } else {
                    println!("{:<15}{} BROKEN parent {}", "", connector, parent);
                }
            }
        }
    }

    if cycle_detected {
        println!("\n⚠️  CYCLE detected; remaining nodes were displayed safely.");
    }

    println!("\nSummary: {} seals | {} merge nodes | {} divergence points", seals.len(), merge_count, divergence_count);
    println!("Legend:  ● active stream HEAD  ◉ other stream HEAD  ◆ merge  ○ seal");
    println!("         * active stream lane  [DIVERGED] shared parent with 2+ direct children\n");
}

fn lane_label(lane: &str, active_stream: &str) -> String {
    if lane == active_stream { format!("{lane}*") } else { lane.to_string() }
}

fn seal_is_at_or_after(timestamp: &str, threshold: &str) -> bool {
    let threshold = threshold.trim();
    let parsed_threshold = if let Ok(value) = DateTime::parse_from_rfc3339(threshold) {
        Some(value.timestamp())
    } else if threshold.len() == 10 {
        chrono::NaiveDate::parse_from_str(threshold, "%Y-%m-%d")
            .ok()
            .and_then(|date| date.and_hms_opt(0, 0, 0))
            .map(|datetime| datetime.and_utc().timestamp())
    } else {
        None
    };
    let Some(parsed_threshold) = parsed_threshold else { return true };
    DateTime::parse_from_rfc3339(timestamp)
        .ok()
        .is_some_and(|value| value.timestamp() >= parsed_threshold)
}

fn print_sync_status(meta: &StreamMeta) {
    println!("  Sync: {}", match &meta.last_synced_at {
        Some(timestamp) => {
            let action = meta.last_sync_action.as_deref().unwrap_or("sync");
            let remote = meta.last_sync_remote.as_deref().map(|value| format!(" @ {value}")).unwrap_or_default();
            format!("{}{} ({})", crate::commands::base_commands::settings::format_timestamp(timestamp), remote, action)
        }
        None => "never synced".to_string(),
    });
}