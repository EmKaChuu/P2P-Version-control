//! Commands that use the identity or the network: `id`, `friends`, `members`, `invite`, `clone`, `fetch`, `pull`,
//! `serve`.

use p2pvc_net::friends::Friends;
use p2pvc_net::identity::{fingerprint, home_dir, short_id, Identity};
use p2pvc_net::invite::{parse_peer, Invite};
use p2pvc_net::node::{swarm_config, Node, RepoHandle};
use p2pvc_net::policy::{RepoPolicy, RepoProvider};
use p2pvc_net::repoinfo::{RepoInfo, Role};
use p2pvc_net::session::Provider;
use p2pvc_net::sync::{clone_repo, fetch, merge_diverged, update_branches, CloneOptions, FetchReport, MergeUpdate, Update};
use p2pvc_net::util::{is_id, unhex32};
use p2pvc_net::{Error, Result};
use p2pvc_vcs::{Advance, ChunkId, MergeOutcome, Repo};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

pub const NET_COMMANDS: &[&str] = &["id", "friends", "members", "invite", "clone", "fetch", "pull", "serve", "lock", "unlock", "locks", "merge", "resolve"];

use crate::escape_ctrl;

pub const USAGE: &str = "  id\n  friends [list | add <code|id> [--name <name>] | code | remove <id> | verify <id>]\n  members [list | add <code|id> [--role owner|write|read] | remove <id>]\n  invite\n  clone <invite|repo-id> <folder> [--force] [--root TOKEN=path]... [--timeout <s>]\n  fetch [--timeout <s>] [--peers <n>]\n  pull [--force] [--timeout <s>] [--peers <n>]\n  serve [--follow]";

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

fn take_opts(args: &mut Vec<String>, flag: &str) -> Result<Vec<String>> {
    let mut out = Vec::new();
    while let Some(v) = take_opt(args, flag)? {
        out.push(v);
    }
    Ok(out)
}

fn secs(args: &mut Vec<String>, default: u64) -> Result<Duration> {
    match take_opt(args, "--timeout")? {
        Some(v) => v.parse().map(Duration::from_secs).map_err(|_| Error::msg("--timeout takes a number of seconds")),
        None => Ok(Duration::from_secs(default)),
    }
}

fn no_extra(args: &[String], cmd: &str) -> Result<()> {
    match args.first() {
        None => Ok(()),
        Some(a) => Err(Error::msg(format!("unexpected argument for '{cmd}': {a} (see --help)"))),
    }
}

/// A full id, or a unique prefix of at least 8 characters of a listed friend's id.
fn resolve_friend(home: &Path, input: &str) -> Result<String> {
    let input = input.trim().to_ascii_lowercase();
    if is_id(&input) {
        return Ok(input);
    }
    let list = Friends::open(home).list()?;
    let found: Vec<_> = list.iter().filter(|f| input.len() >= 8 && f.id.starts_with(&input)).collect();
    match found.as_slice() {
        [one] => Ok(one.id.clone()),
        [] => Err(Error::msg("no such friend (use the full 64-character id or at least 8 leading characters)")),
        _ => Err(Error::msg("that prefix matches several friends")),
    }
}

fn peer_id_hex(input: &str) -> Result<String> {
    parse_peer(input).map(|k| p2pvc_net::util::hex(&k))
}

pub fn run(dir: &Path, cmd: &str, rest: &[String]) -> Result<()> {
    let home = home_dir();
    match cmd {
        "id" => {
            no_extra(rest, "id")?;
            let me = Identity::open_default()?;
            println!("id:          {}\nfingerprint: {}\nhome:        {}", me.id(), me.fingerprint(), home.display());
            Ok(())
        }
        "friends" => friends_cmd(&home, rest),
        "members" => members_cmd(dir, &home, rest),
        "invite" => {
            no_extra(rest, "invite")?;
            let me = Identity::open_default()?;
            let repo = Repo::discover(dir)?;
            let info = RepoInfo::ensure(repo.root(), &me.id())?;
            let _ = p2pvc_net::roles::pin_local_genesis(&repo); // repositories older than the pin
            let genesis = repo.genesis()?.map(|(g, _)| g.0);
            println!("{}", Invite { peer: me.id_bytes(), repo: Some(info.repo_id_bytes()), genesis }.encode());
            println!("(the invitee needs your friend code too: p2pvc friends code; you must add them with: p2pvc members add <their id>)");
            Ok(())
        }
        "lock" | "unlock" | "locks" | "merge" | "resolve" => crate::vc_cmds::run(dir, &home, cmd, rest),
        "clone" => clone_cmd(&home, rest),
        "fetch" | "pull" | "serve" => sync_cmd(dir, &home, cmd, rest),
        _ => Err(Error::msg(format!("unknown command: {cmd}"))),
    }
}

