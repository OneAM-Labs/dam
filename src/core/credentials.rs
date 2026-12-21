use crate::core::crypto::{decrypt, encrypt};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

const VAULT_PASSWORD_FILE_ENV: &str = "DAM_VAULT_PASSWORD_FILE";
const VAULT_PASSWORD_ENV: &str = "DAM_VAULT_PASSWORD";

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Credential {
    pub alias: String,
    pub cred_type: String,
    pub secret: String,
    pub extra: Option<String>,
}

fn global_dir() -> PathBuf {
    let home = env::var("HOME")
        .or_else(|_| env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".to_string());
    let path = PathBuf::from(home).join(".damconfig");
    fs::create_dir_all(&path).unwrap_or_default();
    #[cfg(unix)]
    {
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o700));
    }
    path
}

fn index_path() -> PathBuf {
    global_dir().join("aliases.json")
}

fn vault_path() -> PathBuf {
    global_dir().join("vault.bin")
}

pub fn load_aliases() -> Vec<String> {
    if let Ok(data) = fs::read_to_string(index_path()) {
        serde_json::from_str(&data).unwrap_or_default()
    } else {
        Vec::new()
    }
}

fn add_alias(alias: &str) {
    let mut aliases = load_aliases();
    if !aliases.contains(&alias.to_string()) {
        aliases.push(alias.to_string());
        let _ = fs::write(
            index_path(),
            serde_json::to_string(&aliases).unwrap_or_default(),
        );
    }
}

fn remove_alias(alias: &str) {
    let mut aliases = load_aliases();
    aliases.retain(|a| a != alias);
    let _ = fs::write(
        index_path(),
        serde_json::to_string(&aliases).unwrap_or_default(),
    );
}

#[cfg(unix)]
fn set_owner_only_file_permissions(path: &Path) -> Result<(), String> {
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(|e| e.to_string())
}

#[cfg(not(unix))]
fn set_owner_only_file_permissions(_path: &Path) -> Result<(), String> {
    Ok(())
}

