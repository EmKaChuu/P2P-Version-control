//! Signed file locks on top of the repository's lock table (`.p2pvc/locks.json`, see `p2pvc_vcs::LockRecord`).
//!
//! A lock record is signed by its owner, so any peer may relay it. A receiver accepts a record when the signature
//! is valid and the owner has the write (or owner) role in the member list. Conflicting records for one path are
//! resolved first-seen: a stored lock is never replaced by another owner's record, whatever its (signer-chosen)
//! timestamp; records older than a week are refused when they would take a free path. Two competing records
//! arriving in one `LockList` settle on the smaller signature hash. A lock is released by its owner, or broken by an
//! owner of the repository (`unlock --force`).

use crate::identity::{verify, Identity};
use crate::proto::{lock_payload, unlock_payload, LockEvent, Unlock};
use crate::repoinfo::{RepoInfo, Role};
use crate::util::{is_id, now_secs};
use crate::{Error, Result};
use p2pvc_shared::rel_path::sanitize_rel_path;
use p2pvc_vcs::{LockRecord, Repo};

/// Records dated further than this into the future are refused (a bogus clock would win every conflict).
const MAX_FUTURE_SECS: u64 = 24 * 3600;

/// Records older than this are refused when they would become the lock of a path nobody holds yet.
const MAX_AGE_SECS: u64 = 7 * 24 * 3600;

/// Deterministic tie-break for simultaneous first arrival: hash of the signature (not chosen freely by the signer).
fn tie_key(rec: &LockRecord) -> [u8; 32] {
    *blake3::hash(rec.sig.as_bytes()).as_bytes()
}

fn valid_path(p: &str) -> bool {
    sanitize_rel_path(p).is_some_and(|(n, _)| n == p)
}

fn can_write(info: &RepoInfo, id: &str) -> bool {
    matches!(info.role_of(id), Some(Role::Write | Role::Owner))
}

/// A new lock record for `path`, signed by `identity` (not stored anywhere yet).
pub fn sign_lock(identity: &Identity, repo_id: &[u8; 32], path: &str, time: u64) -> LockRecord {
    let owner = identity.id();
    let sig = identity.sign(&lock_payload(repo_id, path, &owner, time));
    LockRecord { path: path.to_string(), owner, time, sig }
}

pub fn sign_unlock(identity: &Identity, repo_id: &[u8; 32], lock: &LockRecord, time: u64) -> Unlock {
    let by = identity.id();
    let sig = identity.sign(&unlock_payload(repo_id, &lock.path, &lock.owner, &by, time));
    Unlock { path: lock.path.clone(), owner: lock.owner.clone(), by, time, sig }
}

/// Checks a lock record received from the network.
pub fn verify_lock(repo_id: &[u8; 32], rec: &LockRecord, info: &RepoInfo) -> std::result::Result<(), String> {
    if !valid_path(&rec.path) {
        return Err("lock for an unsafe path".into());
    }
    if !is_id(&rec.owner) || !verify(&rec.owner, &lock_payload(repo_id, &rec.path, &rec.owner, rec.time), &rec.sig) {
        return Err("invalid lock signature".into());
    }
    if rec.time > now_secs() + MAX_FUTURE_SECS {
        return Err("lock dated in the future".into());
    }
    if !can_write(info, &rec.owner) {
        return Err("lock owner has no write access".into());
    }
    Ok(())
}

/// Checks an unlock received from the network: signed by the holder, or by an owner of the repository.
pub fn verify_unlock(repo_id: &[u8; 32], un: &Unlock, info: &RepoInfo) -> std::result::Result<(), String> {
    if !valid_path(&un.path) || !is_id(&un.owner) || !is_id(&un.by) {
        return Err("malformed unlock".into());
    }
    if !verify(&un.by, &unlock_payload(repo_id, &un.path, &un.owner, &un.by, un.time), &un.sig) {
        return Err("invalid unlock signature".into());
    }
    if un.by != un.owner && info.role_of(&un.by) != Some(Role::Owner) {
        return Err("only the holder or an owner may release a lock".into());
    }
    Ok(())
}

