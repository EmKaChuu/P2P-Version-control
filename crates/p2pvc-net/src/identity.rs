//! Device/user identity: an Ed25519 key. The public id is the hex of the public key.
//!
//! The private key lives in the OS key store (`keyring`, as in Funicular's disk storage). When no key store is
//! usable, or when a data directory is given explicitly (tests, `P2PVC_HOME`), it is a hex seed in
//! `<home>/identity.key` (owner-only on Unix).

use crate::util::{hex, unhex, unhex32, write_atomic};
use crate::{Error, Result};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use std::fs;
use std::path::{Path, PathBuf};

#[cfg(any(windows, target_os = "macos"))]
const KEYRING_SERVICE: &str = "P2PVC identity";
#[cfg(any(windows, target_os = "macos"))]
const KEYRING_USER: &str = "device-ed25519";
const KEY_FILE: &str = "identity.key";

/// The user's p2pvc home: `P2PVC_HOME`, else `%APPDATA%\p2pvc` / `$XDG_CONFIG_HOME/p2pvc` / `~/.config/p2pvc`.
pub fn home_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("P2PVC_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir);
    }
    let base = std::env::var_os("APPDATA")
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME"))
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("p2pvc")
}

/// Where the private key is kept.
#[derive(Clone, Debug)]
pub enum KeyStore {
    /// A file `identity.key` in this folder.
    File(PathBuf),
    /// The OS key store; `fallback` is used (read and written) when it fails or does not exist on this OS.
    Keyring { fallback: PathBuf },
}

impl KeyStore {
    /// The store for `home`: a file when `home` was chosen explicitly through `P2PVC_HOME`, the OS key store otherwise.
    pub fn for_home(home: &Path) -> KeyStore {
        if std::env::var_os("P2PVC_HOME").is_some_and(|v| !v.is_empty()) {
            KeyStore::File(home.to_path_buf())
        } else {
            KeyStore::Keyring { fallback: home.to_path_buf() }
        }
    }
}

#[derive(Clone)]
pub struct Identity {
    key: SigningKey,
}

/// `abcd-ef01-2345-6789`: a short readable fingerprint of a public id (4 groups of 4 hex characters), for
/// comparing keys by eye. It is derived with BLAKE3, so it is not a prefix of the id.
pub fn fingerprint(id_hex: &str) -> String {
    let source = unhex(id_hex).unwrap_or_else(|| id_hex.as_bytes().to_vec());
    let digest = blake3::hash(&source);
    let h = hex(&digest.as_bytes()[..8]);
    format!("{}-{}-{}-{}", &h[0..4], &h[4..8], &h[8..12], &h[12..16])
}

/// First 12 hex characters of an id: names remote-tracking refs and labels peers.
pub fn short_id(id_hex: &str) -> String {
    id_hex.chars().take(12).collect()
}

/// Verifies a hex Ed25519 signature by the public id `id_hex` (strict: no malleable signatures).
pub fn verify(id_hex: &str, message: &[u8], sig_hex: &str) -> bool {
    let Some(key) = unhex32(id_hex).and_then(|k| VerifyingKey::from_bytes(&k).ok()) else { return false };
    let Some(sig) = unhex(sig_hex).and_then(|s| <[u8; 64]>::try_from(s).ok()) else { return false };
    key.verify_strict(message, &Signature::from_bytes(&sig)).is_ok()
}

impl Identity {
    pub fn generate() -> Result<Identity> {
        let mut seed = [0u8; 32];
        getrandom::getrandom(&mut seed).map_err(|e| Error::msg(format!("no random source: {e}")))?;
        Ok(Identity::from_seed(seed))
    }

    pub fn from_seed(seed: [u8; 32]) -> Identity {
        Identity { key: SigningKey::from_bytes(&seed) }
    }

    /// Public id: hex of the public key.
    pub fn id(&self) -> String {
        hex(self.key.verifying_key().as_bytes())
    }

    pub fn id_bytes(&self) -> [u8; 32] {
        self.key.verifying_key().to_bytes()
    }

    pub fn fingerprint(&self) -> String {
        fingerprint(&self.id())
    }

    /// Hex Ed25519 signature of `message`.
    pub fn sign(&self, message: &[u8]) -> String {
        hex(&self.key.sign(message).to_bytes())
    }

    /// Loads the key from `store`, creating and saving a new one on first use.
    pub fn load_or_create(store: &KeyStore) -> Result<Identity> {
        match store {
            KeyStore::File(dir) => load_or_create_file(dir),
            KeyStore::Keyring { fallback } => {
                #[cfg(any(windows, target_os = "macos"))]
                if let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER) {
                    if let Ok(secret) = entry.get_password() {
                        if let Some(seed) = unhex32(secret.trim()) {
                            return Ok(Identity::from_seed(seed));
                        }
                    }
                    // Nothing in the key store yet: prefer an existing fallback file over a new key.
                    let id = match read_file(fallback)? {
                        Some(id) => id,
                        None => Identity::generate()?,
                    };
                    if entry.set_password(&hex(&id.key.to_bytes())).is_ok() {
                        return Ok(id);
                    }
                    save_file(fallback, &id)?;
                    return Ok(id);
                }
                load_or_create_file(fallback)
            }
        }
    }

    /// The identity of this device in its default home (see [`home_dir`]).
    pub fn open_default() -> Result<Identity> {
        let home = home_dir();
        Identity::load_or_create(&KeyStore::for_home(&home))
    }
}

fn read_file(dir: &Path) -> Result<Option<Identity>> {
    match fs::read_to_string(dir.join(KEY_FILE)) {
        Ok(s) => unhex32(s.trim()).map(|seed| Some(Identity::from_seed(seed))).ok_or_else(|| Error::msg(format!("corrupt key file: {}", dir.join(KEY_FILE).display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn save_file(dir: &Path, id: &Identity) -> Result<()> {
    let path = dir.join(KEY_FILE);
    write_atomic(&path, format!("{}\n", hex(&id.key.to_bytes())).as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

fn load_or_create_file(dir: &Path) -> Result<Identity> {
    if let Some(id) = read_file(dir)? {
        return Ok(id);
    }
    let id = Identity::generate()?;
    save_file(dir, &id)?;
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_store_is_stable_and_signs() {
        let dir = tempfile::tempdir().unwrap();
        let store = KeyStore::File(dir.path().to_path_buf());
        let a = Identity::load_or_create(&store).unwrap();
        let b = Identity::load_or_create(&store).unwrap();
        assert_eq!(a.id(), b.id());
        assert_eq!(a.id().len(), 64);
        let sig = a.sign(b"hello");
        assert!(verify(&a.id(), b"hello", &sig));
        assert!(!verify(&a.id(), b"hellp", &sig));
        assert!(!verify(&Identity::generate().unwrap().id(), b"hello", &sig));
        assert!(!verify("nothex", b"hello", &sig));
    }

    #[test]
    fn fingerprint_shape() {
        let f = Identity::from_seed([7; 32]).fingerprint();
        let groups: Vec<&str> = f.split('-').collect();
        assert_eq!(groups.len(), 4);
        assert!(groups.iter().all(|g| g.len() == 4 && g.bytes().all(|b| b.is_ascii_hexdigit())));
        assert_eq!(short_id(&"ab".repeat(32)).len(), 12);
    }
}