#[cfg(unix)]
fn check_password_file_permissions(path: &Path) -> Result<(), String> {
    let mode = fs::metadata(path)
        .map_err(|e| format!("Failed to inspect password file '{}': {}", path.display(), e))?
        .permissions()
        .mode();
    if mode & 0o077 != 0 {
        return Err(format!(
            "Refusing to read vault password file '{}' with insecure permissions ({:04o}). Restrict it to owner-only access (e.g. `chmod 600 {}`).",
            path.display(),
            mode & 0o777,
            path.display()
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
fn check_password_file_permissions(_path: &Path) -> Result<(), String> {
    Ok(())
}

fn write_owner_only(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|e| e.to_string())?;
    file.write_all(bytes).map_err(|e| e.to_string())?;
    set_owner_only_file_permissions(path)?;
    Ok(())
}

fn read_password_file(path: &Path) -> Result<String, String> {
    check_password_file_permissions(path)?;
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("Failed to read vault password file '{}': {}", path.display(), e))?;
    let password = raw.trim_end_matches(['\r', '\n']).to_string();
    if password.trim().is_empty() {
        return Err(format!(
            "Vault password file '{}' is empty. Provide a non-empty master password.",
            path.display()
        ));
    }
    Ok(password)
}

fn resolve_vault_password_from(
    password_file: Option<&str>,
    env_password: Option<&str>,
    is_tty: bool,
    confirm_new: bool,
) -> Result<String, String> {
    if let Some(file_path) = password_file {
        let trimmed = file_path.trim();
        if trimmed.is_empty() {
            return Err(format!("{} is set but empty.", VAULT_PASSWORD_FILE_ENV));
        }
        return read_password_file(Path::new(trimmed));
    }

    if let Some(pwd) = env_password {
        if pwd.trim().is_empty() {
            return Err(format!(
                "{} is set but blank. Provide a non-empty master password via {} (recommended).",
                VAULT_PASSWORD_ENV, VAULT_PASSWORD_FILE_ENV
            ));
        }
        eprintln!(
            "⚠️  Warning: Reading the vault master password from the {} environment variable exposes it to process listings and child processes. Prefer {} pointing to a chmod 600 file.",
            VAULT_PASSWORD_ENV, VAULT_PASSWORD_FILE_ENV
        );
        return Ok(pwd.to_string());
    }

    if !is_tty {
        return Err(format!(
            "Vault master password is required in non-interactive/headless mode. Set {} to an owner-only (chmod 600) password file, or run interactively in a TTY.",
            VAULT_PASSWORD_FILE_ENV
        ));
    }

    let pwd = rpassword::prompt_password("Enter Vault Master Password: ")
        .map_err(|e| format!("Failed to read vault master password: {}", e))?;
    if pwd.trim().is_empty() {
        return Err("Vault master password cannot be blank.".to_string());
    }

    if confirm_new {
        let confirm = rpassword::prompt_password("Confirm Vault Master Password: ")
            .map_err(|e| format!("Failed to confirm vault master password: {}", e))?;
        if pwd != confirm {
            return Err("Vault master passwords do not match.".to_string());
        }
    }

    Ok(pwd)
}

fn resolve_vault_password(confirm_new: bool) -> Result<String, String> {
    let password_file = env::var(VAULT_PASSWORD_FILE_ENV).ok();
    let env_password = env::var(VAULT_PASSWORD_ENV).ok();
    let is_tty = io::stdin().is_terminal();
    resolve_vault_password_from(
        password_file.as_deref(),
        env_password.as_deref(),
        is_tty,
        confirm_new,
    )
}

fn load_vault_at(path: &Path, password: &str) -> Result<HashMap<String, Credential>, String> {
    if !path.exists() {
        return Ok(HashMap::new());
    }
    let data = fs::read(path).map_err(|e| e.to_string())?;
    let json = decrypt(&data, password).map_err(|e| e.to_string())?;
    let map = serde_json::from_slice(&json).map_err(|e| e.to_string())?;
    Ok(map)
}

fn save_vault_at(
    path: &Path,
    map: &HashMap<String, Credential>,
    password: &str,
) -> Result<(), String> {
    if password.trim().is_empty() {
        return Err("Vault master password cannot be blank.".to_string());
    }
    let json = serde_json::to_vec(map).map_err(|e| e.to_string())?;
    let encrypted = encrypt(&json, password).map_err(|e| e.to_string())?;
    write_owner_only(path, &encrypted)
}

pub fn save_credential(cred: Credential, use_vault: bool) -> Result<(), String> {
    if use_vault {
        let path = vault_path();
        let is_new_vault = !path.exists();
        let pwd = resolve_vault_password(is_new_vault)?;
        let mut map = load_vault_at(&path, &pwd)?;
        map.insert(cred.alias.clone(), cred.clone());
        save_vault_at(&path, &map, &pwd)?;
        add_alias(&cred.alias);
        Ok(())
    } else {
        let entry = keyring::Entry::new("dam_cli", &cred.alias).map_err(|e| e.to_string())?;
        let json = serde_json::to_string(&cred).map_err(|e| e.to_string())?;
        entry.set_password(&json).map_err(|e| e.to_string())?;
        add_alias(&cred.alias);
        Ok(())
    }
}

pub fn get_credential(alias: &str, use_vault: bool) -> Result<Credential, String> {
    if use_vault {
        let path = vault_path();
        if !path.exists() {
            return Err("Encrypted vault does not exist".to_string());
        }
        let pwd = resolve_vault_password(false)?;
        let map = load_vault_at(&path, &pwd)?;
        map.get(alias)
            .cloned()
            .ok_or_else(|| "Alias not found in vault".to_string())
    } else {
        let entry = keyring::Entry::new("dam_cli", alias).map_err(|e| e.to_string())?;
        let json = entry.get_password().map_err(|e| e.to_string())?;
        serde_json::from_str(&json).map_err(|e| e.to_string())
    }
}

pub fn delete_credential(alias: &str, use_vault: bool) -> Result<(), String> {
    if use_vault {
        let path = vault_path();
        if !path.exists() {
            return Err("Encrypted vault does not exist".to_string());
        }
        let pwd = resolve_vault_password(false)?;
        let mut map = load_vault_at(&path, &pwd)?;
        if map.remove(alias).is_some() {
            save_vault_at(&path, &map, &pwd)?;
            remove_alias(alias);
        }
        Ok(())
    } else {
        let entry = keyring::Entry::new("dam_cli", alias).map_err(|e| e.to_string())?;
        entry.delete_password().map_err(|e| e.to_string())?;
        remove_alias(alias);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_temp_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("dam_issue53_{}_{}", std::process::id(), name))
    }

    #[test]
    fn reads_password_from_file_headlessly() {
        let path = unique_temp_path("valid_pwd.key");
        write_owner_only(&path, b"super-secret-passphrase\r\n").expect("write password file");

        let resolved =
            resolve_vault_password_from(Some(path.to_str().unwrap()), None, false, false)
                .expect("should read password from file without TTY");
        assert_eq!(resolved, "super-secret-passphrase");

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn rejects_empty_password_file() {
        let path = unique_temp_path("empty_pwd.key");
        write_owner_only(&path, b"   \n").expect("write empty password file");

        let err = resolve_vault_password_from(Some(path.to_str().unwrap()), None, false, false)
            .expect_err("empty password file should be rejected");
        assert!(err.contains("empty"));

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn rejects_blank_env_password_without_prompting() {
        let err = resolve_vault_password_from(None, Some("   "), false, false)
            .expect_err("blank env password should error immediately");
        assert!(err.contains("blank"));
    }

    #[test]
    fn fails_fast_in_headless_mode_when_no_password_source() {
        let err = resolve_vault_password_from(None, None, false, false)
            .expect_err("headless mode without password should fail fast");
        assert!(err.contains(VAULT_PASSWORD_FILE_ENV));
    }

    #[test]
    fn allows_legacy_env_password_for_backwards_compatibility() {
        let resolved = resolve_vault_password_from(None, Some("legacy-secret"), false, false)
            .expect("non-empty legacy env password should still work");
        assert_eq!(resolved, "legacy-secret");
    }

    #[cfg(unix)]
    #[test]
    fn rejects_insecure_password_file_permissions_on_unix() {
        let path = unique_temp_path("insecure_pwd.key");
        fs::write(&path, b"secret-pass\n").expect("write insecure password file");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("set 0644 mode");

        let err = resolve_vault_password_from(Some(path.to_str().unwrap()), None, false, false)
            .expect_err("world-readable password file must be rejected");
        assert!(err.contains("chmod 600"));

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn vault_roundtrip_and_wrong_password_protection() {
        let path = unique_temp_path("test_vault.bin");
        let _ = fs::remove_file(&path);

        let mut map = HashMap::new();
        map.insert(
            "github_main".to_string(),
            Credential {
                alias: "github_main".to_string(),
                cred_type: "FineGrainedToken".to_string(),
                secret: "ghp_test_token".to_string(),
                extra: None,
            },
        );

        assert!(save_vault_at(&path, &map, "   ").is_err());
        save_vault_at(&path, &map, "correct-master-password").expect("save vault");

        let loaded =
            load_vault_at(&path, "correct-master-password").expect("decrypt vault with valid pass");
        assert_eq!(loaded.get("github_main").unwrap().secret, "ghp_test_token");

        assert!(
            load_vault_at(&path, "wrong-master-password").is_err(),
            "wrong password must fail instead of returning empty map"
        );

        let _ = fs::remove_file(&path);
    }
}
