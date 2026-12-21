use crate::error::{FinanceError, Result};
use argon2::Argon2;
use chacha20poly1305::{
    aead::{Aead, KeyInit},
    ChaCha20Poly1305, Nonce,
};
use rand::RngCore;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

const KEYRING_SERVICE: &str = "ca.tally.Tally";
const LEGACY_KEYRING_SERVICE: &str = "ca.localfinance.LocalFinanceManager";
const KEYRING_ACCOUNT: &str = "master-vault-key";
const ARCHIVE_MAGIC: &[u8; 8] = b"LFMENC01";
const NONCE_LEN: usize = 12;
const SALT_LEN: usize = 16;

/// 256-bit master encryption key, zeroized automatically on drop.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct MasterKey {
    bytes: [u8; 32],
}

impl MasterKey {
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self { bytes }
    }

    pub fn generate() -> Self {
        let mut bytes = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut bytes);
        Self { bytes }
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.bytes
    }

    /// Hex-encoded key suitable for SQLCipher `PRAGMA key = "x'...'";`.
    pub fn to_hex(&self) -> String {
        hex::encode(self.bytes)
    }

    pub fn from_hex(s: &str) -> Result<Self> {
        let decoded = Zeroizing::new(
            hex::decode(s.trim())
                .map_err(|e| FinanceError::Crypto(format!("Invalid hex key: {}", e)))?,
        );
        if decoded.len() != 32 {
            return Err(FinanceError::Crypto(format!(
                "Expected 32-byte key, got {} bytes",
                decoded.len()
            )));
        }
        let mut bytes = [0u8; 32];
        bytes.copy_from_slice(&decoded);
        Ok(Self { bytes })
    }

    /// Derive a 256-bit key from a user passphrase and 16-byte salt using Argon2id.
    pub fn derive_from_passphrase(passphrase: &str, salt: &[u8; SALT_LEN]) -> Result<Self> {
        let mut out = [0u8; 32];
        Argon2::default()
            .hash_password_into(passphrase.as_bytes(), salt, &mut out)
            .map_err(|e| FinanceError::Crypto(format!("Argon2 derivation failed: {}", e)))?;
        Ok(Self { bytes: out })
    }

    /// Retrieve or create the master key in the OS keychain (`keyring`).
    /// If no entry exists under the `Tally` service yet, transparently checks the legacy
    /// `LocalFinanceManager` keychain entry and migrates it into `Tally` so existing encrypted
    /// archives remain 100% decryptable.
    /// Falls back to a local keyfile inside `fallback_dir` only if the OS keychain is unavailable
    /// (for example in headless CI environments).
    pub fn load_or_create_from_keychain(fallback_dir: Option<&Path>) -> Result<(Self, KeySource)> {
        if let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT) {
            match entry.get_password() {
                Ok(secret) => {
                    let secret = Zeroizing::new(secret);
                    if let Ok(key) = Self::from_hex(&secret) {
                        return Ok((key, KeySource::OsKeychain));
                    }
                }
                Err(keyring::Error::NoEntry) => {
                    // Check legacy LocalFinanceManager keychain entry first to preserve zero-data-loss
                    // access to previously encrypted statement archives.
                    if let Ok(legacy_entry) =
                        keyring::Entry::new(LEGACY_KEYRING_SERVICE, KEYRING_ACCOUNT)
                    {
                        if let Ok(legacy_secret) = legacy_entry.get_password() {
                            let legacy_secret = Zeroizing::new(legacy_secret);
                            if let Ok(legacy_key) = Self::from_hex(&legacy_secret) {
                                // Best-effort migration into the new Tally service entry.
                                let _ = entry.set_password(&Zeroizing::new(legacy_key.to_hex()));
                                return Ok((legacy_key, KeySource::OsKeychain));
                            }
                        }
                    }

                    let key = Self::generate();
                    if entry.set_password(&Zeroizing::new(key.to_hex())).is_ok() {
                        return Ok((key, KeySource::OsKeychain));
                    }
                }
                Err(_) => {}
            }
        }

        // Fallback for headless / CI environments where no OS keyring daemon is running.
        if let Some(dir) = fallback_dir {
            let keyfile = dir.join(".vault.key");
            if !keyfile.exists() {
                fs::create_dir_all(dir)?;
                let key = Self::generate();
                match create_private_file(&keyfile) {
                    Ok(mut file) => {
                        use std::io::Write;
                        let hex = Zeroizing::new(key.to_hex());
                        if let Err(e) = file.write_all(hex.as_bytes()).and_then(|_| file.sync_all())
                        {
                            drop(file);
                            let _ = fs::remove_file(&keyfile);
                            return Err(e.into());
                        }
                        return Ok((key, KeySource::LocalKeyfile));
                    }
                    // Another process created it first; use theirs so both agree on one key.
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(e.into()),
                }
            }
            let raw = Zeroizing::new(fs::read_to_string(&keyfile)?);
            return Ok((Self::from_hex(&raw)?, KeySource::LocalKeyfile));
        }

        Ok((Self::generate(), KeySource::Ephemeral))
    }
}