fn friends_cmd(home: &Path, rest: &[String]) -> Result<()> {
    let friends = Friends::open(home);
    let mut args: Vec<String> = rest.to_vec();
    let sub = if args.is_empty() { "list".to_string() } else { args.remove(0) };
    match sub.as_str() {
        "list" => {
            no_extra(&args, "friends list")?;
            let list = friends.list()?;
            if list.is_empty() {
                println!("no friends yet (add one with: p2pvc friends add <code>)");
            }
            for f in list {
                println!("{:<20} {}  {}  {}", escape_ctrl(&f.name), fingerprint(&f.id), if f.verified { "verified" } else { "unverified" }, escape_ctrl(&f.id));
            }
            Ok(())
        }
        "code" => {
            no_extra(&args, "friends code")?;
            let me = Identity::open_default()?;
            println!("{}", Invite { peer: me.id_bytes(), repo: None, genesis: None }.encode());
            println!("fingerprint: {}", me.fingerprint());
            Ok(())
        }
        "add" => {
            let name = take_opt(&mut args, "--name")?.unwrap_or_default();
            let verified = take_flag(&mut args, "--verified");
            let [code] = args.as_slice() else { return Err(Error::msg("usage: friends add <code|id> [--name <name>]")) };
            let id = peer_id_hex(code)?;
            if Identity::open_default()?.id() == id {
                return Err(Error::msg("that is your own id"));
            }
            let f = friends.add(&id, &name)?;
            if verified {
                friends.set_verified(&id, true)?;
            }
            println!("added {} ({})", escape_ctrl(&f.name), fingerprint(&f.id));
            if !verified {
                println!("compare the fingerprint with your friend, then: p2pvc friends verify {}", &f.id[..16]);
            }
            Ok(())
        }
        "remove" => {
            let [id] = args.as_slice() else { return Err(Error::msg("usage: friends remove <id>")) };
            let id = resolve_friend(home, id)?;
            println!("{}", if friends.remove(&id)? { "removed" } else { "not a friend" });
            Ok(())
        }
        "verify" => {
            let [id] = args.as_slice() else { return Err(Error::msg("usage: friends verify <id>")) };
            let id = resolve_friend(home, id)?;
            println!("{}", if friends.set_verified(&id, true)? { "marked as verified" } else { "not a friend" });
            Ok(())
        }
        _ => Err(Error::msg("bad arguments for 'friends' (see --help)")),
    }
}

fn members_cmd(dir: &Path, home: &Path, rest: &[String]) -> Result<()> {
    let repo = Repo::discover(dir)?;
    let me = Identity::open_default()?;
    let mut info = RepoInfo::ensure(repo.root(), &me.id())?;
    let mut args: Vec<String> = rest.to_vec();
    let sub = if args.is_empty() { "list".to_string() } else { args.remove(0) };
    match sub.as_str() {
        "list" => {
            no_extra(&args, "members list")?;
            let friends = Friends::open(home);
            for m in &info.members {
                let who = friends.list()?.into_iter().find(|f| f.id == m.id).map(|f| f.name).unwrap_or_else(|| if m.id == me.id() { "(you)".into() } else { "-".into() });
                println!("{:<6} {:<20} {}", m.role.as_str(), escape_ctrl(&who), escape_ctrl(&m.id));
            }
            Ok(())
        }
        "add" => {
            let role = take_opt(&mut args, "--role")?.map(|r| Role::parse(&r)).transpose()?.unwrap_or(Role::Write);
            let [code] = args.as_slice() else { return Err(Error::msg("usage: members add <code|id> [--role owner|write|read]")) };
            let id = peer_id_hex(code).or_else(|_| resolve_friend(home, code))?;
            info.set_member(&id, role)?;
            info.save(repo.root())?;
            println!("{} is now {} (commit .p2pvcrepo.toml to share the member list)", short_id(&id), role.as_str());
            if !Friends::open(home).contains(&id) {
                println!("warning: not a friend yet; the network admits only friends (p2pvc friends add)");
            }
            Ok(())
        }
        "remove" => {
            let [id] = args.as_slice() else { return Err(Error::msg("usage: members remove <id>")) };
            let id = resolve_friend(home, id)?;
            if info.remove_member(&id)? {
                info.save(repo.root())?;
                println!("removed");
            } else {
                println!("not a member");
            }
            Ok(())
        }
        _ => Err(Error::msg("bad arguments for 'members' (see --help)")),
    }
}

