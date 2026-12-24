use crate::cli::CredsCommands;
use crate::core::credentials::{delete_credential, load_aliases, save_credential, Credential};
use std::io::{self, Write};

pub fn run(command: CredsCommands) {
    match command {
        CredsCommands::Create { alias, vault, cred_type, secret_file } => {
            let interactive = crate::prompts::can_prompt();
            let use_vault = vault || !interactive;
            let alias_name = if let Some(a) = alias {
                a
            } else if !interactive {
                println!("❌ Non-interactive credential creation requires --alias.");
                return;
            } else {
                print!("Enter alias name (e.g., github_personal): ");
                let _ = io::stdout().flush();
                let mut input = String::new();
                let _ = crate::prompts::read_line(&mut input);
                input.trim().to_string()
            };
            let alias_name = alias_name.trim().to_string();
            if alias_name.is_empty() {
                println!("❌ Credential alias cannot be empty.");
                return;
            }

            let cred_type = if let Some(kind) = cred_type {
                normalize_credential_type(&kind)
            } else if interactive {
                println!("Select Credential Type:");
                println!("  1. Fine-Grained Token (GitHub)");
                println!("  2. Classic Token (GitHub)");
                println!("  3. SSH Key path");
                println!("  4. Generic Secret");
                print!("Choice [1-4]: ");
                let _ = io::stdout().flush();
                let mut choice = String::new();
                let _ = crate::prompts::read_line(&mut choice);
                match choice.trim() {
                    "1" => Some("FineGrainedToken"),
                    "2" => Some("ClassicToken"),
                    "3" => Some("SshKey"),
                    "4" => Some("Generic"),
                    _ => None,
                }
            } else {
                None
            };

            let Some(cred_type) = cred_type else {
                println!("❌ Provide --type fine-grained|classic|ssh-key|generic (or choose 1-4 interactively).");
                return;
            };

            let secret = if let Some(path) = secret_file {
                if cred_type == "SshKey" {
                    if let Err(error) = crate::prompts::validate_secret_file(std::path::Path::new(&path)) {
                        println!("❌ {error}");
                        return;
                    }
                    path
                } else {
                    match crate::prompts::read_secret_file(std::path::Path::new(&path)) {
                        Ok(secret) => secret,
                        Err(error) => {
                            println!("❌ {error}");
                            return;
                        }
                    }
                }
            } else if !interactive {
                println!("❌ Non-interactive credential creation requires --secret-file.");
                return;
            } else if cred_type == "SshKey" {
                print!("Enter path to private SSH key: ");
                let _ = io::stdout().flush();
                let mut path = String::new();
                let _ = crate::prompts::read_line(&mut path);
                path.trim().to_string()
            } else {
                match crate::prompts::read_secret(&format!("Enter {cred_type}: ")) {
                    Ok(secret) => secret,
                    Err(error) => {
                        println!("❌ {error}");
                        return;
                    }
                }
            };

            let cred = Credential {
                alias: alias_name.clone(),
                cred_type: cred_type.to_string(),
                secret: secret.trim().to_string(),
                extra: None,
            };

            match save_credential(cred, use_vault) {
                Ok(_) => {
                    if use_vault {
                        println!("✓ Credential '{}' saved securely in local Encrypted Vault.", alias_name);
                    } else {
                        println!("✓ Credential '{}' saved securely in OS Keychain.", alias_name);
                    }
                }
                Err(e) => println!("❌ Failed to save credential: {}", e),
            }
        }
        CredsCommands::List { vault: _ } => {
            let aliases = load_aliases();
            if aliases.is_empty() {
                println!("No credentials found.");
            } else {
                println!("Registered Credential Aliases:");
                for a in aliases {
                    println!("  - {}", a);
                }
            }
        }
        CredsCommands::Delete { alias, vault } => {
            match delete_credential(&alias, vault) {
                Ok(_) => println!("✓ Credential '{}' deleted successfully.", alias),
                Err(e) => println!("❌ Failed to delete credential: {}", e),
            }
        }
    }
}

fn normalize_credential_type(kind: &str) -> Option<&'static str> {
    match kind.trim().to_ascii_lowercase().as_str() {
        "fine-grained" | "finegrainedtoken" | "fine-grained-token" => Some("FineGrainedToken"),
        "classic" | "classictoken" | "classic-token" => Some("ClassicToken"),
        "ssh-key" | "sshkey" => Some("SshKey"),
        "generic" | "secret" => Some("Generic"),
        _ => None,
    }
}