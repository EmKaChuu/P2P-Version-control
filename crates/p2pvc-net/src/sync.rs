//! High-level operations on top of sessions and the fetcher: signed commits, fetch, fast-forward of local
//! branches, clone and pull.

use crate::fetch::{FetchStats, Fetcher};
use crate::identity::{short_id, Identity};
use crate::node::{Node, PeerSet};
use crate::policy::RepoPolicy;
use crate::repoinfo::{RepoInfo, REPO_FILE};
use crate::roles::{can_commit, check_tips_agree, pin_local_genesis, verify_history};
use crate::session::RemotePeer;
use crate::{Error, Result};
use p2pvc_chunkstore::ChunkId;
use p2pvc_vcs::{Advance, MergeOutcome, Repo};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Commits the working tree, signed by `identity` (the commit's author is the public id). The repository gets
/// its `.p2pvcrepo.toml` first when it has none, so the identity travels with the first commit.
///
/// Refuses (clearly) when the identity is a read-only member or not a member, when a non-owner changed the member
/// list, and (in the repository layer) when the commit touches lockable files the identity has not locked.
pub fn commit_signed(repo: &Repo, identity: &Identity, message: &str) -> Result<ChunkId> {
    repo.set_identity(&identity.id());
    can_commit(repo, &identity.id())?;
    if RepoInfo::load(repo.root())?.is_none() {
        // The identity file must not turn an empty change into a commit.
        if repo.status()?.is_clean() {
            return Err(Error::msg("nothing to commit"));
        }
        RepoInfo::ensure(repo.root(), &identity.id())?;
    }
    let author = identity.id();
    let sign = |payload: &[u8]| identity.sign(payload);
    let id = repo.commit_with(message, &author, Some(&sign))?;
    // Our own history defines the genesis when nothing is pinned yet (the very first commit); marks need a pin.
    pin_local_genesis(repo).map_err(Error::msg)?;
    repo.mark_verified(&id)?; // we just checked our own role
    Ok(id)
}

/// Merges `theirs` into the current branch (see `Repo::merge`), signed by `identity`. A real merge commit is only
/// made by members with write access; a fast-forward needs no role.
pub fn merge_signed(repo: &Repo, identity: &Identity, theirs: &ChunkId, message: &str) -> Result<MergeOutcome> {
    repo.set_identity(&identity.id());
    // Never merge a history that does not descend from this repository's genesis or fails the role checks.
    verify_history(repo, theirs).map_err(Error::msg)?;
    if let Some(ours) = repo.head_commit()? {
        if !repo.is_ancestor(&ours, theirs)? && !repo.is_ancestor(theirs, &ours)? {
            can_commit(repo, &identity.id())?;
        }
    }
    let author = identity.id();
    let sign = |payload: &[u8]| identity.sign(payload);
    let out = repo.merge(theirs, message, &author, Some(&sign))?;
    if let MergeOutcome::Merged { commit } = &out {
        repo.mark_verified(commit)?;
    }
    Ok(out)
}

/// What became of a diverged branch after [`merge_diverged`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeUpdate {
    pub branch: String,
    pub peer: String,
    pub outcome: std::result::Result<MergeOutcome, String>,
}

/// Merges the diverged remote tips of the checked-out branch automatically: a clean merge becomes a merge commit,
/// conflicts leave a merge in progress (`p2pvc resolve`). Diverged branches that are not checked out are left alone.
pub fn merge_diverged(repo: &Repo, identity: &Identity, updates: &[Update]) -> Vec<MergeUpdate> {
    let mut out = Vec::new();
    let current = match repo.head() {
        Ok(p2pvc_vcs::Head::Branch(name)) => name,
        _ => return out,
    };
    for u in updates.iter().filter(|u| u.branch == current && matches!(u.outcome, Ok(Advance::Diverged { .. }))) {
        let outcome = (|| -> Result<MergeOutcome> {
            let tip = repo.remote_ref(&u.peer, &u.branch)?.ok_or_else(|| Error::msg("the fetched tip is gone"))?;
            merge_signed(repo, identity, &tip, &format!("Merge {}/{} into {}", u.peer, u.branch, u.branch))
        })();
        let stop = matches!(outcome, Ok(MergeOutcome::Conflicts { .. }) | Err(_));
        out.push(MergeUpdate { branch: u.branch.clone(), peer: u.peer.clone(), outcome: outcome.map_err(|e| e.to_string()) });
        if stop {
            break; // a merge in progress must be finished before the next one
        }
    }
    out
}

