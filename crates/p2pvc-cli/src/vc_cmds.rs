//! Stage 5 commands: `lock`, `unlock`, `locks`, `merge`, `resolve`.

use crate::{escape_ctrl, format_time, short};
use p2pvc_net::friends::Friends;
use p2pvc_net::identity::{short_id, Identity};
use p2pvc_net::locks::{lock_path, unlock_path};
use p2pvc_net::node::{swarm_config, Node};
use p2pvc_net::policy::{RepoPolicy, RepoProvider};
use p2pvc_net::repoinfo::RepoInfo;
use p2pvc_net::session::Provider;
use p2pvc_net::sync::merge_signed;
use p2pvc_net::{Error, Result};
use p2pvc_vcs::{MergeOutcome, Repo, Side};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

pub const USAGE: &str = "  lock <path> [--offline] [--timeout <s>]\n  unlock <path> [--force] [--offline] [--timeout <s>]\n  locks\n  merge <branch|commit|peer/branch> [-m <message>] | merge --abort\n  resolve <path> [--ours|--theirs]";

fn take_flag(args: &mut Vec<String>, flag: &str) -> bool {
    let before = args.len();
    args.retain(|a| a != flag);
    args.len() != before
}

fn take_opt(args: &mut Vec<String>, flag: &str) -> Result<Option<String>> {
    match args.iter().position(|a| a == flag) {
        None => Ok(None),
        Some(i) if i + 1 < args.len() => {
            let v = args.remove(i + 1);
            args.remove(i);
            Ok(Some(v))
        }
        Some(_) => Err(Error::msg(format!("{flag} needs a value"))),
    }
}

/// A path typed in `dir` as a `/`-separated path relative to the repository root.
fn repo_rel(repo: &Repo, dir: &Path, arg: &str) -> Result<String> {
    let given = Path::new(arg);
    let abs = if given.is_absolute() { given.to_path_buf() } else { dir.join(given) };
    let mut clean = PathBuf::new();
    for c in abs.components() {
        match c {
            Component::ParentDir => {
                clean.pop();
            }
            Component::CurDir => {}
            other => clean.push(other.as_os_str()),
        }
    }
    let rel = clean.strip_prefix(repo.root()).map_err(|_| Error::msg(format!("{arg} is outside of the repository")))?;
    let parts: Option<Vec<&str>> = rel.components().map(|c| c.as_os_str().to_str()).collect();
    let rel = parts.ok_or_else(|| Error::msg("path is not valid UTF-8"))?.join("/");
    if rel.is_empty() {
        return Err(Error::msg("give a file path"));
    }
    Ok(rel)
}

