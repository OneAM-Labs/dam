use std::io::{self, IsTerminal, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};

static NO_INPUT: AtomicBool = AtomicBool::new(false);
static ASSUME_YES: AtomicBool = AtomicBool::new(false);

pub fn configure(no_input: bool, assume_yes: bool) {
    NO_INPUT.store(no_input, Ordering::Relaxed);
    ASSUME_YES.store(assume_yes, Ordering::Relaxed);
}

pub fn env_enabled(name: &str) -> bool {
    std::env::var(name)
        .map(|value| {
            !matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "" | "0" | "false" | "no" | "off"
            )
        })
        .unwrap_or(false)
}

/// Returns true only when DAM can safely prompt without blocking a headless job.
pub fn can_prompt() -> bool {
    if NO_INPUT.load(Ordering::Relaxed) || std::env::var_os("DAM_NO_INPUT").is_some() {
        return false;
    }
    if std::env::var_os("DAM_ALLOW_PIPED_INPUT").is_some() {
        return true;
    }
    io::stdin().is_terminal() && io::stdout().is_terminal()
}

/// Read a line only in an interactive session (or when piped input was explicitly enabled).
/// In headless mode, leaves the buffer empty and returns `Ok(0)` rather than waiting on stdin.
pub fn read_line(buffer: &mut String) -> io::Result<usize> {
    if !can_prompt() {
        return Ok(0);
    }
    io::stdin().read_line(buffer)
}

/// Read a confirmation using a safe caller-provided default. `--yes` only opts into
/// confirmations that the caller explicitly marks as safe to auto-approve.
pub fn confirm(prompt: &str, default: bool, allow_yes: bool) -> bool {
    if allow_yes
        && (ASSUME_YES.load(Ordering::Relaxed) || std::env::var_os("DAM_ASSUME_YES").is_some())
    {
        return true;
    }
    if !can_prompt() {
        return default;
    }

    print!("{prompt}");
    let _ = io::stdout().flush();
    let mut answer = String::new();
    if read_line(&mut answer).is_err() {
        return default;
    }
    match answer.trim().to_ascii_lowercase().as_str() {
        "y" | "yes" => true,
        "n" | "no" => false,
        _ => default,
    }
}

/// Exact-name confirmation is intentionally never bypassed by `--yes` or headless defaults.
pub fn confirm_exact(prompt: &str, expected: &str) -> bool {
    if !can_prompt() {
        return false;
    }
    print!("{prompt}");
    let _ = io::stdout().flush();
    let mut answer = String::new();
    read_line(&mut answer).is_ok() && answer.trim() == expected
}

/// Hidden password input is interactive-only. Headless callers must provide a protected file
/// or another explicit credential source rather than accidentally reading from a pipe.
pub fn read_secret(prompt: &str) -> Result<String, String> {
    if !can_prompt() {
        return Err("Secret input requires a TTY; provide a protected secret file instead.".into());
    }
    rpassword::prompt_password(prompt).map_err(|error| format!("Failed to read secret: {error}"))
}

/// Read a secret from a file with owner-only permissions on Unix.
pub fn validate_secret_file(path: &std::path::Path) -> Result<(), String> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|error| format!("Unable to inspect secret file: {error}"))?;
    if !metadata.file_type().is_file() {
        return Err("Secret input must be a regular file, not a symlink or special file.".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if metadata.permissions().mode() & 0o077 != 0 || metadata.uid() != unsafe { libc::geteuid() } {
            return Err("Secret file must be owned by this user with owner-only permissions (chmod 600).".into());
        }
    }
    Ok(())
}

pub fn read_secret_file(path: &std::path::Path) -> Result<String, String> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    let mut file = options
        .open(path)
        .map_err(|error| format!("Unable to open secret file safely: {error}"))?;
    let metadata = file
        .metadata()
        .map_err(|error| format!("Unable to inspect secret file: {error}"))?;
    if !metadata.is_file() {
        return Err("Secret input must be a regular file.".into());
    }
    if metadata.len() > 1024 * 1024 {
        return Err("Secret file exceeds the 1 MiB safety limit.".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if metadata.permissions().mode() & 0o077 != 0 || metadata.uid() != unsafe { libc::geteuid() } {
            return Err("Secret file must be owned by this user with owner-only permissions (chmod 600).".into());
        }
    }
    let mut contents = String::new();
    file.read_to_string(&mut contents)
        .map_err(|error| format!("Unable to read secret file: {error}"))?;
    let secret = contents.trim_end_matches(['\r', '\n']).to_string();
    if secret.is_empty() {
        return Err("Secret file is empty.".into());
    }
    Ok(secret)
}

pub fn read_configured_secret(file_env: &str, prompt: &str) -> Result<String, String> {
    if let Some(path) = std::env::var_os(file_env) {
        return read_secret_file(std::path::Path::new(&path));
    }
    read_secret(prompt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automation_flags_keep_destructive_confirmations_denied() {
        configure(true, true);
        assert!(confirm("safe?", false, true));
        assert!(!confirm("overwrite?", false, false));
        assert!(!confirm_exact("destroy?", "project"));
        configure(false, false);
    }

    #[test]
    fn protected_secret_file_rejects_empty_and_reads_value() {
        let path = std::env::temp_dir().join(format!("dam-secret-{}", std::process::id()));
        std::fs::write(&path, "secret-value\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert_eq!(read_secret_file(&path).unwrap(), "secret-value");
        std::fs::write(&path, "\n").unwrap();
        assert!(read_secret_file(&path).is_err());
        let _ = std::fs::remove_file(path);
    }

    #[cfg(unix)]
    #[test]
    fn protected_secret_file_rejects_group_read_and_symlinks() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let path = std::env::temp_dir().join(format!("dam-secret-insecure-{}", std::process::id()));
        let link = std::env::temp_dir().join(format!("dam-secret-link-{}", std::process::id()));
        std::fs::write(&path, "secret-value").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read_secret_file(&path).unwrap_err().contains("owner-only"));
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let _ = std::fs::remove_file(&link);
        symlink(&path, &link).unwrap();
        assert!(read_secret_file(&link).is_err());
        let _ = std::fs::remove_file(link);
        let _ = std::fs::remove_file(path);
    }
}