/// Applies lock traffic from the network to the repository. Returns what was refused (for logs); a refused record
/// never changes anything.
pub fn apply(repo: &Repo, repo_id: &[u8; 32], event: &LockEvent) -> Vec<String> {
    let Ok(Some(info)) = RepoInfo::load(repo.root()) else { return vec!["no member list".into()] };
    let me = repo.identity();
    let mut refused = Vec::new();
    let mut take = |rec: &LockRecord, from_list: bool| {
        if let Err(why) = verify_lock(repo_id, rec, &info) {
            refused.push(format!("{}: {why}", rec.path));
            return;
        }
        // First seen wins: an existing lock is never replaced (see `Repo::put_lock`), so a record only needs the
        // age check when it would become the lock of a free path.
        if repo.lock_for(&rec.path).ok().flatten().is_none() && rec.time.saturating_add(MAX_AGE_SECS) < now_secs() {
            refused.push(format!("{}: lock record is too old", rec.path));
            return;
        }
        // A peer's stale table must not resurrect a lock I released: my own locks come from me.
        if from_list && me.as_deref() == Some(rec.owner.as_str()) && repo.lock_for(&rec.path).ok().flatten().is_none_or(|l| l.owner != rec.owner) {
            return;
        }
        if let Err(e) = repo.put_lock(rec) {
            refused.push(format!("{}: {e}", rec.path));
        }
    };
    match event {
        LockEvent::Lock(rec) => take(rec, false),
        LockEvent::List(list) => {
            // Conflicting records of one path in the same list: the stored lock wins (put_lock), else the smaller
            // signature hash, so every peer settles on the same record whatever the order in the list.
            let mut sorted: Vec<&LockRecord> = list.iter().collect();
            sorted.sort_by_cached_key(|r| (r.path.clone(), tie_key(r)));
            sorted.into_iter().for_each(|rec| take(rec, true));
        }
        LockEvent::Unlock(un) => {
            if let Err(why) = verify_unlock(repo_id, un, &info) {
                refused.push(format!("{}: {why}", un.path));
            } else if repo.lock_for(&un.path).ok().flatten().is_some_and(|l| l.owner == un.owner && l.time <= un.time) {
                // only the lock it was made for (a replayed old unlock must not release a newer lock)
                if let Err(e) = repo.remove_lock(&un.path, Some(&un.owner)) {
                    refused.push(format!("{}: {e}", un.path));
                }
            }
        }
    }
    refused
}

fn my_info(repo: &Repo, identity: &Identity) -> Result<(RepoInfo, Role)> {
    let info = RepoInfo::load(repo.root())?.ok_or_else(|| Error::msg("this repository has no .p2pvcrepo.toml yet"))?;
    let role = info.role_of(&identity.id()).ok_or_else(|| Error::msg("you are not a member of this repository"))?;
    Ok((info, role))
}

/// Takes the lock on `path` for this identity: refuses when somebody holds it, or when the role is read-only.
/// Stores the record locally; the caller broadcasts it. Locking a lock you already hold returns it unchanged.
pub fn lock_path(repo: &Repo, identity: &Identity, repo_id: &[u8; 32], path: &str) -> Result<LockRecord> {
    let (_, role) = my_info(repo, identity)?;
    if role == Role::Read {
        return Err(Error::msg("read-only members cannot lock files"));
    }
    if !valid_path(path) {
        return Err(Error::msg(format!("not a valid repository path: {path}")));
    }
    repo.set_identity(&identity.id());
    if let Some(held) = repo.lock_for(path)? {
        return if held.owner == identity.id() { Ok(held) } else { Err(Error::msg(format!("{path} is already locked by {}", crate::identity::short_id(&held.owner)))) };
    }
    let rec = sign_lock(identity, repo_id, path, now_secs());
    if !repo.put_lock(&rec)? {
        return Err(Error::msg(format!("{path} is locked by somebody else")));
    }
    Ok(rec)
}

/// Releases a lock held by this identity; with `force`, an owner of the repository may break anybody's lock.
/// Returns the unlock to broadcast.
pub fn unlock_path(repo: &Repo, identity: &Identity, repo_id: &[u8; 32], path: &str, force: bool) -> Result<Unlock> {
    let (_, role) = my_info(repo, identity)?;
    repo.set_identity(&identity.id());
    let held = repo.lock_for(path)?.ok_or_else(|| Error::msg(format!("{path} is not locked")))?;
    if held.owner != identity.id() && !(force && role == Role::Owner) {
        return Err(Error::msg(if role == Role::Owner {
            format!("{path} is locked by {} (use --force to break the lock)", crate::identity::short_id(&held.owner))
        } else {
            format!("{path} is locked by {}; only they or an owner can release it", crate::identity::short_id(&held.owner))
        }));
    }
    let un = sign_unlock(identity, repo_id, &held, now_secs().max(held.time));
    repo.remove_lock(path, Some(&held.owner))?;
    Ok(un)
}
