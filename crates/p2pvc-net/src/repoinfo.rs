//! Repository identity: `.p2pvcrepo.toml` in the repository root. It is an ordinary versioned file, so the id and
//! the member list reach every clone. Roles are stored now and enforced later (stage 5); the network layer
//! already admits only listed members.

use crate::util::{hex, is_id, unhex32, write_atomic};
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

pub const REPO_FILE: &str = ".p2pvcrepo.toml";
const FORMAT_VERSION: u32 = 1;
const MAX_FILE: u64 = 1024 * 1024;
pub const MAX_MEMBERS: usize = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Owner,
    Write,
    Read,
}

impl Role {
    pub fn parse(s: &str) -> Result<Role> {
        match s.to_ascii_lowercase().as_str() {
            "owner" => Ok(Role::Owner),
            "write" => Ok(Role::Write),
            "read" => Ok(Role::Read),
            _ => Err(Error::msg("role must be owner, write or read")),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Role::Owner => "owner",
            Role::Write => "write",
            Role::Read => "read",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    /// Hex Ed25519 public key.
    pub id: String,
    pub role: Role,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoInfo {
    pub version: u32,
    /// 32 random bytes in hex; the sync topic is derived from it.
    pub repo_id: String,
    #[serde(default)]
    pub members: Vec<Member>,
}

impl RepoInfo {
    /// A new repository identity; the creator is the owner.
    pub fn create(owner: &str) -> Result<RepoInfo> {
        let mut id = [0u8; 32];
        getrandom::getrandom(&mut id).map_err(|e| Error::msg(format!("no random source: {e}")))?;
        let info = RepoInfo { version: FORMAT_VERSION, repo_id: hex(&id), members: vec![Member { id: owner.to_ascii_lowercase(), role: Role::Owner }] };
        info.validate()?;
        Ok(info)
    }

    fn validate(&self) -> Result<()> {
        if self.version == 0 || self.version > FORMAT_VERSION {
            return Err(Error::msg(format!("unsupported {REPO_FILE} version {}", self.version)));
        }
        if !is_id(&self.repo_id) {
            return Err(Error::msg(format!("bad repo_id in {REPO_FILE}")));
        }
        if self.members.len() > MAX_MEMBERS || self.members.iter().any(|m| !is_id(&m.id)) {
            return Err(Error::msg(format!("bad member list in {REPO_FILE}")));
        }
        Ok(())
    }

    pub fn repo_id_bytes(&self) -> [u8; 32] {
        unhex32(&self.repo_id).expect("validated")
    }

    /// Parses and validates the text of a `.p2pvcrepo.toml` (for example read from a commit).
    pub fn parse(text: &str) -> Result<RepoInfo> {
        let info: RepoInfo = toml::from_str(text).map_err(|e| Error::msg(format!("{REPO_FILE}: {e}")))?;
        info.validate()?;
        Ok(info)
    }

    /// Reads the file from the repository root; `None` when it does not exist.
    pub fn load(root: &Path) -> Result<Option<RepoInfo>> {
        let path = root.join(REPO_FILE);
        match fs::metadata(&path) {
            Ok(md) if md.len() > MAX_FILE => return Err(Error::msg(format!("{REPO_FILE} is too large"))),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        }
        RepoInfo::parse(&fs::read_to_string(&path)?).map(Some)
    }

    pub fn save(&self, root: &Path) -> Result<()> {
        self.validate()?;
        let text = toml::to_string_pretty(self).map_err(|e| Error::msg(e.to_string()))?;
        Ok(write_atomic(&root.join(REPO_FILE), text.as_bytes())?)
    }

    /// The identity of the repository in `root`, created (with `owner` as the only member) when missing.
    pub fn ensure(root: &Path, owner: &str) -> Result<RepoInfo> {
        match RepoInfo::load(root)? {
            Some(info) => Ok(info),
            None => {
                let info = RepoInfo::create(owner)?;
                info.save(root)?;
                Ok(info)
            }
        }
    }

    pub fn role_of(&self, id: &str) -> Option<Role> {
        let id = id.to_ascii_lowercase();
        self.members.iter().find(|m| m.id == id).map(|m| m.role)
    }

    /// Adds a member or changes the role of an existing one.
    pub fn set_member(&mut self, id: &str, role: Role) -> Result<()> {
        if !is_id(id) {
            return Err(Error::msg("a member id is 64 hex characters (an Ed25519 public key)"));
        }
        let id = id.to_ascii_lowercase();
        match self.members.iter_mut().find(|m| m.id == id) {
            Some(m) => m.role = role,
            None => self.members.push(Member { id, role }),
        }
        self.validate()
    }

    /// Whether a member was removed. The last owner cannot be removed.
    pub fn remove_member(&mut self, id: &str) -> Result<bool> {
        let id = id.to_ascii_lowercase();
        let Some(at) = self.members.iter().position(|m| m.id == id) else { return Ok(false) };
        if self.members[at].role == Role::Owner && self.members.iter().filter(|m| m.role == Role::Owner).count() == 1 {
            return Err(Error::msg("cannot remove the last owner"));
        }
        self.members.remove(at);
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_save_load_members() {
        let dir = tempfile::tempdir().unwrap();
        let owner = "11".repeat(32);
        let mut info = RepoInfo::ensure(dir.path(), &owner).unwrap();
        assert_eq!(info.role_of(&owner), Some(Role::Owner));
        assert_eq!(RepoInfo::ensure(dir.path(), "22".repeat(32).as_str()).unwrap(), info, "ensure keeps the existing identity");
        let friend = "33".repeat(32);
        info.set_member(&friend, Role::Write).unwrap();
        info.set_member(&friend, Role::Read).unwrap();
        info.save(dir.path()).unwrap();
        let loaded = RepoInfo::load(dir.path()).unwrap().unwrap();
        assert_eq!(loaded, info);
        assert_eq!(loaded.members.len(), 2);
        assert_eq!(loaded.role_of(&friend), Some(Role::Read));
        assert_eq!(loaded.role_of(&"44".repeat(32)), None);
        assert!(info.remove_member(&owner).is_err());
        assert!(info.remove_member(&friend).unwrap());
        assert!(info.set_member("nope", Role::Read).is_err());
        let text = fs::read_to_string(dir.path().join(REPO_FILE)).unwrap();
        assert!(text.contains("version = 1") && text.contains("role = \"owner\""));
    }

    #[test]
    fn rejects_bad_files() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join(REPO_FILE);
        fs::write(&p, "version = 2\nrepo_id = \"00\"\n").unwrap();
        assert!(RepoInfo::load(dir.path()).is_err());
        fs::write(&p, format!("version = 1\nrepo_id = \"{}\"\n[[members]]\nid = \"x\"\nrole = \"read\"\n", "aa".repeat(32))).unwrap();
        assert!(RepoInfo::load(dir.path()).is_err());
        fs::write(&p, "not toml {{").unwrap();
        assert!(RepoInfo::load(dir.path()).is_err());
    }
}