fn runtime() -> Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread().enable_all().build().map_err(Error::Io)
}

fn clone_cmd(home: &Path, rest: &[String]) -> Result<()> {
    let mut args: Vec<String> = rest.to_vec();
    let force = take_flag(&mut args, "--force");
    let timeout = secs(&mut args, 60)?;
    let mut roots = Vec::new();
    for r in take_opts(&mut args, "--root")? {
        let (token, path) = r.split_once('=').ok_or_else(|| Error::msg("--root takes TOKEN=path"))?;
        roots.push((token.to_string(), path.to_string()));
    }
    let [target, folder] = args.as_slice() else { return Err(Error::msg("usage: clone <invite|repo-id> <folder>")) };
    let (repo_id, pinned, genesis) = match unhex32(target.trim()) {
        Some(id) => (id, Vec::new(), None),
        None => {
            let invite = Invite::parse(target)?;
            (invite.repo.ok_or_else(|| Error::msg("this invite code is for a friend, not for a repository (use: p2pvc friends add)"))?, vec![invite.peer_id()], invite.genesis)
        }
    };
    let me = Arc::new(Identity::open_default()?);
    let opts = CloneOptions { folder: PathBuf::from(folder), repo_id, pinned, genesis, force, roots, timeout };
    let rt = runtime()?;
    let report = rt.block_on(async {
        let node = Node::start(me, swarm_config()).await?;
        let result = clone_repo(&node, home, opts).await;
        node.shutdown().await;
        result
    })?;
    println!("cloned {} (branch {}, commit {}) into {}", &p2pvc_net::util::hex(&repo_id)[..12], report.branch, &report.tip.to_hex()[..12], folder);
    print_fetch(&report.fetch);
    print_updates(&report.updates);
    Ok(())
}

fn print_fetch(report: &FetchReport) {
    let s = report.stats;
    println!("received {} commit(s), {} tree(s), {} blob(s), {} chunk(s), {} byte(s)", s.commits, s.trees, s.blobs, s.chunks, s.bytes);
    for e in &report.errors {
        eprintln!("warning: {}", escape_ctrl(e));
    }
}

fn print_merges(repo: &Repo, merges: &[MergeUpdate]) {
    for m in merges {
        let what = match &m.outcome {
            Ok(MergeOutcome::Merged { commit }) => format!("merged {}/{} automatically: [{}]", m.peer, escape_ctrl(&m.branch), &commit.to_hex()[..12]),
            Ok(MergeOutcome::FastForward) => "fast-forwarded".to_string(),
            Ok(MergeOutcome::UpToDate) => "up to date".to_string(),
            Ok(MergeOutcome::Conflicts { paths }) => format!("merge stopped, {} file(s) in conflict (p2pvc resolve <path> --ours|--theirs, then p2pvc commit)", paths.len()),
            Err(why) => format!("not merged: {}", escape_ctrl(why)),
        };
        println!("  {}: {what}", escape_ctrl(&m.branch));
        if matches!(m.outcome, Ok(MergeOutcome::Conflicts { .. })) {
            let _ = crate::vc_cmds::print_conflicts(repo);
        }
    }
}

fn print_updates(updates: &[Update]) {
    for u in updates {
        let what = match &u.outcome {
            Ok(Advance::Created) => "created".to_string(),
            Ok(Advance::FastForward) => "fast-forwarded".to_string(),
            Ok(Advance::UpToDate) => "up to date".to_string(),
            Ok(Advance::Diverged { local }) => format!("DIVERGED from {} (local {}); nothing was merged (p2pvc pull merges the checked-out branch, or p2pvc merge {}/{})", u.peer, &local.to_hex()[..12], u.peer, escape_ctrl(&u.branch)),
            Err(why) => format!("not updated: {}", escape_ctrl(why)),
        };
        println!("  {}: {what}", escape_ctrl(&u.branch));
    }
}

