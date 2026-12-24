use aes_gcm::{
    aead::{Aead, KeyInit},
    Aes256Gcm, Nonce,
};
use pbkdf2::pbkdf2_hmac;
use rand::Rng;
use sha2::Sha256;
use std::error::Error;

const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 12;
const FORMAT_MAGIC: &[u8; 8] = b"DAMENC01";
const CURRENT_PBKDF2_ITERATIONS: u32 = 600_000;
const LEGACY_PBKDF2_ITERATIONS: u32 = 100_000;

pub fn encrypt(data: &[u8], password: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut salt = [0u8; SALT_LEN];
    rand::thread_rng().fill(&mut salt);

    let mut key = [0u8; 32];
    pbkdf2_hmac::<Sha256>(password.as_bytes(), &salt, CURRENT_PBKDF2_ITERATIONS, &mut key);

    let cipher = Aes256Gcm::new(&key.into());
    let mut nonce_bytes = [0u8; NONCE_LEN];
    rand::thread_rng().fill(&mut nonce_bytes);
    let nonce = Nonce::from_slice(&nonce_bytes);

    let ciphertext = cipher.encrypt(nonce, data).map_err(|_| "Encryption failed")?;

    let mut output = Vec::with_capacity(FORMAT_MAGIC.len() + SALT_LEN + NONCE_LEN + ciphertext.len());
    output.extend_from_slice(FORMAT_MAGIC);
    output.extend_from_slice(&salt);
    output.extend_from_slice(&nonce_bytes);
    output.extend_from_slice(&ciphertext);

    Ok(output)
}

pub fn decrypt(encrypted_data: &[u8], password: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    let (data, iterations) = if encrypted_data.starts_with(FORMAT_MAGIC) {
        (&encrypted_data[FORMAT_MAGIC.len()..], CURRENT_PBKDF2_ITERATIONS)
    } else {
        (encrypted_data, LEGACY_PBKDF2_ITERATIONS)
    };

    if data.len() < SALT_LEN + NONCE_LEN {
        return Err("Invalid data length".into());
    }

    let salt = &data[0..SALT_LEN];
    let nonce_bytes = &data[SALT_LEN..SALT_LEN + NONCE_LEN];
    let ciphertext = &data[SALT_LEN + NONCE_LEN..];

    let mut key = [0u8; 32];
    pbkdf2_hmac::<Sha256>(password.as_bytes(), salt, iterations, &mut key);

    let cipher = Aes256Gcm::new(&key.into());
    let nonce = Nonce::from_slice(nonce_bytes);

    let plaintext = cipher
        .decrypt(nonce, ciphertext)
        .map_err(|_| "Decryption failed - incorrect password or corrupted data")?;

    Ok(plaintext)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versioned_encryption_roundtrips_and_authenticates() {
        let encrypted = encrypt(b"confidential payload", "a long test password").unwrap();
        assert!(encrypted.starts_with(FORMAT_MAGIC));
        assert_eq!(decrypt(&encrypted, "a long test password").unwrap(), b"confidential payload");
        assert!(decrypt(&encrypted, "incorrect password").is_err());
    }

    #[test]
    fn legacy_encrypted_payload_remains_readable() {
        let password = "legacy password";
        let mut salt = [0u8; SALT_LEN];
        let mut nonce_bytes = [0u8; NONCE_LEN];
        rand::thread_rng().fill(&mut salt);
        rand::thread_rng().fill(&mut nonce_bytes);
        let mut key = [0u8; 32];
        pbkdf2_hmac::<Sha256>(password.as_bytes(), &salt, LEGACY_PBKDF2_ITERATIONS, &mut key);
        let cipher = Aes256Gcm::new(&key.into());
        let ciphertext = cipher
            .encrypt(Nonce::from_slice(&nonce_bytes), b"legacy payload".as_ref())
            .unwrap();
        let mut legacy = Vec::new();
        legacy.extend_from_slice(&salt);
        legacy.extend_from_slice(&nonce_bytes);
        legacy.extend_from_slice(&ciphertext);
        assert_eq!(decrypt(&legacy, password).unwrap(), b"legacy payload");
    }
}