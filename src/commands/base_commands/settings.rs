use std::fs;
use std::io::{self, Write};
use std::path::Path;
use chrono::{DateTime, Local, Utc};

const CONFIG_PATH: &str = ".dam/config.toml";

pub fn run(key: Option<String>, value: Option<String>, interactive: bool) {
    if !Path::new(CONFIG_PATH).exists() {
        println!("Error: No reservoir found. Run 'dam source' to initialize one first.");
        return;
    }

    let config_content = fs::read_to_string(CONFIG_PATH).unwrap_or_default();

    if interactive || (key.is_none() && value.is_none()) {
        if interactive {
            interactive_menu(config_content);
        } else {
            display_all_settings(&config_content);
        }
    } else if let Some(k) = key {
        if let Some(v) = value {
            update_single_setting(&config_content, &k, &v);
        } else {
            read_single_setting(&config_content, &k);
        }
    }
}

fn display_all_settings(content: &str) {
    println!("\n--- [DAM RESERVOIR ACTIVE SETTINGS] ---");
    println!("reservoir.name                     = \"{}\"", get_toml_val(content, "name").unwrap_or_default());
    println!("purities_overrides_impurities      = {}", get_toml_val(content, "purities_overrides_impurities").unwrap_or_else(|| "false".to_string()));
    println!("impurities_overrides_purities      = {}", get_toml_val(content, "impurities_overrides_purities").unwrap_or_else(|| "false".to_string()));
    println!("suppress_nested_warning            = {}", get_toml_val(content, "suppress_nested_warning").unwrap_or_else(|| "false".to_string()));
    println!("enforce_password_on_project_import = {}", get_toml_val(content, "enforce_password_on_project_import").unwrap_or_else(|| "false".to_string()));
    println!("github_repo                        = \"{}\"", get_toml_val(content, "github_repo").unwrap_or_default());
    println!("github_cred_alias                  = \"{}\"", get_toml_val(content, "github_cred_alias").unwrap_or_default());
    println!("disable_overwrite_check            = {}", get_toml_val(content, "disable_overwrite_check").unwrap_or_else(|| "false".to_string()));
    println!("overwrite_check_exclude            = {}", get_toml_val(content, "overwrite_check_exclude").unwrap_or_default());
    println!("emergency_backup_limit             = {}", get_toml_val(content, "emergency_backup_limit").unwrap_or_else(|| "10".to_string()));
    println!("server_mode                        = {}", get_toml_val(content, "server_mode").unwrap_or_else(|| "false".to_string()));
    println!("time_display                       = {}", get_toml_val(content, "time_display").unwrap_or_else(|| "local".to_string()));
    println!("\n* Tip: To edit a setting, run: ");
    println!("  dam settings <key> <value>  OR  dam settings --interactive\n");
}

pub fn get_toml_val(content: &str, key: &str) -> Option<String> {
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with(key) {
            if let Some(eq_idx) = trimmed.find('=') {
                let value_part = trimmed[eq_idx + 1..].trim();
                // String value
                if value_part.starts_with('"') && value_part.ends_with('"') {
                    return Some(value_part[1..value_part.len() - 1].to_string());
                }
                // TOML array value -> normalize to comma-separated list without quotes
                if value_part.starts_with('[') && value_part.ends_with(']') {
                    let inner = &value_part[1..value_part.len() - 1];
                    let parts: Vec<String> = inner
                        .split(',')
                        .map(|s| s.trim().trim_matches('"').to_string())
                        .filter(|s| !s.is_empty())
                        .collect();
                    return Some(parts.join(","));
                }
                return Some(value_part.to_string());
            }
        }
    }
    None
}

pub fn set_toml_val(content: &str, key: &str, new_value: &str, is_string: bool) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut found = false;
    // Special-case: store overwrite_check_exclude as a TOML array for safety and editability
    let formatted = if is_string && key == "overwrite_check_exclude" {
        let trimmed = new_value.trim();
        if trimmed.is_empty() {
            "[]".to_string()
        } else {
            let items: Vec<String> = trimmed.split(',').map(|s| format!("\"{}\"", s.trim())).collect();
            format!("[{}]", items.join(", "))
        }
    } else if is_string {
        format!("\"{}\"", new_value)
    } else {
        new_value.to_string()
    };

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with(key) {
            if trimmed.contains('=') {
                let indent_len = line.len() - line.trim_start().len();
                let indentation = &line[0..indent_len];
                lines.push(format!("{}{} = {}", indentation, key, formatted));
                found = true;
                continue;
            }
        }
        lines.push(line.to_string());
    }

    if !found {
        lines.push(format!("{} = {}", key, formatted));
    }

    lines.join("\n") + "\n"
}