/// How a fetched remote tip relates to the local branch of the same name.
fn relation(repo: &Repo, branch: &str, tip: &ChunkId) -> &'static str {
    match repo.branch_tip(branch).ok().flatten() {
        None => "new branch",
        Some(local) if local == *tip => "up to date",
        Some(local) => match (repo.is_ancestor(&local, tip), repo.is_ancestor(tip, &local)) {
            (Ok(true), _) => "ahead of local (p2pvc pull)",
            (_, Ok(true)) => "behind local",
            _ => "diverged",
        },
    }
}

fn sync_cmd(dir: &Path, home: &Path, cmd: &str, rest: &[String]) -> Result<()> {
    let mut args: Vec<String> = rest.to_vec();
    let force = cmd == "pull" && take_flag(&mut args, "--force");
    let follow = cmd == "serve" && take_flag(&mut args, "--follow");
    let timeout = secs(&mut args, 30)?;
    let want_peers: usize = match take_opt(&mut args, "--peers")? {
        Some(v) => v.parse().map_err(|_| Error::msg("--peers takes a number"))?,
        None => 1,
    };
    no_extra(&args, cmd)?;
    let repo = Arc::new(Repo::discover(dir)?);
    let info = RepoInfo::load(repo.root())?.ok_or_else(|| Error::msg("this repository has no .p2pvcrepo.toml yet: commit once (p2pvc commit) or run p2pvc invite"))?;
    let me = Arc::new(Identity::open_default()?);
    repo.set_identity(&me.id());
    let policy = RepoPolicy { root: Some(repo.root().to_path_buf()), home: home.to_path_buf(), own_id: me.id(), pinned: Vec::new() };
    let provider: Arc<dyn Provider> = Arc::new(RepoProvider { repo: repo.clone() });
    let rt = runtime()?;
    rt.block_on(async {
        let node = Node::start(me.clone(), swarm_config()).await?;
        let handle = node.join(info.repo_id_bytes(), Arc::new(policy), Some(provider)).await?;
        let result = match cmd {
            "serve" => serve(&repo, &handle, &me, follow).await,
            _ => one_shot(&repo, &handle, &me, cmd == "pull", force, timeout, want_peers).await,
        };
        node.leave(&handle).await;
        node.shutdown().await;
        result
    })
}

async fn one_shot(repo: &Arc<Repo>, handle: &RepoHandle, me: &Identity, pull: bool, force: bool, timeout: Duration, want_peers: usize) -> Result<()> {
    let peers = handle.peers.wait_peers(want_peers, timeout).await;
    if peers.is_empty() {
        return Err(Error::msg(format!("no trusted peer connected within {} s", timeout.as_secs())));
    }
    let report = fetch(repo, &peers).await?;
    print_fetch(&report);
    for b in &report.remote {
        println!("  {}/{}: {} [{}]", b.peer, escape_ctrl(&b.branch), &b.tip.to_hex()[..12], relation(repo, &b.branch, &b.tip));
    }
    if pull {
        let updates = update_branches(repo, &report, force);
        print_updates(&updates);
        // Diverged work on the checked-out branch is merged automatically when that is conflict-free.
        print_merges(repo, &merge_diverged(repo, me, &updates));
    }
    if !report.errors.is_empty() {
        return Err(Error::msg(format!("{} problem(s) while fetching", report.errors.len())));
    }
    Ok(())
}

async fn serve(repo: &Arc<Repo>, handle: &RepoHandle, me: &Identity, follow: bool) -> Result<()> {
    println!("serving {} as {} (Ctrl-C to stop){}", &p2pvc_net::util::hex(&handle.repo_id)[..12], short_id(&me.id()), if follow { ", following peers" } else { "" });
    let mut known: Vec<String> = Vec::new();
    loop {
        let peers = handle.peers.peers();
        for p in &peers {
            if !known.contains(&p.id) {
                println!("peer connected: {}", escape_ctrl(&short_id(&p.id)));
            }
        }
        for gone in known.iter().filter(|k| !peers.iter().any(|p| &p.id == *k)) {
            println!("peer left: {}", short_id(gone));
        }
        known = peers.iter().map(|p| p.id.clone()).collect();
        if follow && !peers.is_empty() {
            let report = fetch(repo, &peers).await?;
            if report.stats.bytes > 0 || !report.errors.is_empty() {
                print_fetch(&report);
            }
            print_updates(&update_branches(repo, &report, false));
        }
        // Wake on a peer change, or poll every 30 s (a seed follows its friends' new commits).
        tokio::select! {
            _ = tokio::signal::ctrl_c() => return Ok(()),
            _ = handle.peers.next_change(Duration::from_secs(30)) => {}
        }
    }
}
