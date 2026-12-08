//! Trusted friends: `friends.json` in the p2pvc home. Backend for the UI's friend list; the network only admits
//! friends (and the user's own devices) to a repository.

use crate::util::{is_id, now_secs, write_atomic};
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

const MAX_NAME: usize = 64;
const MAX_FILE: u64 = 4 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Friend {
    /// Hex Ed25519 public key.
    pub id: String,
    pub name: String,
    /// Seconds since the Unix epoch.
    pub added_at: u64,
    /// The key fingerprint was compared out of band.
    #[serde(default)]
    pub verified: bool,
}

pub struct Friends {
    path: PathBuf,
}

fn clean_name(name: &str) -> String {
    name.chars().filter(|c| !c.is_control()).collect::<String>().trim().chars().take(MAX_NAME).collect()
}

impl Friends {
    pub fn open(home: &Path) -> Friends {
        Friends { path: home.join("friends.json") }
    }

    pub fn list(&self) -> Result<Vec<Friend>> {
        match fs::metadata(&self.path) {
            Ok(md) if md.len() > MAX_FILE => return Err(Error::msg("friends.json is too large")),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        }
        let text = fs::read_to_string(&self.path)?;
        let mut list: Vec<Friend> = serde_json::from_str(&text).map_err(|e| Error::msg(format!("bad friends.json: {e}")))?;
        list.retain(|f| is_id(&f.id));
        Ok(list)
    }

    fn save(&self, list: &[Friend]) -> Result<()> {
        let text = serde_json::to_string_pretty(list).map_err(|e| Error::msg(e.to_string()))?;
        Ok(write_atomic(&self.path, text.as_bytes())?)
    }

    pub fn contains(&self, id: &str) -> bool {
        let id = id.to_ascii_lowercase();
        self.list().is_ok_and(|l| l.iter().any(|f| f.id == id))
    }

    /// Adds a friend, or renames an existing one (keeping `added_at` and `verified`). An empty name becomes the
    /// first 8 characters of the id.
    pub fn add(&self, id: &str, name: &str) -> Result<Friend> {
        if !is_id(id) {
            return Err(Error::msg("a friend id is 64 hex characters (an Ed25519 public key)"));
        }
        let id = id.to_ascii_lowercase();
        let mut list = self.list()?;
        let name = clean_name(name);
        let friend = match list.iter_mut().find(|f| f.id == id) {
            Some(f) => {
                if !name.is_empty() {
                    f.name = name;
                }
                f.clone()
            }
            None => {
                let name = if name.is_empty() { id[..8].to_string() } else { name };
                let f = Friend { id, name, added_at: now_secs(), verified: false };
                list.push(f.clone());
                f
            }
        };
        self.save(&list)?;
        Ok(friend)
    }

    /// Whether a friend was removed.
    pub fn remove(&self, id: &str) -> Result<bool> {
        let id = id.to_ascii_lowercase();
        let mut list = self.list()?;
        let before = list.len();
        list.retain(|f| f.id != id);
        if list.len() == before {
            return Ok(false);
        }
        self.save(&list)?;
        Ok(true)
    }

    pub fn set_verified(&self, id: &str, verified: bool) -> Result<bool> {
        let id = id.to_ascii_lowercase();
        let mut list = self.list()?;
        let Some(f) = list.iter_mut().find(|f| f.id == id) else { return Ok(false) };
        f.verified = verified;
        self.save(&list)?;
        Ok(true)
    }
}

/// Other devices of the same user (`devices.json`, a JSON array of hex ids): admitted like the user themselves.
pub fn own_devices(home: &Path) -> Vec<String> {
    let path = home.join("devices.json");
    if fs::metadata(&path).map_or(true, |m| m.len() > MAX_FILE) {
        return Vec::new();
    }
    fs::read_to_string(path).ok().and_then(|t| serde_json::from_str::<Vec<String>>(&t).ok()).unwrap_or_default().into_iter().map(|s| s.to_ascii_lowercase()).filter(|s| is_id(s)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_list_remove() {
        let dir = tempfile::tempdir().unwrap();
        let f = Friends::open(dir.path());
        assert!(f.list().unwrap().is_empty());
        let id = "ab".repeat(32);
        assert!(f.add("short", "x").is_err());
        let added = f.add(&id.to_uppercase(), "  Ala\n ").unwrap();
        assert_eq!((added.id.as_str(), added.name.as_str(), added.verified), (id.as_str(), "Ala", false));
        assert!(f.contains(&id));
        f.set_verified(&id, true).unwrap();
        // adding again renames but keeps the rest
        let again = f.add(&id, "Ala K.").unwrap();
        assert_eq!((again.name.as_str(), again.verified, again.added_at), ("Ala K.", true, added.added_at));
        assert_eq!(f.list().unwrap().len(), 1);
        assert!(f.remove(&id).unwrap());
        assert!(!f.remove(&id).unwrap());
        assert!(!f.contains(&id));
    }

    #[test]
    fn devices_file_is_optional() {
        let dir = tempfile::tempdir().unwrap();
        assert!(own_devices(dir.path()).is_empty());
        let id = "cd".repeat(32);
        fs::write(dir.path().join("devices.json"), format!("[\"{id}\", \"junk\"]")).unwrap();
        assert_eq!(own_devices(dir.path()), vec![id]);
    }
}