pub fn run(dir: &Path, home: &Path, cmd: &str, rest: &[String]) -> Result<()> {
    let repo = Arc::new(Repo::discover(dir)?);
    let me = Arc::new(Identity::open_default()?);
    repo.set_identity(&me.id());
    let mut args: Vec<String> = rest.to_vec();
    match cmd {
        "locks" => {
            if let Some(a) = args.first() {
                return Err(Error::msg(format!("unexpected argument for 'locks': {a}")));
            }
            let friends = Friends::open(home).list().unwrap_or_default();
            let list = repo.locks()?;
            if list.is_empty() {
                println!("no locks");
            }
            for l in list {
                let who = if l.owner == me.id() { "you".to_string() } else { friends.iter().find(|f| f.id == l.owner).map_or_else(|| short_id(&l.owner), |f| f.name.clone()) };
                println!("{}  {}  since {} UTC  ({})", escape_ctrl(&l.path), escape_ctrl(&who), format_time(l.time as i64), short_id(&l.owner));
            }
            Ok(())
        }
        "lock" | "unlock" => {
            let force = cmd == "unlock" && take_flag(&mut args, "--force");
            let offline = take_flag(&mut args, "--offline");
            let timeout = take_opt(&mut args, "--timeout")?.map_or(Ok(5), |v| v.parse::<u64>().map_err(|_| Error::msg("--timeout takes a number of seconds")))?;
            let [arg] = args.as_slice() else { return Err(Error::msg(format!("usage: {cmd} <path>"))) };
            let rel = repo_rel(&repo, dir, arg)?;
            let info = RepoInfo::load(repo.root())?.ok_or_else(|| Error::msg("this repository has no .p2pvcrepo.toml yet"))?;
            let repo_id = info.repo_id_bytes();
            let is_lock = cmd == "lock";
            // Learn what the peers know first, so that a lock held by somebody else is noticed before we claim it.
            let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().map_err(Error::Io)?;
            let outcome = rt.block_on(async {
                let node = if offline { None } else { Some(Node::start(me.clone(), swarm_config()).await?) };
                let mut handle = None;
                let mut connected = Vec::new();
                if let Some(node) = &node {
                    let policy = RepoPolicy { root: Some(repo.root().to_path_buf()), home: home.to_path_buf(), own_id: me.id(), pinned: Vec::new() };
                    let provider: Arc<dyn Provider> = Arc::new(RepoProvider { repo: repo.clone() });
                    let h = node.join(repo_id, Arc::new(policy), Some(provider)).await?;
                    connected = h.peers.wait_peers(1, Duration::from_secs(timeout)).await;
                    if !connected.is_empty() {
                        tokio::time::sleep(Duration::from_millis(700)).await; // their lock lists arrive right after the handshake
                    }
                    handle = Some(h);
                }
                let result = if is_lock {
                    lock_path(&repo, &me, &repo_id, &rel).and_then(|rec| connected.iter().try_for_each(|p| p.send_lock(&rec)).map(|_| format!("locked {}", escape_ctrl(&rel))))
                } else {
                    unlock_path(&repo, &me, &repo_id, &rel, force).and_then(|un| connected.iter().try_for_each(|p| p.send_unlock(&un)).map(|_| format!("unlocked {}", escape_ctrl(&rel))))
                };
                if !connected.is_empty() {
                    tokio::time::sleep(Duration::from_millis(300)).await; // let the messages leave before the node stops
                }
                if let (Some(node), Some(h)) = (node, handle) {
                    node.leave(&h).await;
                    node.shutdown().await;
                }
                result.map(|text| (text, connected.len()))
            })?;
            println!("{}", outcome.0);
            if !offline && outcome.1 == 0 {
                println!("warning: no peer was reached within {timeout} s; others learn about it when they connect to a node that has this repository (p2pvc serve)");
            }
            Ok(())
        }
        "merge" => {
            if take_flag(&mut args, "--abort") {
                repo.merge_abort()?;
                println!("merge aborted");
                return Ok(());
            }
            let message = take_opt(&mut args, "-m")?;
            let [target] = args.as_slice() else { return Err(Error::msg("usage: merge <branch|commit|peer/branch> [-m <message>]")) };
            let tip = repo.resolve_target(target)?;
            let message = message.unwrap_or_else(|| format!("Merge {target}"));
            match merge_signed(&repo, &me, &tip, &message)? {
                MergeOutcome::UpToDate => println!("already up to date"),
                MergeOutcome::FastForward => println!("fast-forwarded to {}", short(&tip)),
                MergeOutcome::Merged { commit } => println!("merged {} into the current branch: [{}]", escape_ctrl(target), short(&commit)),
                MergeOutcome::Conflicts { paths } => {
                    println!("automatic merge stopped: {} file(s) in conflict", paths.len());
                    print_conflicts(&repo)?;
                    return Err(Error::msg("fix the conflicts, then: p2pvc resolve <path> [--ours|--theirs] and p2pvc commit -m <message> (or p2pvc merge --abort)"));
                }
            }
            Ok(())
        }
        "resolve" => {
            let side = match (take_flag(&mut args, "--ours"), take_flag(&mut args, "--theirs")) {
                (true, true) => return Err(Error::msg("choose --ours or --theirs, not both")),
                (true, false) => Some(Side::Ours),
                (false, true) => Some(Side::Theirs),
                (false, false) => None,
            };
            let [arg] = args.as_slice() else { return Err(Error::msg("usage: resolve <path> [--ours|--theirs]")) };
            let rel = repo_rel(&repo, dir, arg)?;
            repo.resolve_conflict(&rel, side)?;
            println!("resolved {}", escape_ctrl(&rel));
            let open = repo.merge_conflicts()?.iter().filter(|c| !c.resolved).count();
            if open == 0 {
                println!("all conflicts resolved: p2pvc commit -m <message> completes the merge");
            } else {
                println!("{open} conflict(s) left");
            }
            Ok(())
        }
        _ => Err(Error::msg(format!("unknown command: {cmd}"))),
    }
}

/// Lists the open conflicts of the merge in progress.
pub fn print_conflicts(repo: &Repo) -> p2pvc_vcs::Result<()> {
    for c in repo.merge_conflicts()?.iter().filter(|c| !c.resolved) {
        let kind = if c.text { "text, markers in the file" } else { "binary or delete/modify: choose --ours or --theirs" };
        println!("  CONFLICT {} ({kind})", escape_ctrl(&c.path));
    }
    Ok(())
}