/// Create a new file that fails if it already exists and is readable only by the owner on Unix.
fn create_private_file(path: &Path) -> std::io::Result<fs::File> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeySource {
    OsKeychain,
    Passphrase,
    LocalKeyfile,
    Ephemeral,
}

impl std::fmt::Display for KeySource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            KeySource::OsKeychain => write!(f, "OS Keychain"),
            KeySource::Passphrase => write!(f, "User Passphrase (Argon2id)"),
            KeySource::LocalKeyfile => write!(f, "Local Keyfile (fallback)"),
            KeySource::Ephemeral => write!(f, "Ephemeral"),
        }
    }
}

/// Compute lowercase SHA-256 hex digest of bytes.
pub fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex::encode(hasher.finalize())
}

/// Encrypt bytes with ChaCha20-Poly1305 into a self-describing authenticated blob:
/// `[8-byte MAGIC][12-byte random nonce][ciphertext + 16-byte Poly1305 tag]`.
pub fn encrypt_bytes(key: &MasterKey, plaintext: &[u8]) -> Result<Vec<u8>> {
    let cipher = ChaCha20Poly1305::new(key.as_bytes().into());
    let mut nonce_bytes = [0u8; NONCE_LEN];
    rand::thread_rng().fill_bytes(&mut nonce_bytes);
    let nonce = Nonce::from_slice(&nonce_bytes);
    let ciphertext = cipher
        .encrypt(nonce, plaintext)
        .map_err(|e| FinanceError::Crypto(format!("Encryption failed: {}", e)))?;

    let mut out = Vec::with_capacity(ARCHIVE_MAGIC.len() + NONCE_LEN + ciphertext.len());
    out.extend_from_slice(ARCHIVE_MAGIC);
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// Decrypt an authenticated blob created by `encrypt_bytes`.
pub fn decrypt_bytes(key: &MasterKey, blob: &[u8]) -> Result<Vec<u8>> {
    if blob.len() < ARCHIVE_MAGIC.len() + NONCE_LEN + 16 {
        return Err(FinanceError::Crypto("Encrypted payload too short".into()));
    }
    if &blob[..ARCHIVE_MAGIC.len()] != ARCHIVE_MAGIC {
        return Err(FinanceError::Crypto(
            "Invalid encrypted file header magic".into(),
        ));
    }
    let nonce_start = ARCHIVE_MAGIC.len();
    let ct_start = nonce_start + NONCE_LEN;
    let nonce = Nonce::from_slice(&blob[nonce_start..ct_start]);
    let cipher = ChaCha20Poly1305::new(key.as_bytes().into());
    cipher
        .decrypt(nonce, &blob[ct_start..])
        .map_err(|_| FinanceError::Crypto("Decryption failed (wrong key or tampered file)".into()))
}

/// Encrypt bytes with a user-supplied passphrase (salt stored in header).
/// Format: `[8-byte "LFMPWD01"][16-byte salt][12-byte nonce][ciphertext+tag]`.
const PASS_MAGIC: &[u8; 8] = b"LFMPWD01";

pub fn encrypt_with_passphrase(passphrase: &str, plaintext: &[u8]) -> Result<Vec<u8>> {
    let mut salt = [0u8; SALT_LEN];
    rand::thread_rng().fill_bytes(&mut salt);
    let key = MasterKey::derive_from_passphrase(passphrase, &salt)?;
    let cipher = ChaCha20Poly1305::new(key.as_bytes().into());
    let mut nonce_bytes = [0u8; NONCE_LEN];
    rand::thread_rng().fill_bytes(&mut nonce_bytes);
    let nonce = Nonce::from_slice(&nonce_bytes);
    let ciphertext = cipher
        .encrypt(nonce, plaintext)
        .map_err(|e| FinanceError::Crypto(format!("Passphrase encryption failed: {}", e)))?;

    let mut out = Vec::with_capacity(PASS_MAGIC.len() + SALT_LEN + NONCE_LEN + ciphertext.len());
    out.extend_from_slice(PASS_MAGIC);
    out.extend_from_slice(&salt);
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

pub fn decrypt_with_passphrase(passphrase: &str, blob: &[u8]) -> Result<Vec<u8>> {
    if blob.len() < PASS_MAGIC.len() + SALT_LEN + NONCE_LEN + 16 {
        return Err(FinanceError::Crypto("Encrypted backup too short".into()));
    }
    if &blob[..PASS_MAGIC.len()] != PASS_MAGIC {
        return Err(FinanceError::Crypto(
            "Invalid passphrase-encrypted backup header".into(),
        ));
    }
    let mut salt = [0u8; SALT_LEN];
    salt.copy_from_slice(&blob[PASS_MAGIC.len()..PASS_MAGIC.len() + SALT_LEN]);
    let nonce_start = PASS_MAGIC.len() + SALT_LEN;
    let ct_start = nonce_start + NONCE_LEN;
    let key = MasterKey::derive_from_passphrase(passphrase, &salt)?;
    let cipher = ChaCha20Poly1305::new(key.as_bytes().into());
    let nonce = Nonce::from_slice(&blob[nonce_start..ct_start]);
    cipher.decrypt(nonce, &blob[ct_start..]).map_err(|_| {
        FinanceError::Crypto("Decryption failed (wrong passphrase or corrupted backup)".into())
    })
}

/// Encrypt and archive a source statement file under `archive_dir/<sha256>.enc`.
pub fn archive_source_file(
    archive_dir: &Path,
    key: &MasterKey,
    file_sha256: &str,
    raw_bytes: &[u8],
) -> Result<std::path::PathBuf> {
    fs::create_dir_all(archive_dir)?;
    let target = archive_dir.join(format!("{}.enc", file_sha256));
    // Keep an existing archive only if it is intact and readable with the current key; a
    // truncated write or a copy sealed under another key would otherwise never be repaired.
    let intact = read_archived_file(&target, key).is_ok_and(|existing| existing == raw_bytes);
    if !intact {
        let encrypted = encrypt_bytes(key, raw_bytes)?;
        write_atomic(&target, &encrypted)?;
    }
    Ok(target)
}

/// Write `bytes` to a sibling temp file and rename it over `path`, so readers never see a
/// partially written file.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut tmp_name = path.as_os_str().to_os_string();
    tmp_name.push(format!(".{}.tmp", uuid::Uuid::new_v4().simple()));
    let tmp = std::path::PathBuf::from(tmp_name);
    let written = fs::write(&tmp, bytes).and_then(|_| fs::rename(&tmp, path));
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    Ok(written?)
}

/// Decrypt an archived source statement back to bytes.
pub fn read_archived_file(archived_path: &Path, key: &MasterKey) -> Result<Vec<u8>> {
    let blob = fs::read(archived_path)?;
    decrypt_bytes(key, &blob)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_key_encryption_and_tamper_detection() {
        let key = MasterKey::generate();
        let msg = b"RBC Savings Statement secret payload 12345";
        let enc = encrypt_bytes(&key, msg).unwrap();
        assert_ne!(&enc, msg);
        let dec = decrypt_bytes(&key, &enc).unwrap();
        assert_eq!(dec, msg);

        // Tamper with ciphertext
        let mut tampered = enc.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0xFF;
        assert!(decrypt_bytes(&key, &tampered).is_err());

        // Wrong key
        let wrong_key = MasterKey::generate();
        assert!(decrypt_bytes(&wrong_key, &enc).is_err());
    }

    #[test]
    fn roundtrip_passphrase_backup_encryption() {
        let payload = b"SQLite format 3\0test database contents";
        let enc = encrypt_with_passphrase("correct horse battery staple", payload).unwrap();
        assert_eq!(&enc[..8], b"LFMPWD01");
        let dec = decrypt_with_passphrase("correct horse battery staple", &enc).unwrap();
        assert_eq!(dec, payload);
        assert!(decrypt_with_passphrase("wrong passphrase", &enc).is_err());
    }

    #[test]
    fn legacy_archive_magic_and_keyring_services_preserved() {
        let key = MasterKey::generate();
        let enc = encrypt_bytes(&key, b"legacy compatibility check").unwrap();
        assert_eq!(&enc[..8], b"LFMENC01");
        assert_eq!(KEYRING_SERVICE, "ca.tally.Tally");
        assert_eq!(
            LEGACY_KEYRING_SERVICE,
            "ca.localfinance.LocalFinanceManager"
        );
    }

    #[test]
    fn archive_repairs_truncated_or_foreign_key_copies() {
        let tmp = tempfile::tempdir().unwrap();
        let key = MasterKey::generate();
        let raw = b"synthetic statement bytes";
        let sha = sha256_hex(raw);
        let target = tmp.path().join(format!("{}.enc", sha));

        std::fs::write(&target, &encrypt_bytes(&key, raw).unwrap()[..20]).unwrap();
        archive_source_file(tmp.path(), &key, &sha, raw).unwrap();
        assert_eq!(read_archived_file(&target, &key).unwrap(), raw);

        std::fs::write(&target, encrypt_bytes(&MasterKey::generate(), raw).unwrap()).unwrap();
        archive_source_file(tmp.path(), &key, &sha, raw).unwrap();
        assert_eq!(read_archived_file(&target, &key).unwrap(), raw);

        let sealed = std::fs::read(&target).unwrap();
        archive_source_file(tmp.path(), &key, &sha, raw).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), sealed);
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1);
    }
}
