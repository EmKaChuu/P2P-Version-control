//! Who may connect to a repository: repository members that are also friends (or the user's other devices).
//! The member list and the friend list are re-read at every connection, so edits apply to a running node.

use crate::friends::{own_devices, Friends};
use crate::repoinfo::RepoInfo;
use crate::session::{Admit, Provider};
use p2pvc_chunkstore::ChunkId;
use p2pvc_vcs::Repo;
use std::path::PathBuf;
use std::sync::Arc;

/// Topic of a repository on the DHT: `BLAKE3("p2pvc/repo/v1" || repo_id)`.
pub fn repo_topic(repo_id: &[u8; 32]) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(b"p2pvc/repo/v1");
    h.update(repo_id);
    *h.finalize().as_bytes()
}

pub struct RepoPolicy {
    /// Repository working folder (holds `.p2pvcrepo.toml`); `None` while cloning, when the member list is not known.
    pub root: Option<PathBuf>,
    /// The user's p2pvc home (`friends.json`, `devices.json`).
    pub home: PathBuf,
    /// Our own id.
    pub own_id: String,
    /// Peers trusted for this repository without being friends (the inviter of an invite code).
    pub pinned: Vec<String>,
}

impl Admit for RepoPolicy {
    fn admit(&self, peer_id: &str) -> Result<(), String> {
        let id = peer_id.to_ascii_lowercase();
        // Another device of the same user is the user.
        if id == self.own_id || own_devices(&self.home).contains(&id) {
            return Ok(());
        }
        if let Some(root) = &self.root {
            let info = RepoInfo::load(root).map_err(|e| e.to_string())?.ok_or("the repository has no member list")?;
            if info.role_of(&id).is_none() {
                return Err("not a member of this repository".into());
            }
        }
        if self.pinned.contains(&id) || Friends::open(&self.home).contains(&id) {
            Ok(())
        } else {
            Err("not a friend".into())
        }
    }
}

/// Serves a repository folder.
pub struct RepoProvider {
    pub repo: Arc<Repo>,
}

impl Provider for RepoProvider {
    fn refs(&self) -> Vec<(String, ChunkId)> {
        self.repo.branch_tips().unwrap_or_default()
    }

    fn has(&self, id: &ChunkId) -> bool {
        self.repo.has_object(id)
    }

    fn get(&self, id: &ChunkId) -> Option<Vec<u8>> {
        self.repo.read_object(id).ok()
    }

    fn lock_list(&self) -> Vec<p2pvc_vcs::LockRecord> {
        self.repo.locks().unwrap_or_default()
    }

    fn on_lock_event(&self, repo_id: &[u8; 32], _from: &str, event: crate::proto::LockEvent) {
        for why in crate::locks::apply(&self.repo, repo_id, &event) {
            if std::env::var_os("P2PVC_DEBUG").is_some() {
                eprintln!("lock refused: {why}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repoinfo::Role;

    #[test]
    fn topic_is_stable_and_domain_separated() {
        let t = repo_topic(&[1; 32]);
        assert_eq!(t, repo_topic(&[1; 32]));
        assert_ne!(t, repo_topic(&[2; 32]));
        assert_ne!(t, *blake3::hash(&[1; 32]).as_bytes());
    }

    #[test]
    fn members_who_are_friends_are_admitted() {
        let home = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        let (own, member, friend_only, stranger) = ("00".repeat(32), "11".repeat(32), "22".repeat(32), "33".repeat(32));
        let mut info = RepoInfo::create(&own).unwrap();
        info.set_member(&member, Role::Write).unwrap();
        info.save(root.path()).unwrap();
        let friends = Friends::open(home.path());
        friends.add(&member, "m").unwrap();
        friends.add(&friend_only, "f").unwrap();
        let policy = RepoPolicy { root: Some(root.path().to_path_buf()), home: home.path().to_path_buf(), own_id: own.clone(), pinned: vec![] };
        assert!(policy.admit(&member).is_ok());
        assert!(policy.admit(&friend_only).unwrap_err().contains("member"));
        assert!(policy.admit(&stranger).unwrap_err().contains("member"));
        // a member who is not a friend is refused too
        let mut info = RepoInfo::load(root.path()).unwrap().unwrap();
        info.set_member(&stranger, Role::Read).unwrap();
        info.save(root.path()).unwrap();
        assert!(policy.admit(&stranger).unwrap_err().contains("friend"));
        // the same user's other device needs neither
        std::fs::write(home.path().join("devices.json"), format!("[\"{stranger}\"]")).unwrap();
        assert!(policy.admit(&stranger).is_ok());
        // while cloning, only friends and the pinned inviter are admitted
        let cloning = RepoPolicy { root: None, home: home.path().to_path_buf(), own_id: own, pinned: vec!["44".repeat(32)] };
        assert!(cloning.admit(&friend_only).is_ok());
        assert!(cloning.admit(&"44".repeat(32)).is_ok());
        assert!(cloning.admit(&"55".repeat(32)).is_err());
    }
}