/// Format stored RFC3339 timestamps for display using this reservoir's preference.
/// Timestamps remain UTC in metadata; only their presentation is converted.
pub fn format_timestamp(timestamp: &str) -> String {
    let mode = fs::read_to_string(CONFIG_PATH)
        .ok()
        .and_then(|content| get_toml_val(&content, "time_display"))
        .unwrap_or_else(|| "local".to_string());
    format_timestamp_in_mode(timestamp, &mode)
}

fn format_timestamp_in_mode(timestamp: &str, mode: &str) -> String {
    let Ok(parsed) = DateTime::parse_from_rfc3339(timestamp) else {
        return timestamp.to_string();
    };
    if mode.eq_ignore_ascii_case("utc") {
        parsed
            .with_timezone(&Utc)
            .format("%Y-%m-%d %H:%M:%S UTC")
            .to_string()
    } else {
        parsed
            .with_timezone(&Local)
            .format("%Y-%m-%d %H:%M:%S %:z (%Z)")
            .to_string()
    }
}

fn update_single_setting(content: &str, key: &str, value: &str) {
    let normalized_key = key.trim().to_lowercase().replace("reservoir.", "");
    
    let (clean_key, is_string) = match normalized_key.as_str() {
        "name" => ("name", true),
        "purities_overrides_impurities" => ("purities_overrides_impurities", false),
        "impurities_overrides_purities" => ("impurities_overrides_purities", false),
        "suppress_nested_warning" | "suppress" => ("suppress_nested_warning", false),
        "enforce_password_on_project_import" | "enforce_password" => ("enforce_password_on_project_import", false),
        "github_repo" | "repo" => ("github_repo", true),
        "github_cred_alias" | "cred_alias" => ("github_cred_alias", true),
        "disable_overwrite_check" => ("disable_overwrite_check", false),
        "overwrite_check_exclude" => ("overwrite_check_exclude", true),
        "server_mode" | "server" => ("server_mode", false),
        "time_display" | "timezone" | "time_zone" => ("time_display", true),
        "emergency_backup_limit" | "backup_limit" => ("emergency_backup_limit", false),
        _ => {
            println!("Error: Unsupported setting key '{}'.", key);
            return;
        }
    };

    if !is_string && value != "true" && value != "false" {
        if clean_key == "emergency_backup_limit" {
            let Ok(limit) = value.parse::<usize>() else {
                println!("Error: emergency_backup_limit must be a non-negative integer.");
                return;
            };
            let updated_config = set_toml_val(content, clean_key, &limit.to_string(), false);
            fs::write(CONFIG_PATH, updated_config).unwrap();
            println!("Updated setting: {} = {}", clean_key, limit);
            return;
        }
         println!("Error: Value must be 'true' or 'false'. Received '{}'.", value);
        return;
    }

    if clean_key == "time_display" && !matches!(value.to_ascii_lowercase().as_str(), "local" | "utc") {
        println!("Error: time_display must be 'local' or 'utc'.");
        return;
    }

    let mut updated_config = set_toml_val(content, clean_key, value, is_string);
    
    if value == "true" {
        if clean_key == "purities_overrides_impurities" {
            updated_config = set_toml_val(&updated_config, "impurities_overrides_purities", "false", false);
        } else if clean_key == "impurities_overrides_purities" {
            updated_config = set_toml_val(&updated_config, "purities_overrides_impurities", "false", false);
        }
    }

    fs::write(CONFIG_PATH, updated_config).unwrap();
    println!("Updated setting: {} = {}", clean_key, value);
}

fn read_single_setting(content: &str, key: &str) {
    let normalized_key = key.trim().to_lowercase().replace("reservoir.", "");
    let clean_key = match normalized_key.as_str() {
        "name" => "name",
        "purities_overrides_impurities" => "purities_overrides_impurities",
        "impurities_overrides_purities" => "impurities_overrides_purities",
        "suppress_nested_warning" | "suppress" => "suppress_nested_warning",
        "enforce_password_on_project_import" | "enforce_password" => "enforce_password_on_project_import",
        "github_repo" | "repo" => "github_repo",
        "github_cred_alias" | "cred_alias" => "github_cred_alias",
        "disable_overwrite_check" => "disable_overwrite_check",
        "overwrite_check_exclude" => "overwrite_check_exclude",
        "server_mode" | "server" => "server_mode",
        "time_display" | "timezone" | "time_zone" => "time_display",
        "emergency_backup_limit" | "backup_limit" => "emergency_backup_limit",
        _ => {
            println!("Error: Unsupported setting key '{}'.", key);
            return;
        }
    };

    if let Some(val) = get_toml_val(content, clean_key) {
        println!("{}", val);
    } else {
        println!("Setting '{}' is not configured.", clean_key);
    }
}