/// One branch tip a peer advertised, now fetched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteBranch {
    /// Short id of the peer (the folder under `refs/remotes`).
    pub peer: String,
    pub branch: String,
    pub tip: ChunkId,
}

#[derive(Clone, Debug, Default)]
pub struct FetchReport {
    pub remote: Vec<RemoteBranch>,
    /// Problems that did not stop the whole fetch (a peer that failed, a branch with an invalid commit).
    pub errors: Vec<String>,
    pub stats: FetchStats,
}

/// Fetches the branches of all `peers`: objects go into the local store, tips into `refs/remotes/<peer>/<branch>`.
/// Local branches are not touched; see [`update_branches`].
pub async fn fetch(repo: &Arc<Repo>, peers: &[Arc<RemotePeer>]) -> Result<FetchReport> {
    let mut report = FetchReport::default();
    let mut advertised: Vec<RemoteBranch> = Vec::new();
    let tasks: Vec<_> = peers.iter().map(|p| {
        let p = p.clone();
        tokio::spawn(async move { (p.id.clone(), p.refs().await) })
    }).collect();
    for t in tasks {
        let Ok((id, refs)) = t.await else { continue };
        match refs {
            Ok(refs) => advertised.extend(refs.into_iter().map(|(branch, tip)| RemoteBranch { peer: short_id(&id), branch, tip })),
            Err(e) => report.errors.push(format!("peer {}: {e}", short_id(&id))),
        }
    }
    let fetcher = Fetcher::new(repo.clone(), peers.to_vec());
    let tips: BTreeSet<ChunkId> = advertised.iter().map(|b| b.tip).collect();
    let mut failed: std::collections::HashMap<ChunkId, String> = std::collections::HashMap::new();
    let mut fetched = Vec::new();
    for tip in tips {
        match fetcher.fetch_closure(&tip).await {
            Err(e) => {
                failed.insert(tip, e.to_string());
            }
            Ok(()) => fetched.push(tip),
        }
    }
    // Without a pinned genesis all downloaded histories must agree on one root before anything is accepted.
    let agree = {
        let (r, tips) = (repo.clone(), fetched.clone());
        tokio::task::spawn_blocking(move || check_tips_agree(&r, &tips)).await.unwrap_or_else(|e| Err(format!("verification failed: {e}")))
    };
    for tip in fetched {
        if let Err(why) = &agree {
            failed.insert(tip, why.clone());
            continue;
        }
        // A ref is only as valid as its commits: author roles come from the member list in the history.
        let r = repo.clone();
        match tokio::task::spawn_blocking(move || verify_history(&r, &tip)).await {
            Ok(Ok(())) => {}
            Ok(Err(why)) => {
                failed.insert(tip, why);
            }
            Err(e) => {
                failed.insert(tip, format!("verification failed: {e}"));
            }
        }
    }
    for b in advertised {
        match failed.get(&b.tip) {
            None => {
                repo.set_remote_ref(&b.peer, &b.branch, &b.tip)?;
                report.remote.push(b);
            }
            Some(why) => report.errors.push(format!("{}/{}: {why}", b.peer, b.branch)),
        }
    }
    report.stats = fetcher.stats();
    Ok(report)
}

/// What happened to one local branch after a fetch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Update {
    pub branch: String,
    pub peer: String,
    pub outcome: std::result::Result<Advance, String>,
}

/// Fast-forwards local branches to the fetched remote tips (creating missing ones). A checked-out branch also
/// updates the working tree. Diverged branches are reported, never merged.
pub fn update_branches(repo: &Repo, report: &FetchReport, force: bool) -> Vec<Update> {
    let mut updates = Vec::new();
    for b in &report.remote {
        let outcome = repo.advance_branch(&b.branch, &b.tip, force).map_err(|e| e.to_string());
        if outcome != Ok(Advance::UpToDate) {
            updates.push(Update { branch: b.branch.clone(), peer: b.peer.clone(), outcome });
        }
    }
    updates
}

/// Fetch from the connected peers of `peers`, then fast-forward.
pub async fn pull(repo: &Arc<Repo>, peers: &PeerSet, wait: Duration, force: bool) -> Result<(FetchReport, Vec<Update>)> {
    let connected = peers.wait_peers(1, wait).await;
    if connected.is_empty() {
        return Err(Error::msg(format!("no peer connected within {} s", wait.as_secs())));
    }
    let report = fetch(repo, &connected).await?;
    let updates = update_branches(repo, &report, force);
    Ok((report, updates))
}

