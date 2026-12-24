use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::env;
use std::fs::{self, File};
use std::io::{self, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const UPDATE_URL: &str = "https://dam-pcp.web.app/latest.json";
const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

// --- TERMINAL COLOR SUPPORT --- //
//
// Decides once per run whether it's safe to emit ANSI escape codes, so
// dumb terminals, piped output, and CI logs get plain text instead of
// garbage like "^[[1;33m" in their output.

/// On Windows, ANSI escapes are only rendered by the console if
/// `ENABLE_VIRTUAL_TERMINAL_PROCESSING` is turned on for the output
/// handle. Modern Windows Terminal turns this on itself, but plain
/// `cmd.exe` and older PowerShell hosts do not — this is the same gap
/// that Python's `rich` papers over via `colorama` on startup.
///
/// Returns `true` if the console already supports (or was successfully
/// switched into) VT processing. On non-Windows platforms this is
/// always `true`, since real terminals there already speak ANSI.
#[cfg(windows)]
fn enable_windows_ansi_support() -> bool {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Console::{
        GetConsoleMode, GetStdHandle, SetConsoleMode, ENABLE_VIRTUAL_TERMINAL_PROCESSING,
        STD_OUTPUT_HANDLE,
    };

    unsafe {
        let handle = GetStdHandle(STD_OUTPUT_HANDLE);
        if handle == INVALID_HANDLE_VALUE || handle == 0 {
            return false;
        }

        let mut mode: u32 = 0;
        if GetConsoleMode(handle, &mut mode) == 0 {
            // Not a real console (e.g. redirected to a file/pipe without
            // a backing conhost) — let the is_terminal() check downstream
            // be the deciding factor instead.
            return true;
        }

        if mode & ENABLE_VIRTUAL_TERMINAL_PROCESSING != 0 {
            return true; // Already on (Windows Terminal, ConEmu, etc).
        }

        SetConsoleMode(handle, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING) != 0
    }
}

#[cfg(not(windows))]
fn enable_windows_ansi_support() -> bool {
    true
}

/// Detects whether the current stdout can safely render ANSI escapes.
///
/// Honors the common conventions:
/// - `NO_COLOR` (any value) forces color off.
/// - `CLICOLOR_FORCE` (non-"0") forces color on, even when not a TTY
///   (useful for piping into something like `less -R`).
/// - `TERM=dumb` forces color off.
/// - Otherwise, only enable color when stdout is actually a terminal
///   AND (on Windows) VT processing could be enabled for it.
fn supports_color() -> bool {
    if env::var_os("NO_COLOR").is_some() {
        return false;
    }

    if let Some(force) = env::var_os("CLICOLOR_FORCE") {
        if force != "0" {
            return true;
        }
    }

    if let Ok(term) = env::var("TERM") {
        if term == "dumb" {
            return false;
        }
    }

    io::stdout().is_terminal() && enable_windows_ansi_support()
}

/// A small palette resolved once at print time. When color isn't
/// supported, every field is an empty string, so format strings using
/// these fields degrade to plain, readable text with no escape codes.
struct Colors {
    bold: &'static str,
    reset: &'static str,
    underline: &'static str,
    red: &'static str,
    green: &'static str,
    yellow: &'static str,
    blue: &'static str,
}

impl Colors {
    fn detect() -> Self {
        if supports_color() {
            Colors {
                bold: "\x1b[1m",
                reset: "\x1b[0m",
                underline: "\x1b[4m",
                red: "\x1b[1;31m",
                green: "\x1b[1;32m",
                yellow: "\x1b[1;33m",
                blue: "\x1b[34m",
            }
        } else {
            Colors {
                bold: "",
                reset: "",
                underline: "",
                red: "",
                green: "",
                yellow: "",
                blue: "",
            }
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(rename_all = "lowercase")]
enum Urgency {
    Soft,
    Medium,
    Urgent,
}

impl Default for Urgency {
    fn default() -> Self {
        Urgency::Soft
    }
}

#[derive(Serialize, Deserialize, Debug, Clone)]
struct PlatformDownload {
    url: String,
    checksum: String,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
struct Downloads {
    windows: Option<PlatformDownload>,
    linux: Option<PlatformDownload>,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
struct UpdateManifest {
    version: String,
    urgency: Urgency,
    description: String,
    #[serde(default = "default_whats_new")]
    whats_new_url: String,
    downloads: Downloads,
}

#[derive(Serialize, Deserialize, Default)]
struct UpdateCache {
    last_checked: u64,
    last_notified: u64,
    manifest: Option<UpdateManifest>,
}

fn default_whats_new() -> String {
    "https://dam-pcp.web.app/docs#whats-new".to_string()
}

// --- CACHE MANAGEMENT --- //

fn get_cache_path() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(local_app_data) = env::var_os("LOCALAPPDATA") {
            return PathBuf::from(local_app_data).join("DAM").join("update_cache.json");
        }
    }

    #[cfg(not(windows))]
    {
        if let Some(home) = env::var_os("HOME").or_else(|| env::var_os("USERPROFILE")) {
            let cache_root = env::var_os("XDG_CACHE_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(home).join(".cache"));
            return cache_root.join("dam").join("update_cache.json");
        }
    }

    // Last-resort fallback for environments with no writable user-home variables.
    env::temp_dir().join("dam_cli_update_cache.json")
}

fn cache_is_fresh(cache: &UpdateCache, now: u64) -> bool {
    now.saturating_sub(cache.last_checked) < 86400
}

fn refresh_cache_after_update(manifest: &UpdateManifest) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    save_cache(&UpdateCache {
        last_checked: now,
        last_notified: now,
        manifest: Some(manifest.clone()),
    });
}

fn load_cache() -> UpdateCache {
    fs::read_to_string(get_cache_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_cache(cache: &UpdateCache) {
    if let Ok(json) = serde_json::to_string(cache) {
        let path = get_cache_path();
        if let Some(parent) = path.parent() {
            if fs::create_dir_all(parent).is_err() {
                return;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
            }
        }
        let _ = fs::write(path, json);
    }
}

// --- PUBLIC API --- //

pub fn auto_check() {
    cleanup_old_exe();

    if !io::stdout().is_terminal() {
        return;
    }

    let mut cache = load_cache();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    if !cache_is_fresh(&cache, now) {
        if let Some(manifest) = fetch_manifest(Duration::from_secs(5)) {
            cache.last_checked = now;
            cache.manifest = Some(manifest);
            save_cache(&cache);
        } else {
            cache.last_checked = now.saturating_sub(86400 - 3600);
            save_cache(&cache);
        }
    }

    if let Some(manifest) = &cache.manifest {
        if !is_newer_version(CURRENT_VERSION, &manifest.version) {
            return;
        }

        let time_since_notified = now.saturating_sub(cache.last_notified);
        let should_prompt = match manifest.urgency {
            Urgency::Urgent => true,
            Urgency::Medium => time_since_notified >= 86400,
            Urgency::Soft => time_since_notified >= 259200,
        };

        if should_prompt {
            cache.last_notified = now;
            save_cache(&cache);

            let c = Colors::detect();
            println!("\n🔔 {}Auto-Update Alert{}", c.yellow, c.reset);
            if offer_update(manifest) {
                std::process::exit(0);
            }
        }
    }
}

pub fn run(notes_only: bool) {
    cleanup_old_exe();
    println!("🔄 Checking for updates...");

    let mut cache = load_cache();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    let manifest = match fetch_manifest(Duration::from_secs(10)) {
        Some(m) => m,
        None => {
            println!("❌ Failed to connect to the update server.");
            return;
        }
    };

    // Update the cache from a manual run so that the background checks stay in sync
    cache.last_checked = now;
    cache.manifest = Some(manifest.clone());
    save_cache(&cache);

    if notes_only {
        print_release_notes(&manifest);
        println!("No update was installed. Run `dam update` when you are ready to choose an update method.");
        return;
    }

    if !is_newer_version(CURRENT_VERSION, &manifest.version) {
        println!("✅ DAM is up to date (v{}).", CURRENT_VERSION);
        return;
    }

    let _ = offer_update(&manifest);
    // Whether the user declined, used the package manager, or forced a direct update,
    // avoid immediately asking again if the installed version has not changed yet.
    cache.last_notified = now;
    save_cache(&cache);
}

fn print_release_notes(manifest: &UpdateManifest) {
    let package_manager = detect_package_manager_install();
    println!("{}", render_release_notes(manifest, package_manager));
}

fn render_release_notes(manifest: &UpdateManifest, package_manager: Option<PackageManager>) -> String {
    let mut output = format!(
        "\nDAM update information\n  Installed version : v{CURRENT_VERSION}\n  Available version : v{}\n  Priority          : {:?}\n\nWhat this update includes:\n{}\n\nFull release notes: {}\n\nWhat happens if you run `dam update`:\n",
        manifest.version, manifest.urgency, manifest.description, manifest.whats_new_url
    );
    if let Some(pm) = package_manager {
        output.push_str(&format!(
            "  DAM will recommend the {} command: {}\n  No package-manager command runs without your confirmation.\n  Direct binary replacement is a separate explicit choice.\n",
            pm.name(),
            pm.display_command()
        ));
    } else {
        output.push_str(
            "  DAM will download the selected platform build, verify its SHA-256 checksum,\n  stage the executable, then request your approval before replacing the installed binary.\n",
        );
    }
    output
}

/// Presents the appropriate update choice and runs the selected update method.
/// Package-managed installs default to the system package manager; direct replacement
/// is available only after the user explicitly chooses to force it.
fn offer_update(manifest: &UpdateManifest) -> bool {
    print_update_prompt(manifest);

    if let Some(pm) = detect_package_manager_install() {
        println!("⚠️  This appears to be a package-managed installation ({}).", pm.name());
        println!("   Recommended: {}", pm.display_command());
        println!("DAM will not replace a package-managed executable unless you explicitly choose force.");
        if !crate::prompts::can_prompt() {
            println!("Non-interactive mode: DAM did not run a privileged package-manager command.");
            println!("To update DAM, run: {}", pm.display_command());
            return false;
        }
        print!("\nRun package manager now? [Y/n] (or [f]orce direct update): ");
        io::stdout().flush().unwrap();

        let mut input = String::new();
        match crate::prompts::read_line(&mut input) {
            Ok(0) | Err(_) => {
            println!("Update deferred. To update DAM, run: {}\n", pm.display_command());
            return false;
            }
            Ok(_) => {}
        }

        match parse_package_update_choice(&input) {
            PackageUpdateChoice::PackageManager => {
                if run_package_manager_update(pm) {
                    refresh_cache_after_update(manifest);
                    true
                } else {
                    offer_standalone_fallback(pm, manifest)
                }
            }
            PackageUpdateChoice::Force => {
                println!("⚠️  Forcing a direct replacement of the package-managed executable.");
                if execute_update(manifest) {
                    true
                } else {
                    println!("Direct update failed. You can update with: {}", pm.display_command());
                    false
                }
            }
            PackageUpdateChoice::Defer => {
                println!("Update deferred. To update DAM, run: {}\n", pm.display_command());
                false
            }
        }
    } else {
        print!("\nWould you like to install the update now? (y/N): ");
        io::stdout().flush().unwrap();
        let mut input = String::new();
        if crate::prompts::read_line(&mut input).is_ok()
            && input.trim().eq_ignore_ascii_case("y")
        {
            execute_update(manifest)
        } else {
            println!("Update deferred. Continuing execution...\n");
            false
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum PackageUpdateChoice {
    PackageManager,
    Force,
    Defer,
}

fn parse_package_update_choice(input: &str) -> PackageUpdateChoice {
    match input.trim().to_ascii_lowercase().as_str() {
        "" | "y" | "yes" | "p" | "package" => PackageUpdateChoice::PackageManager,
        "f" | "force" => PackageUpdateChoice::Force,
        _ => PackageUpdateChoice::Defer,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum StandaloneFallbackChoice {
    UninstallAndInstall,
    Defer,
}

fn parse_standalone_fallback_choice(input: &str) -> StandaloneFallbackChoice {
    match input.trim().to_ascii_lowercase().as_str() {
        "u" | "uninstall" | "standalone" => StandaloneFallbackChoice::UninstallAndInstall,
        _ => StandaloneFallbackChoice::Defer,
    }
}

fn offer_standalone_fallback(pm: PackageManager, manifest: &UpdateManifest) -> bool {
    println!("\nThe package-manager update failed; DAM is still installed and unchanged.");
    println!("You can remove the package-managed copy and install the verified standalone binary in your user bin directory.");
    if !crate::prompts::can_prompt() {
        println!("Non-interactive mode will not uninstall packages. Fix the package-manager error or rerun interactively to choose this alternative.");
        return false;
    }
    print!("Uninstall {} and install standalone DAM? Type 'u' to confirm [u/N]: ", pm.name());
    let _ = io::stdout().flush();
    let mut input = String::new();
    if !matches!(crate::prompts::read_line(&mut input), Ok(n) if n > 0)
        || parse_standalone_fallback_choice(&input) != StandaloneFallbackChoice::UninstallAndInstall
    {
        println!("No changes made. The package-managed installation remains in place.");
        return false;
    }
    uninstall_and_install_standalone(pm, manifest)
}

fn standalone_install_path() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/bin/dam"))
    }
    #[cfg(windows)]
    {
        env::var_os("LOCALAPPDATA")
            .map(|home| PathBuf::from(home).join("Programs/DAM/dam.exe"))
    }
}

fn uninstall_and_install_standalone(pm: PackageManager, manifest: &UpdateManifest) -> bool {
    let Some(target) = standalone_install_path() else {
        println!("❌ Could not determine your user-local binary directory; package was not removed.");
        return false;
    };
    if target.exists() {
        println!("❌ Standalone target already exists: {}", target.display());
        println!("   Move or remove it first; package was not removed.");
        return false;
    }
    let Some(parent) = target.parent() else {
        println!("❌ Invalid standalone install path; package was not removed.");
        return false;
    };
    if let Err(error) = fs::create_dir_all(parent) {
        println!("❌ Cannot prepare {}: {}. Package was not removed.", parent.display(), error);
        return false;
    }

    let Some((archive, extract_dir, new_bin)) = download_update_binary(manifest) else {
        println!("❌ Could not download and verify the standalone update. Package was not removed.");
        return false;
    };

    let staged = parent.join(format!(".dam-new-{}", std::process::id()));
    if let Err(error) = fs::copy(&new_bin, &staged) {
        println!("❌ Could not stage standalone executable: {}. Package was not removed.", error);
        cleanup_update_payload(&archive, &extract_dir);
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(error) = fs::set_permissions(&staged, fs::Permissions::from_mode(0o755)) {
            println!("❌ Could not set executable permissions: {}. Package was not removed.", error);
            let _ = fs::remove_file(&staged);
            cleanup_update_payload(&archive, &extract_dir);
            return false;
        }
    }

    println!("Removing the package-managed DAM installation with {}...", pm.name());
    if !run_package_manager_uninstall(pm) {
        let _ = fs::remove_file(&staged);
        cleanup_update_payload(&archive, &extract_dir);
        println!("Package removal failed; the staged standalone binary was discarded.");
        return false;
    }

    if let Err(error) = fs::rename(&staged, &target) {
        println!("❌ Package was removed, but standalone installation could not be finalized: {}", error);
        println!("   Verified binary is staged at: {}", staged.display());
        println!("   Move it to {} and ensure it is executable.", target.display());
        cleanup_update_payload(&archive, &extract_dir);
        return false;
    }
    cleanup_update_payload(&archive, &extract_dir);
    println!("✅ Installed DAM v{} at {}", manifest.version, target.display());
    println!("   Ensure {} is in your PATH.", parent.display());
    refresh_cache_after_update(manifest);
    true
}

// --- CORE UPDATE LOGIC --- //

/// Verifies if we have permissions to overwrite the current executable file.
fn has_write_permission() -> bool {
    if let Ok(current_exe) = env::current_exe() {
        if let Some(parent) = current_exe.parent() {
            // Attempt to create a temporary test file in the directory
            let test_file = parent.join(".dam_update_write_test");
            match File::create(&test_file) {
                Ok(_) => {
                    let _ = fs::remove_file(test_file);
                    return true;
                }
                Err(_) => return false,
            }
        }
    }
    false
}

fn report_permission_denied() {
    println!("❌ DAM cannot replace the installed executable because its directory is not writable.");
    if let Some(pm) = detect_package_manager_install() {
        println!("   This executable is owned by {} and should be updated through that package manager.", pm.name());
        println!("   Recommended command: {}", pm.display_command());
        println!("   Do not run 'sudo dam update'; use the package manager command above instead.");
    } else {
        println!("   Reinstall DAM to a user-writable location, or update it with the package manager that installed it.");
        println!("   Running 'sudo dam update' is not recommended because it can replace the wrong executable or leave ownership inconsistent.");
    }
}

fn execute_update(manifest: &UpdateManifest) -> bool {
    // 1. Check for elevated permissions before downloading anything
    if !has_write_permission() {
        report_permission_denied();
        return false;
    }

    let Some((archive, extract_dir, new_bin)) = download_update_binary(manifest) else {
        return false;
    };
    if apply_update(&new_bin) {
        println!("\n✨ Successfully updated to v{}! ✨", manifest.version);
        refresh_cache_after_update(manifest);
        cleanup_update_payload(&archive, &extract_dir);
        if let Some(pm) = detect_package_manager_install() {
            refresh_package_manager_hashes(pm);
        }
        return true;
    }
    cleanup_update_payload(&archive, &extract_dir);
    false
}

fn download_update_binary(manifest: &UpdateManifest) -> Option<(PathBuf, PathBuf, PathBuf)> {
    let target_os = env::consts::OS;
    let payload = match target_os {
        "windows" => manifest.downloads.windows.as_ref(),
        "linux" => manifest.downloads.linux.as_ref(),
        _ => None,
    };
    let Some(download_info) = payload else {
        println!("⚠️  Auto-update is currently not supported for {}.", target_os);
        println!("Please download the latest version manually from: https://dam-pcp.web.app");
        return None;
    };

    println!("📥 Downloading update payload...");
    let temp_dir = env::temp_dir();
    let suffix = std::process::id();
    let file_name = download_info.url.rsplit('/').next().unwrap_or("dam_update_payload.archive");
    let archive_path = temp_dir.join(format!("dam-update-{suffix}-{file_name}"));
    if !download_file(&download_info.url, &archive_path) {
        println!("❌ Failed to download update payload from the configured URL.");
        return None;
    }

    println!("🔒 Verifying secure checksum...");
    if !verify_checksum(&archive_path, &download_info.checksum) {
        println!("❌ SECURITY ALERT: Checksum mismatch! The downloaded update was rejected.");
        let _ = fs::remove_file(&archive_path);
        return None;
    }
    println!("✅ Checksum verified successfully.");

    println!("📦 Extracting update...");
    let extract_dir = temp_dir.join(format!("dam-extract-{suffix}"));
    let _ = fs::remove_dir_all(&extract_dir);
    if fs::create_dir_all(&extract_dir).is_err() {
        let _ = fs::remove_file(&archive_path);
        println!("❌ Could not create temporary extraction directory.");
        return None;
    }
    let binary_name = if target_os == "windows" { "dam.exe" } else { "dam" };
    if !extract_payload(&archive_path, &extract_dir, binary_name) {
        println!("❌ The verified payload did not contain a valid '{}' executable.", binary_name);
        println!("   Payload: {}", archive_path.display());
        println!("   Extracted files: {}", extract_dir.display());
        return None;
    }
    let Some(binary) = find_executable(&extract_dir, binary_name) else {
        println!("❌ Could not locate the extracted executable.");
        return None;
    };
    Some((archive_path, extract_dir, binary))
}

fn cleanup_update_payload(archive: &Path, extract_dir: &Path) {
    let _ = fs::remove_file(archive);
    let _ = fs::remove_dir_all(extract_dir);
}

fn apply_update(new_bin: &Path) -> bool {
    let current_exe = match env::current_exe() {
        Ok(exe) => exe,
        Err(e) => {
            println!("❌ Could not locate running executable: {}", e);
            return false;
        }
    };

    let old_exe = current_exe.with_extension("old");

    if let Err(e) = fs::rename(&current_exe, &old_exe) {
        if e.kind() == io::ErrorKind::PermissionDenied {
            println!("❌ Permission denied while replacing {}.", current_exe.display());
            report_permission_denied();
        } else {
            println!("❌ Failed to prepare executable for update: {}", e);
        }
        return false;
    }

    if let Err(e) = fs::copy(new_bin, &current_exe) {
        println!("❌ Failed to write new executable: {}", e);
        let _ = fs::rename(&old_exe, &current_exe);
        return false;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(mut perms) = fs::metadata(&current_exe).map(|m| m.permissions()) {
            perms.set_mode(0o755);
            let _ = fs::set_permissions(&current_exe, perms);
        }
    }

    true
}

fn cleanup_old_exe() {
    if let Ok(current_exe) = env::current_exe() {
        let old_exe = current_exe.with_extension("old");
        if old_exe.exists() {
            let _ = fs::remove_file(old_exe);
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum PackageManager {
    Pacman,
    Apt,
    AptGet,
    Dnf,
    Yum,
}

impl PackageManager {
    fn name(&self) -> &'static str {
        match self {
            PackageManager::Pacman => "pacman",
            PackageManager::Apt => "apt",
            PackageManager::AptGet => "apt-get",
            PackageManager::Dnf => "dnf",
            PackageManager::Yum => "yum",
        }
    }

    fn commands(&self) -> Vec<Vec<&'static str>> {
        match self {
            PackageManager::Pacman => vec![vec!["sudo", "pacman", "-Syu", "dam"]],
            PackageManager::Apt => vec![
                vec!["sudo", "apt", "update"],
                vec!["sudo", "apt", "install", "--only-upgrade", "dam"],
            ],
            PackageManager::AptGet => vec![
                vec!["sudo", "apt-get", "update"],
                vec!["sudo", "apt-get", "install", "--only-upgrade", "dam"],
            ],
            PackageManager::Dnf => vec![vec!["sudo", "dnf", "upgrade", "dam"]],
            PackageManager::Yum => vec![vec!["sudo", "yum", "update", "dam"]],
        }
    }

    fn refresh_commands(&self) -> Vec<Vec<&'static str>> {
        match self {
            PackageManager::Pacman => vec![vec!["sudo", "pacman", "-Sy"]],
            PackageManager::Apt => vec![vec!["sudo", "apt", "update"]],
            PackageManager::AptGet => vec![vec!["sudo", "apt-get", "update"]],
            PackageManager::Dnf => vec![vec!["sudo", "dnf", "makecache"]],
            PackageManager::Yum => vec![vec!["sudo", "yum", "makecache"]],
        }
    }

    fn uninstall_commands(&self) -> Vec<Vec<&'static str>> {
        match self {
            PackageManager::Pacman => vec![vec!["sudo", "pacman", "-R", "dam"]],
            PackageManager::Apt => vec![vec!["sudo", "apt", "remove", "dam"]],
            PackageManager::AptGet => vec![vec!["sudo", "apt-get", "remove", "dam"]],
            PackageManager::Dnf => vec![vec!["sudo", "dnf", "remove", "dam"]],
            PackageManager::Yum => vec![vec!["sudo", "yum", "remove", "dam"]],
        }
    }

    fn display_uninstall_command(&self) -> &'static str {
        match self {
            PackageManager::Pacman => "sudo pacman -R dam",
            PackageManager::Apt => "sudo apt remove dam",
            PackageManager::AptGet => "sudo apt-get remove dam",
            PackageManager::Dnf => "sudo dnf remove dam",
            PackageManager::Yum => "sudo yum remove dam",
        }
    }

    fn display_command(&self) -> String {
        match self {
            PackageManager::Pacman => "sudo pacman -Syu dam".to_string(),
            PackageManager::Apt => "sudo apt update && sudo apt install --only-upgrade dam".to_string(),
            PackageManager::AptGet => "sudo apt-get update && sudo apt-get install --only-upgrade dam".to_string(),
            PackageManager::Dnf => "sudo dnf upgrade dam".to_string(),
            PackageManager::Yum => "sudo yum update dam".to_string(),
        }
    }

    fn display_refresh_command(&self) -> String {
        match self {
            PackageManager::Pacman => "sudo pacman -Sy".to_string(),
            PackageManager::Apt => "sudo apt update".to_string(),
            PackageManager::AptGet => "sudo apt-get update".to_string(),
            PackageManager::Dnf => "sudo dnf makecache".to_string(),
            PackageManager::Yum => "sudo yum makecache".to_string(),
        }
    }
}

fn find_program(name: &str) -> Option<PathBuf> {
    if let Some(paths) = env::var_os("PATH") {
        for path in env::split_paths(&paths) {
            let candidate = path.join(name);
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }
    None
}

fn detect_package_manager_install() -> Option<PackageManager> {
    let exe = env::current_exe().ok().and_then(|path| {
        fs::canonicalize(&path).ok().or(Some(path))
    })?;

    // Check package ownership instead of assuming every executable under /usr/bin
    // belongs to whichever package manager happens to be installed on the machine.
    if find_program("pacman").is_some()
        && package_manager_owns_executable("pacman", &["-Qo"], &exe)
    {
        return Some(PackageManager::Pacman);
    }

    if package_manager_owns_executable("dpkg-query", &["-S"], &exe) {
        if find_program("apt").is_some() {
            return Some(PackageManager::Apt);
        }
        if find_program("apt-get").is_some() {
            return Some(PackageManager::AptGet);
        }
    }

    if package_manager_owns_executable("rpm", &["-qf"], &exe) {
        if find_program("dnf").is_some() {
            return Some(PackageManager::Dnf);
        }
        if find_program("yum").is_some() {
            return Some(PackageManager::Yum);
        }
    }

    None
}

fn package_manager_owns_executable(manager: &str, args: &[&str], executable: &Path) -> bool {
    Command::new(manager)
        .args(args)
        .arg(executable)
        .output()
        .is_ok_and(|output| output.status.success())
}

fn run_package_manager_update(pm: PackageManager) -> bool {
    for cmd in pm.commands() {
        let mut program = Command::new(cmd[0]);
        for arg in &cmd[1..] {
            program.arg(arg);
        }
        match program.status() {
            Ok(status) if status.success() => continue,
            Ok(status) => {
                println!("❌ Package manager command exited with status {}.", status);
                println!("   Retry manually with: {}", pm.display_command());
                return false;
            }
            Err(e) => {
                println!("❌ Failed to execute package manager command: {}", e);
                println!("   Run manually with: {}", pm.display_command());
                return false;
            }
        }
    }
    println!("✅ Package manager update finished successfully.");
    true
}

fn run_package_manager_uninstall(pm: PackageManager) -> bool {
    for cmd in pm.uninstall_commands() {
        let mut program = Command::new(cmd[0]);
        for arg in &cmd[1..] {
            program.arg(arg);
        }
        match program.status() {
            Ok(status) if status.success() => continue,
            Ok(status) => {
                println!("❌ Package removal exited with status {}.", status);
                println!("   If needed, retry manually with: {}", pm.display_uninstall_command());
                return false;
            }
            Err(error) => {
                println!("❌ Could not run package removal: {}", error);
                println!("   If needed, run manually: {}", pm.display_uninstall_command());
                return false;
            }
        }
    }
    true
}

fn refresh_package_manager_hashes(pm: PackageManager) {
    println!("🔄 Detected package-managed installation via {}.", match pm {
        PackageManager::Pacman => "pacman",
        PackageManager::Apt => "apt",
        PackageManager::AptGet => "apt-get",
        PackageManager::Dnf => "dnf",
        PackageManager::Yum => "yum",
    });
    println!("   Attempting to refresh package manager metadata / version hashes...");

    for cmd in pm.refresh_commands() {
        let mut program = Command::new(cmd[0]);
        for arg in &cmd[1..] {
            program.arg(arg);
        }
        match program.status() {
            Ok(status) if status.success() => continue,
            Ok(status) => {
                println!("⚠️  Package manager refresh command exited with status {}.", status);
                println!("   If this is a package-managed install, run '{}' manually later.", pm.display_refresh_command());
                return;
            }
            Err(e) => {
                println!("⚠️  Failed to execute package manager refresh command: {}", e);
                println!("   If this is a package-managed install, run '{}' manually later.", pm.display_refresh_command());
                return;
            }
        }
    }

    println!("✅ Package manager metadata refresh completed successfully.");
}

// --- HELPER FUNCTIONS --- //

fn print_update_prompt(manifest: &UpdateManifest) {
    let c = Colors::detect();

    let urgency_color = match manifest.urgency {
        Urgency::Urgent => c.red,
        Urgency::Medium => c.yellow,
        Urgency::Soft => c.green,
    };

    println!("  Current Version : {}v{}{}", c.red, CURRENT_VERSION, c.reset);
    println!("  Latest Version  : {}v{}{}", c.green, manifest.version, c.reset);
    println!(
        "  Priority        : {}{:?}{}",
        urgency_color, manifest.urgency, c.reset
    );
    println!(
        "\n  {}What's New:{}\n  {}",
        c.bold, c.reset, manifest.description
    );
    println!(
        "\n  {}Read the full changelog at:{}\n  {}{}{}",
        c.underline, c.reset, c.blue, manifest.whats_new_url, c.reset
    );
}

fn fetch_manifest(timeout: Duration) -> Option<UpdateManifest> {
    let client = reqwest::blocking::Client::builder()
        .timeout(timeout)
        .build()
        .ok()?;

    let resp = client.get(UPDATE_URL).send().ok()?;
    if resp.status().is_success() {
        resp.json::<UpdateManifest>().ok()
    } else {
        None
    }
}

fn download_file(url: &str, dest: &Path) -> bool {
    let mut response = match reqwest::blocking::get(url) {
        Ok(r) if r.status().is_success() => r,
        _ => return false,
    };

    let mut file = match File::create(dest) {
        Ok(f) => f,
        Err(_) => return false,
    };

    io::copy(&mut response, &mut file).is_ok()
}

fn verify_checksum(path: &Path, expected_hash: &str) -> bool {
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(_) => return false,
    };
    let mut hasher = Sha256::new();
    if io::copy(&mut file, &mut hasher).is_err() {
        return false;
    }
    let hash = hasher.finalize();
    let calculated_hash = format!("{:x}", hash);

    calculated_hash
        .trim()
        .eq_ignore_ascii_case(expected_hash.trim())
}

/// Checks the Magic Bytes of a file to mathematically prove it is an executable program.
fn is_valid_executable(path: &Path) -> bool {
    if let Ok(mut file) = File::open(path) {
        let mut magic = [0u8; 4];
        if file.read_exact(&mut magic).is_ok() {
            let is_elf = magic == [0x7f, b'E', b'L', b'F']; // Linux binary
            let is_mz = magic[0] == b'M' && magic[1] == b'Z'; // Windows binary
            let is_macho = magic == [0xFE, 0xED, 0xFA, 0xCE]
                || magic == [0xFE, 0xED, 0xFA, 0xCF]
                || magic == [0xCF, 0xFA, 0xED, 0xFE]
                || magic == [0xCE, 0xFA, 0xED, 0xFE]; // Mac

            return is_elf || is_mz || is_macho;
        }
    }
    false
}

/// Advanced payload extractor: Will ONLY extract based on the validated extension type to avoid file corruption 
fn extract_payload(archive_path: &Path, dest_dir: &Path, bin_name: &str) -> bool {
    let file_name = archive_path.to_string_lossy().to_lowercase();

    if file_name.ends_with(".zip") {
        if let Ok(file) = File::open(archive_path) {
            if let Ok(mut archive) = zip::ZipArchive::new(file) {
                let _ = archive.extract(dest_dir);
                for i in 0..archive.len() {
                    if let Ok(mut zip_file) = archive.by_index(i) {
                        let outpath = match zip_file.enclosed_name() {
                            Some(path) => dest_dir.join(path),
                            None => continue,
                        };
                        if zip_file.name().ends_with('/') {
                            let _ = fs::create_dir_all(&outpath);
                        } else {
                            if let Some(p) = outpath.parent() {
                                let _ = fs::create_dir_all(p);
                            }
                            if let Ok(mut outfile) = File::create(&outpath) {
                                let _ = io::copy(&mut zip_file, &mut outfile);
                            }
                        }
                    }
                }
                return find_executable(dest_dir, bin_name).is_some();
            }
        }
    } else if is_valid_executable(archive_path) {
        // Uncompressed direct binary fallback (unchanged)
        if let Ok(mut rewind_file) = File::open(archive_path) {
            let out_path = dest_dir.join(bin_name);
            if let Ok(mut out_file) = File::create(&out_path) {
                if io::copy(&mut rewind_file, &mut out_file).is_ok() {
                    return find_executable(dest_dir, bin_name).is_some();
                }
            }
        }
    }

    false
}

fn is_newer_version(current: &str, latest: &str) -> bool {
    let parse = |s: &str| -> Vec<u32> { s.split('.').filter_map(|p| p.parse().ok()).collect() };
    let c_parts = parse(current);
    let l_parts = parse(latest);

    for (c, l) in c_parts.iter().zip(l_parts.iter()) {
        if l > c {
            return true;
        }
        if c > l {
            return false;
        }
    }
    l_parts.len() > c_parts.len()
}

fn find_executable(dir: &Path, target_name: &str) -> Option<PathBuf> {
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if let Some(found) = find_executable(&path, target_name) {
                    return Some(found);
                }
            } else if path.is_file() {
                if let Some(file_name) = path.file_name() {
                    if file_name.to_string_lossy() == target_name {
                        if is_valid_executable(&path) {
                            return Some(path);
                        } else {
                            println!(
                                "⚠️ Debug: Found a file named '{}' at {}, but it failed the Magic Bytes check (not a recognized binary).",
                                target_name,
                                path.display()
                            );
                        }
                    }
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{
        cache_is_fresh, UpdateCache,
        render_release_notes, Downloads, PackageManager, PackageUpdateChoice, StandaloneFallbackChoice,
        UpdateManifest, Urgency,
        parse_package_update_choice, parse_standalone_fallback_choice,
    };

    #[test]
    fn release_notes_explain_changes_and_update_behavior_without_installing() {
        let manifest = UpdateManifest {
            version: "0.7.0".into(),
            urgency: Urgency::Medium,
            description: "Review-first merges and safer workspace cleanup.".into(),
            whats_new_url: "https://example.test/notes".into(),
            downloads: Downloads { windows: None, linux: None },
        };
        let notes = render_release_notes(&manifest, None);
        assert!(notes.contains("What this update includes"));
        assert!(notes.contains("Review-first merges"));
        assert!(notes.contains("SHA-256 checksum"));
        assert!(notes.contains("https://example.test/notes"));
        assert!(notes.contains("approval"));
        let managed = render_release_notes(&manifest, Some(PackageManager::Apt));
        assert!(managed.contains("sudo apt update && sudo apt install --only-upgrade dam"));
        assert!(managed.contains("without your confirmation"));
    }

    #[test]
    fn update_cache_expired_after_24_hours() {
        let now = 200_000;
        let fresh = UpdateCache { last_checked: now - 86_399, ..Default::default() };
        let stale = UpdateCache { last_checked: now - 86_400, ..Default::default() };
        assert!(cache_is_fresh(&fresh, now));
        assert!(!cache_is_fresh(&stale, now));
    }
    #[test]
    fn package_update_defaults_to_package_manager_and_requires_explicit_force() {
        assert_eq!(
            parse_package_update_choice("y"),
            PackageUpdateChoice::PackageManager
        );
        assert_eq!(
            parse_package_update_choice(""),
            PackageUpdateChoice::PackageManager
        );
        assert_eq!(
            parse_package_update_choice("p\n"),
            PackageUpdateChoice::PackageManager
        );
        assert_eq!(
            parse_package_update_choice("PACKAGE"),
            PackageUpdateChoice::PackageManager
        );
        assert_eq!(
            parse_package_update_choice("f"),
            PackageUpdateChoice::Force
        );
        assert_eq!(
            parse_package_update_choice("force"),
            PackageUpdateChoice::Force
        );
        assert!(parse_package_update_choice("n") == PackageUpdateChoice::Defer);
    }

    #[test]
    fn uninstall_fallback_requires_explicit_confirmation() {
        assert_eq!(
            parse_standalone_fallback_choice("y"),
            StandaloneFallbackChoice::Defer
        );
        assert_eq!(
            parse_standalone_fallback_choice("u"),
            StandaloneFallbackChoice::UninstallAndInstall
        );
        assert_eq!(
            parse_standalone_fallback_choice("UNINSTALL"),
            StandaloneFallbackChoice::UninstallAndInstall
        );
        assert_eq!(
            parse_standalone_fallback_choice(""),
            StandaloneFallbackChoice::Defer
        );
    }

    #[test]
    fn package_managers_have_explicit_uninstall_commands() {
        assert_eq!(PackageManager::Pacman.display_uninstall_command(), "sudo pacman -R dam");
        assert_eq!(PackageManager::Apt.display_uninstall_command(), "sudo apt remove dam");
        assert_eq!(PackageManager::Dnf.display_uninstall_command(), "sudo dnf remove dam");
    }
}