fn interactive_menu(mut content: String) {
    loop {
        let current_name = get_toml_val(&content, "name").unwrap_or_else(|| "unnamed".to_string());
        let p_overrides = get_toml_val(&content, "purities_overrides_impurities").unwrap_or_else(|| "false".to_string());
        let i_overrides = get_toml_val(&content, "impurities_overrides_purities").unwrap_or_else(|| "false".to_string());
        let current_nested = get_toml_val(&content, "suppress_nested_warning").unwrap_or_else(|| "false".to_string());
        let current_pwd = get_toml_val(&content, "enforce_password_on_project_import").unwrap_or_else(|| "false".to_string());
        let current_repo = get_toml_val(&content, "github_repo").unwrap_or_else(|| "".to_string());
        let current_alias = get_toml_val(&content, "github_cred_alias").unwrap_or_else(|| "".to_string());
        let current_overwrite_disabled = get_toml_val(&content, "disable_overwrite_check").unwrap_or_else(|| "false".to_string());
        let current_overwrite_exclude = get_toml_val(&content, "overwrite_check_exclude").unwrap_or_else(|| "".to_string());
        let current_server_mode = get_toml_val(&content, "server_mode").unwrap_or_else(|| "false".to_string());
        let current_time_display = get_toml_val(&content, "time_display").unwrap_or_else(|| "local".to_string());
        let current_backup_limit = get_toml_val(&content, "emergency_backup_limit").unwrap_or_else(|| "10".to_string());

        println!("\n=======================================================");
        println!("             DAM CONFIGURATION DASHBOARD               ");
        println!("=======================================================");
        println!(" 1. Reservoir Name                   : {}", current_name);
        println!(" 2. Conflict: Purities Win           : {}", p_overrides);
        println!(" 3. Conflict: Impurities Win         : {}", i_overrides);
        println!(" 4. Suppress Nesting Warnings        : {}", current_nested);
        println!(" 5. Enforce Password Encrypt         : {}", current_pwd);
        println!(" 6. GitHub Repository Target         : {}", if current_repo.is_empty() { "[Not Configured]" } else { &current_repo });
        println!(" 7. GitHub Credential Alias          : {}", if current_alias.is_empty() { "[Not Configured]" } else { &current_alias });
        println!(" 8. Disable Overwrite Hash Check     : {}", current_overwrite_disabled);
        println!(" 9. Overwrite Check Exclude Paths    : {}", if current_overwrite_exclude.is_empty() { "[None]" } else { &current_overwrite_exclude });
        println!("10. Server Automation Mode         : {}", current_server_mode);
        println!("11. Timestamp Display (local/utc)   : {}", current_time_display);
        println!("12. Emergency Backup Retention Limit : {}", current_backup_limit);
        println!("13. Save and Exit");
        println!("=======================================================");
        print!("Choose option (1-13): ");
        io::stdout().flush().unwrap();

        let mut choice = String::new();
        let _ = crate::prompts::read_line(&mut choice);

        match choice.trim() {
            "1" => {
                print!("Enter new project/reservoir name: ");
                io::stdout().flush().unwrap();
                let mut next_name = String::new();
                let _ = crate::prompts::read_line(&mut next_name);
                let trimmed = next_name.trim();
                if !trimmed.is_empty() {
                    content = set_toml_val(&content, "name", trimmed, true);
                }
            }
            "2" => {
                let next_val = if p_overrides == "true" { "false" } else { "true" };
                content = set_toml_val(&content, "purities_overrides_impurities", next_val, false);
                if next_val == "true" {
                    content = set_toml_val(&content, "impurities_overrides_purities", "false", false);
                }
                println!("Rule changed: 'Purities Win' is now {}", next_val);
            }
            "3" => {
                let next_val = if i_overrides == "true" { "false" } else { "true" };
                content = set_toml_val(&content, "impurities_overrides_purities", next_val, false);
                if next_val == "true" {
                    content = set_toml_val(&content, "purities_overrides_impurities", "false", false);
                }
                println!("Rule changed: 'Impurities Win' is now {}", next_val);
            }
            "4" => {
                let next_val = if current_nested == "true" { "false" } else { "true" };
                content = set_toml_val(&content, "suppress_nested_warning", next_val, false);
                println!("Rule changed: 'Suppress Nesting Warnings' is now {}", next_val);
            }
            "5" => {
                let next_val = if current_pwd == "true" { "false" } else { "true" };
                content = set_toml_val(&content, "enforce_password_on_project_import", next_val, false);
                println!("Rule changed: 'Enforce Password Encrypt' is now {}", next_val);
            }
            "6" => {
                print!("Enter GitHub Target Repository (e.g., owner/repo_name): ");
                io::stdout().flush().unwrap();
                let mut next_repo = String::new();
                let _ = crate::prompts::read_line(&mut next_repo);
                let trimmed = next_repo.trim();
                if !trimmed.is_empty() {
                    content = set_toml_val(&content, "github_repo", trimmed, true);
                    println!("GitHub Target Repository changed to: {}", trimmed);
                }
            }
            "7" => {
                print!("Enter GitHub Credential Alias (or press Enter to reset to defaults): ");
                io::stdout().flush().unwrap();
                let mut next_alias = String::new();
                let _ = crate::prompts::read_line(&mut next_alias);
                let trimmed = next_alias.trim();
                content = set_toml_val(&content, "github_cred_alias", trimmed, true);
                if trimmed.is_empty() {
                    println!("GitHub credential alias cleared.");
                } else {
                    println!("GitHub credential alias set to: {}", trimmed);
                }
            }
            "8" => {
                let next_val = if current_overwrite_disabled == "true" { "false" } else { "true" };
                content = set_toml_val(&content, "disable_overwrite_check", next_val, false);
                println!("Rule changed: 'Disable Overwrite Hash Check' is now {}", next_val);
            }
            "9" => {
                print!("Enter comma-separated paths to always skip the overwrite check for (or press Enter to clear): ");
                io::stdout().flush().unwrap();
                let mut next_exclude = String::new();
                let _ = crate::prompts::read_line(&mut next_exclude);
                let trimmed = next_exclude.trim();
                content = set_toml_val(&content, "overwrite_check_exclude", trimmed, true);
                if trimmed.is_empty() {
                    println!("Overwrite check exclude paths cleared.");
                } else {
                    println!("Overwrite check exclude paths set to: {}", trimmed);
                }
            }
            "10" => {
                let next_val = if current_server_mode == "true" { "false" } else { "true" };
                content = set_toml_val(&content, "server_mode", next_val, false);
                println!("Server automation mode is now {}. When enabled, DAM never prompts; unsafe sync operations require --force.", next_val);
            }
            "11" => {
                println!("Choose timestamp display: [l]ocal (default) or [u]tc");
                print!("Time display [local/utc]: ");
                io::stdout().flush().unwrap();
                let mut next_mode = String::new();
                let _ = crate::prompts::read_line(&mut next_mode);
                match next_mode.trim().to_ascii_lowercase().as_str() {
                    "l" | "local" => content = set_toml_val(&content, "time_display", "local", true),
                    "u" | "utc" => content = set_toml_val(&content, "time_display", "utc", true),
                    _ => println!("No change; enter 'local' or 'utc'."),
                }
            }
            "12" => {
                print!("Enter new emergency backup retention limit (default is 10, 0 to disable): ");
                io::stdout().flush().unwrap();
                let mut next_limit = String::new();
                let _ = crate::prompts::read_line(&mut next_limit);
                let trimmed = next_limit.trim();
                if trimmed.is_empty() {
                    content = set_toml_val(&content, "emergency_backup_limit", "10", false);
                } else {
                    if let Ok(limit) = trimmed.parse::<usize>() {
                    content = set_toml_val(&content, "emergency_backup_limit", &limit.to_string(), false);
                    println!("Emergency backup retention limit set to {limit} (0 disables backups).");
                } else {
                    println!("Invalid limit; enter a non-negative integer or press Enter for 10.");
                }
                }
            }
            "13" | "" => {
                fs::write(CONFIG_PATH, &content).unwrap();
                println!("Changes successfully committed to config.toml!");
                break;
            }
            _ => {
                println!("Invalid selection. Please try again.");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{format_timestamp_in_mode, get_toml_val, set_toml_val};

    #[test]
    fn timestamp_display_defaults_to_local_and_supports_utc() {
        let timestamp = "2026-12-24T12:34:56+02:00";
        assert_eq!(
            format_timestamp_in_mode(timestamp, "utc"),
            "2026-12-24 10:34:56 UTC"
        );
        let local = format_timestamp_in_mode(timestamp, "local");
        assert!(local.contains("2026-12-24"));
        assert!(local.contains("("));
    }

    #[test]
    fn time_display_setting_is_stored_as_a_string() {
        let config = set_toml_val("[reservoir]\n", "time_display", "utc", true);
        assert_eq!(get_toml_val(&config, "time_display").as_deref(), Some("utc"));
    }
}