#[derive(Clone, Debug)]
pub struct CloneOptions {
    pub folder: PathBuf,
    pub repo_id: [u8; 32],
    /// Peers trusted besides friends (the inviter of the invite code).
    pub pinned: Vec<String>,
    /// Genesis (root) commit id from the invite code: pinned before anything is fetched, so only a history with
    /// exactly that root can be cloned. `None` (plain repository id, old invite): see [`check_tips_agree`].
    pub genesis: Option<[u8; 32]>,
    /// Overwrite existing files that differ from the repository.
    pub force: bool,
    /// This device's paths for the repository's root tokens (`TOKEN`, path), applied before the first checkout.
    pub roots: Vec<(String, String)>,
    pub timeout: Duration,
}

#[derive(Debug)]
pub struct CloneReport {
    pub branch: String,
    pub tip: ChunkId,
    pub fetch: FetchReport,
    pub updates: Vec<Update>,
}

/// Joins the repository's topic, downloads it and checks it out into `opts.folder` (created when missing).
/// A non-empty folder is compared with the repository: it is refused when a file differs, unless `force`.
/// Nothing is left behind when the clone fails before the checkout.
pub async fn clone_repo(node: &Node, home: &Path, opts: CloneOptions) -> Result<CloneReport> {
    let folder_existed = opts.folder.is_dir();
    std::fs::create_dir_all(&opts.folder)?;
    if Repo::open(&opts.folder).is_ok() {
        return Err(Error::msg(format!("{} is already a repository", opts.folder.display())));
    }
    let repo = Arc::new(Repo::init(&opts.folder)?);
    let result = clone_into(node, home, &repo, &opts).await;
    if result.is_err() {
        // Undo the init (the fetched objects go with it); conflicts are found before any file is written.
        let _ = std::fs::remove_dir_all(opts.folder.join(".p2pvc"));
        if !folder_existed {
            let _ = std::fs::remove_dir(&opts.folder);
        }
    }
    result
}

async fn clone_into(node: &Node, home: &Path, repo: &Arc<Repo>, opts: &CloneOptions) -> Result<CloneReport> {
    for (token, path) in &opts.roots {
        p2pvc_pathmap::preset_local_root(repo.root(), token, path)?;
    }
    if let Some(genesis) = opts.genesis {
        repo.pin_expected_genesis(&ChunkId(genesis))?;
    }
    let policy = RepoPolicy { root: None, home: home.to_path_buf(), own_id: node.identity().id(), pinned: opts.pinned.clone() };
    let handle = node.join(opts.repo_id, Arc::new(policy), None).await?;
    let peers = handle.peers.wait_peers(1, opts.timeout).await;
    if peers.is_empty() {
        node.leave(&handle).await;
        return Err(Error::msg(format!("no trusted peer for this repository connected within {} s", opts.timeout.as_secs())));
    }
    let report = fetch(repo, &peers).await?;
    node.leave(&handle).await;
    let Some(chosen) = report.remote.iter().find(|b| b.branch == "main").or_else(|| report.remote.first()).cloned() else {
        return Err(Error::msg(format!("the peer(s) have no branches to clone{}", suffix(&report.errors))));
    };
    // The repository must really be the one asked for: its own identity file has to carry the same id.
    let info_bytes = repo.read_file_at(&chosen.tip, REPO_FILE, 1024 * 1024)?.ok_or_else(|| Error::msg(format!("the repository has no {REPO_FILE}")))?;
    let info = RepoInfo::parse(&String::from_utf8(info_bytes).map_err(|_| Error::msg(format!("{REPO_FILE} is not UTF-8")))?)?;
    if info.repo_id_bytes() != opts.repo_id {
        return Err(Error::msg("the peer served a different repository than the one asked for"));
    }
    repo.set_head_branch(&chosen.branch)?;
    let updates = update_branches(repo, &report, opts.force);
    if let Some(Update { outcome: Err(why), .. }) = updates.iter().find(|u| u.branch == chosen.branch) {
        return Err(Error::msg(why.clone()));
    }
    Ok(CloneReport { branch: chosen.branch, tip: chosen.tip, fetch: report, updates })
}

fn suffix(errors: &[String]) -> String {
    if errors.is_empty() {
        String::new()
    } else {
        format!(" ({})", errors.join("; "))
    }
}
