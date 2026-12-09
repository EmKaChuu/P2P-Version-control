//! Role enforcement (decision 7: owner / write / read).
//!
//! The member list is the versioned `.p2pvcrepo.toml`. A commit is accepted only when its signing author had the
//! write or owner role according to the file in the commit's FIRST PARENT tree (for a root commit: the author must be
//! an owner listed in the commit's own file). Changing the file (members, roles) is allowed to owners only, and the
//! repository id may never change. A merge commit may carry the file of one of its other parents unchanged, since
//! that parent was checked on its own.
//!
//! Merge rule (all histories must descend from the pinned genesis, see [`verify_history`], so every parent is itself
//! a validated commit of the one true history): relative to the FIRST parent, an unchanged list is fine; a list
//! identical to another parent's list is fine (it was validated there, an owner made that change); any other change
//! needs the author to be an owner per the first parent's list. An unrelated history can never be a parent, because
//! its root differs from the genesis and is rejected.
//!
//! Remote history is verified when it is fetched; `Repo::mark_verified` remembers commits that passed, so each commit
//! is examined once. The local commit path asks [`can_commit`] first, so a read-only member gets a clear error
//! instead of a commit the others would reject.

use crate::identity::short_id;
use crate::repoinfo::{RepoInfo, Role, REPO_FILE};
use crate::{Error, Result};
use p2pvc_chunkstore::ChunkId;
use p2pvc_vcs::{Commit, Repo};
use std::collections::HashSet;
use std::fs;

const MAX_FILE: u64 = 1024 * 1024;

fn raw_at(repo: &Repo, commit: &ChunkId) -> std::result::Result<Option<Vec<u8>>, String> {
    repo.read_file_at(commit, REPO_FILE, MAX_FILE).map_err(|e| format!("cannot read {REPO_FILE} of {}: {e}", short_id(&commit.to_hex())))
}

fn parse(bytes: &[u8]) -> std::result::Result<RepoInfo, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| format!("{REPO_FILE} is not UTF-8"))?;
    RepoInfo::parse(text).map_err(|e| e.to_string())
}

/// Checks one commit against the member list of its first parent.
pub fn check_commit(repo: &Repo, id: &ChunkId, commit: &Commit) -> std::result::Result<(), String> {
    let who = |why: String| format!("commit {} by {} rejected: {why}", short_id(&id.to_hex()), short_id(&commit.author));
    let author = commit.author.to_ascii_lowercase();
    let own = raw_at(repo, id).map_err(&who)?;
    let Some(first) = commit.parents.first() else {
        let info = parse(&own.ok_or_else(|| who(format!("the root commit has no {REPO_FILE}")))?).map_err(&who)?;
        return match info.role_of(&author) {
            Some(Role::Owner) => Ok(()),
            _ => Err(who(format!("the root commit must be made by an owner listed in {REPO_FILE}"))),
        };
    };
    let parent_raw = raw_at(repo, first).map_err(&who)?.ok_or_else(|| who(format!("its parent has no {REPO_FILE} (no member list)")))?;
    let parent_info = parse(&parent_raw).map_err(&who)?;
    let role = parent_info.role_of(&author);
    match role {
        Some(Role::Owner | Role::Write) => {}
        Some(Role::Read) => return Err(who("the author is a read-only member".into())),
        None => return Err(who("the author is not a member of the repository".into())),
    }
    if own.as_deref() == Some(parent_raw.as_slice()) {
        return Ok(());
    }
    // The member list changed relative to the first parent.
    for other in &commit.parents[1..] {
        if raw_at(repo, other).map_err(&who)? == own {
            return Ok(());
        }
    }
    if role != Some(Role::Owner) {
        return Err(who(format!("only an owner may change {REPO_FILE} (members and roles)")));
    }
    let new = parse(&own.ok_or_else(|| who(format!("{REPO_FILE} was deleted")))?).map_err(&who)?;
    if new.repo_id != parent_info.repo_id {
        return Err(who("the repository id must not change".into()));
    }
    if !new.members.iter().any(|m| m.role == Role::Owner) {
        return Err(who("the repository would have no owner".into()));
    }
    Ok(())
}

/// Root commits (with their authors) reachable from `tip`, following every parent.
fn roots_of(repo: &Repo, tip: &ChunkId) -> std::result::Result<Vec<(ChunkId, String)>, String> {
    let mut seen = HashSet::new();
    let mut pending = vec![*tip];
    let mut roots = Vec::new();
    while let Some(id) = pending.pop() {
        if !seen.insert(id) {
            continue;
        }
        let commit = repo.read_commit(&id).map_err(|e| format!("cannot read commit {}: {e}", short_id(&id.to_hex())))?;
        if commit.parents.is_empty() {
            roots.push((id, commit.author.to_ascii_lowercase()));
        }
        pending.extend(commit.parents.iter().copied());
    }
    Ok(roots)
}

/// Pins the genesis of a repository that has local history but no pin yet (repositories made before the pin
/// existed, and our own first commit): the history reachable from HEAD must have exactly one root.
pub fn pin_local_genesis(repo: &Repo) -> std::result::Result<(), String> {
    if repo.genesis().map_err(|e| e.to_string())?.is_some() {
        return Ok(());
    }
    let Some(head) = repo.head_commit().map_err(|e| e.to_string())? else { return Ok(()) };
    pin_single_root(repo, &head)
}

fn pin_single_root(repo: &Repo, tip: &ChunkId) -> std::result::Result<(), String> {
    let roots = roots_of(repo, tip)?;
    match roots.as_slice() {
        [(root, founder)] => repo.pin_genesis(root, founder).map_err(|e| e.to_string()),
        _ => Err(format!("the history has {} root commits instead of one (an unrelated history was mixed in)", roots.len())),
    }
}

/// Before the genesis is pinned for the first time (an old invite code without a genesis): every fetched tip must
/// lead to the same single root commit. Peers that advertise different roots are refused as a whole, so the choice of
/// root is never left to whoever answered first. A no-op when a genesis is already pinned (or local history decides it).
pub fn check_tips_agree(repo: &Repo, tips: &[ChunkId]) -> std::result::Result<(), String> {
    pin_local_genesis(repo)?;
    if repo.genesis().map_err(|e| e.to_string())?.is_some() {
        return Ok(());
    }
    let mut all = HashSet::new();
    for tip in tips {
        all.extend(roots_of(repo, tip)?.into_iter().map(|(root, _)| root));
    }
    if all.len() > 1 {
        return Err(format!(
            "the advertised histories have {} different root commits; refusing to pin a genesis (ask for an invite code that carries it)",
            all.len()
        ));
    }
    Ok(())
}

/// Checks every commit reachable from `tip` that was not verified before; marks them verified when all pass.
///
/// Genesis pin: the repository's root commit is pinned locally (`Repo::genesis`) the first time a history is
/// accepted (the first verified fetch of a clone, or our own first commit). Every later history must descend from
/// exactly that root; a history with any other root commit (an unrelated history that merely names the same
/// `repo_id`) is rejected, so nobody can graft in a history in which they declared themselves owner.
///
/// Together with [`check_commit`] this gives the merge rule: every commit reachable from the genesis was checked
/// against the member list of its first parent (so an unrelated parent never exists), a merge may only carry the
/// list of another, equally validated parent unchanged, and any other change needs an owner (per the first parent).
pub fn verify_history(repo: &Repo, tip: &ChunkId) -> std::result::Result<(), String> {
    let mut pinned = repo.genesis().map_err(|e| e.to_string())?.map(|(g, _)| g);
    if pinned.is_none() {
        // Local history comes first: it decides the genesis of a repository that predates the pin.
        pin_local_genesis(repo)?;
        pinned = repo.genesis().map_err(|e| e.to_string())?.map(|(g, _)| g);
    }
    let mut seen = HashSet::new();
    let mut pending = vec![*tip];
    let mut passed = Vec::new();
    let mut roots = Vec::new();
    while let Some(id) = pending.pop() {
        // Without a pin the roots are not known yet, so the whole closure is walked (verified commits included).
        if (pinned.is_some() && repo.is_verified(&id)) || !seen.insert(id) {
            continue;
        }
        let commit = repo.read_commit(&id).map_err(|e| format!("cannot read commit {}: {e}", short_id(&id.to_hex())))?;
        if commit.parents.is_empty() {
            if pinned.is_some_and(|g| g != id) {
                return Err(format!(
                    "commit {} by {} rejected: it is a root commit different from this repository's genesis {} (unrelated history)",
                    short_id(&id.to_hex()),
                    short_id(&commit.author),
                    short_id(&pinned.expect("checked").to_hex())
                ));
            }
            roots.push((id, commit.author.to_ascii_lowercase()));
        }
        if !repo.is_verified(&id) {
            check_commit(repo, &id, &commit)?;
            passed.push(id);
        }
        pending.extend(commit.parents.iter().copied());
    }
    if pinned.is_some() {
        // A genesis pinned from an invite code does not know its founder yet: learn it from the root commit.
        for (root, founder) in &roots {
            repo.pin_genesis(root, founder).map_err(|e| e.to_string())?;
        }
    } else {
        let [(root, founder)] = roots.as_slice() else {
            return Err(format!("the history has {} root commits instead of one (an unrelated history was mixed in)", roots.len()));
        };
        repo.pin_genesis(root, founder).map_err(|e| e.to_string())?;
    }
    for id in passed {
        repo.mark_verified(&id).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Whether `me` may create a commit on top of the current HEAD: needs the write or owner role, and only owners may
/// have changed `.p2pvcrepo.toml` in the working tree. Read-only members get a clear error.
pub fn can_commit(repo: &Repo, me: &str) -> Result<()> {
    let me = me.to_ascii_lowercase();
    let disk = match fs::read(repo.root().join(REPO_FILE)) {
        Ok(b) => Some(b),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let Some(head) = repo.head_commit()? else {
        // First commit: the member list in the working tree must make us an owner (it is created when missing).
        return match disk.as_deref().map(|b| parse(b).map_err(Error::msg)).transpose()? {
            Some(info) if info.role_of(&me) != Some(Role::Owner) => Err(Error::msg(format!("only an owner listed in {REPO_FILE} can make the first commit"))),
            _ => Ok(()),
        };
    };
    let raw = raw_at(repo, &head).map_err(Error::msg)?.ok_or_else(|| Error::msg(format!("HEAD has no {REPO_FILE}: this repository has no member list")))?;
    let info = parse(&raw).map_err(Error::msg)?;
    let role = info.role_of(&me);
    match role {
        Some(Role::Owner | Role::Write) => {}
        Some(Role::Read) => return Err(Error::msg("you are a read-only member of this repository: you can fetch, but your commits would be rejected")),
        None => return Err(Error::msg("you are not a member of this repository")),
    }
    let merged_in = match repo.merge_head()? {
        Some(theirs) => raw_at(repo, &theirs).map_err(Error::msg)? == disk,
        None => false,
    };
    if disk.as_deref() != Some(raw.as_slice()) && role != Some(Role::Owner) && !merged_in {
        return Err(Error::msg(format!("only owners can change {REPO_FILE} (members and roles)")));
    }
    Ok(())
}
