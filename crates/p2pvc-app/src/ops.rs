//! Synchronous command handlers: thin JSON wrappers over p2pvc-vcs / p2pvc-pathmap / p2pvc-net. Each channel takes
//! positional JSON arguments and returns a JSON value, or a user-readable error string. Network operations
//! (clone, fetch, pull, serve) live in `netops`.

use crate::{explorer, registry};
use p2pvc_net::friends::Friends;
use p2pvc_net::identity::{fingerprint, short_id, Identity, KeyStore};
use p2pvc_net::invite::{parse_peer, Invite};
use p2pvc_net::repoinfo::{RepoInfo, Role};
use p2pvc_net::util::{hex, is_id};
use p2pvc_pathmap::{add_search_dir, scan_folder, set_local_root, suggest_roots, FileIndex, RootMap, RootPath, Wanted};
use p2pvc_vcs::{ChunkId, Kind, Repo};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub type R = Result<Value, String>;

/// Everything a handler needs from the app.
#[derive(Clone)]
pub struct Ctx {
    /// The p2pvc home (identity key, friends, repository registry, settings).
    pub home: PathBuf,
}

/// Upper bound on files returned for one repository view.
const MAX_FILES: usize = 50_000;

pub fn s<E: ToString>(e: E) -> String {
    e.to_string()
}

pub fn arg_str(args: &[Value], i: usize) -> Result<String, String> {
    args.get(i).and_then(Value::as_str).map(str::to_string).ok_or_else(|| format!("Brak argumentu {}.", i + 1))
}

pub fn arg_bool(args: &[Value], i: usize) -> bool {
    args.get(i).and_then(Value::as_bool).unwrap_or(false)
}

pub fn identity(ctx: &Ctx) -> Result<Identity, String> {
    std::fs::create_dir_all(&ctx.home).map_err(s)?;
    Identity::load_or_create(&KeyStore::for_home(&ctx.home)).map_err(s)
}

fn open_repo(path: &str) -> Result<Repo, String> {
    Repo::open(registry::absolute(path)?).map_err(s)
}

fn short(id: &ChunkId) -> String {
    id.to_hex()[..12].to_string()
}

/// Tracked files of HEAD (`/`-separated) with their blob ids.
fn tracked(repo: &Repo) -> Result<Vec<(String, ChunkId)>, String> {
    fn walk(repo: &Repo, tree: &ChunkId, prefix: &str, out: &mut Vec<(String, ChunkId)>, depth: usize) -> Result<(), String> {
        if depth > 64 || out.len() > MAX_FILES {
            return Ok(());
        }
        for e in repo.read_tree(tree).map_err(s)?.entries {
            let path = if prefix.is_empty() { e.name.clone() } else { format!("{prefix}/{}", e.name) };
            match e.kind {
                Kind::File => out.push((path, e.id)),
                Kind::Dir => walk(repo, &e.id, &path, out, depth + 1)?,
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    if let Some(head) = repo.head_commit().map_err(s)? {
        walk(repo, &repo.read_commit(&head).map_err(s)?.tree, "", &mut out, 0)?;
    }
    Ok(out)
}

pub fn dispatch(ctx: &Ctx, channel: &str, args: &[Value]) -> R {
    match channel {
        "app:info" => Ok(json!({ "home": ctx.home.to_string_lossy(), "version": env!("CARGO_PKG_VERSION"), "windows": cfg!(windows) })),
        "repos:list" => repos_list(ctx),
        "repos:add" => repos_add(ctx, &arg_str(args, 0)?),
        "repos:init" => repos_init(ctx, &arg_str(args, 0)?),
        "repos:remove" => Ok(json!(registry::remove(&ctx.home, &arg_str(args, 0)?)?)),
        "repo:status" => repo_status(ctx, &arg_str(args, 0)?),
        "repo:commit" => repo_commit(ctx, &arg_str(args, 0)?, &arg_str(args, 1)?),
        "repo:log" => repo_log(&arg_str(args, 0)?, args.get(1).and_then(Value::as_u64).unwrap_or(200) as usize),
        "repo:branches" => repo_branches(&arg_str(args, 0)?),
        "repo:branch-create" => {
            let repo = open_repo(&arg_str(args, 0)?)?;
            repo.create_branch(&arg_str(args, 1)?).map_err(s)?;
            Ok(json!(true))
        }
        "repo:branch-switch" => {
            let repo = open_repo(&arg_str(args, 0)?)?;
            repo.switch_branch(&arg_str(args, 1)?, arg_bool(args, 2)).map_err(s)?;
            Ok(json!(true))
        }
        "repo:invite" => repo_invite(ctx, &arg_str(args, 0)?),
        "roots:list" => roots_list(&arg_str(args, 0)?),
        "roots:suggest" => roots_suggest(&arg_str(args, 0)?),
        "roots:set" => {
            let repo = open_repo(&arg_str(args, 0)?)?;
            set_local_root(repo.root(), &arg_str(args, 1)?, &arg_str(args, 2)?).map_err(s)?;
            Ok(json!(true))
        }
        "roots:search-add" => {
            let repo = open_repo(&arg_str(args, 0)?)?;
            add_search_dir(repo.root(), &arg_str(args, 1)?).map_err(s)?;
            Ok(json!(true))
        }
        "roots:reapply" => roots_reapply(&arg_str(args, 0)?),
        "paths:scan" => paths_scan(&arg_str(args, 0)?, arg_bool(args, 1)),
        "paths:fix" => paths_fix(&arg_str(args, 0)?, &arg_str(args, 1)?, &arg_str(args, 2)?),
        "join:inspect" => join_inspect(&arg_str(args, 0)?),
        "join:parse" => join_parse(ctx, &arg_str(args, 0)?),
        "friends:me" => friends_me(ctx),
        "friends:list" => friends_list(ctx),
        "friends:preview" => friends_preview(ctx, &arg_str(args, 0)?),
        "friends:add" => friends_add(ctx, &arg_str(args, 0)?, &arg_str(args, 1).unwrap_or_default(), arg_bool(args, 2)),
        "friends:verify" => Ok(json!(Friends::open(&ctx.home).set_verified(&arg_str(args, 0)?, true).map_err(s)?)),
        "friends:remove" => Ok(json!(Friends::open(&ctx.home).remove(&arg_str(args, 0)?).map_err(s)?)),
        "members:list" => members_list(ctx, &arg_str(args, 0)?),
        "members:set" => members_set(ctx, &arg_str(args, 0)?, &arg_str(args, 1)?, Some(&arg_str(args, 2)?)),
        "members:remove" => members_set(ctx, &arg_str(args, 0)?, &arg_str(args, 1)?, None),
        "settings:get" => Ok(serde_json::to_value(registry::Settings::load(&ctx.home)).map_err(s)?),
        "settings:set" => {
            let new: registry::Settings = serde_json::from_value(args.first().cloned().unwrap_or(Value::Null)).map_err(s)?;
            Ok(serde_json::to_value(new.save(&ctx.home)?).map_err(s)?)
        }
        "explorer:status" => Ok(json!(explorer::is_installed())),
        "explorer:install" => explorer::install().map(|()| json!(true)),
        "explorer:uninstall" => explorer::uninstall().map(|()| json!(true)),
        _ => Err(format!("Nieznany kanał: {channel}")),
    }
}

// ---------------------------------------------------------------- repositories

fn repos_list(ctx: &Ctx) -> R {
    let mut out = Vec::new();
    for e in registry::list(&ctx.home)? {
        let (branch, is_repo) = match Repo::open(&e.path) {
            Ok(repo) => (match repo.head() {
                Ok(p2pvc_vcs::Head::Branch(b)) => Some(b),
                Ok(p2pvc_vcs::Head::Detached(_)) => Some("(odłączony)".to_string()),
                Err(_) => None,
            }, true),
            Err(_) => (None, false),
        };
        let repo_id = RepoInfo::load(Path::new(&e.path)).ok().flatten().map(|i| i.repo_id);
        out.push(json!({ "path": e.path, "name": e.name, "exists": Path::new(&e.path).is_dir(), "is_repo": is_repo, "branch": branch, "repo_id": repo_id }));
    }
    Ok(json!(out))
}

fn repos_add(ctx: &Ctx, path: &str) -> R {
    let abs = registry::absolute(path)?;
    Repo::open(&abs).map_err(|_| "To nie jest repozytorium P2P VC (brak folderu .p2pvc). Użyj „Utwórz nowe”.".to_string())?;
    Ok(serde_json::to_value(registry::add(&ctx.home, &abs)?).map_err(s)?)
}

fn repos_init(ctx: &Ctx, path: &str) -> R {
    let abs = registry::absolute(path)?;
    std::fs::create_dir_all(&abs).map_err(s)?;
    Repo::init(&abs).map_err(s)?;
    Ok(serde_json::to_value(registry::add(&ctx.home, &abs)?).map_err(s)?)
}

fn repo_status(ctx: &Ctx, path: &str) -> R {
    let repo = open_repo(path)?;
    let st = repo.status().map_err(s)?;
    let mut files: Vec<Value> = Vec::new();
    // TODO(stage 5): `locked` and `conflict` come from the vcs lock/merge API once it exists.
    let mut push = |p: &str, status: &str| files.push(json!({ "path": p, "status": status, "locked": false }));
    for (p, _) in tracked(&repo)? {
        let status = if st.modified.contains(&p) {
            "modified"
        } else if st.deleted.contains(&p) {
            "deleted"
        } else {
            "clean"
        };
        push(&p, status);
    }
    for p in &st.added {
        push(p, "added");
    }
    files.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
    let truncated = files.len() > MAX_FILES;
    files.truncate(MAX_FILES);
    let (branch, detached) = match repo.head().map_err(s)? {
        p2pvc_vcs::Head::Branch(b) => (b, false),
        p2pvc_vcs::Head::Detached(id) => (short(&id), true),
    };
    let info = RepoInfo::load(repo.root()).ok().flatten();
    let me = identity(ctx)?.id();
    Ok(json!({
        "branch": branch, "detached": detached, "clean": st.is_clean(),
        "files": files, "truncated": truncated,
        "counts": { "added": st.added.len(), "modified": st.modified.len(), "deleted": st.deleted.len(), "locked": 0, "conflict": 0 },
        "repo_id": info.as_ref().map(|i| i.repo_id.clone()),
        "my_role": info.as_ref().and_then(|i| i.role_of(&me)).map(|r| r.as_str()),
    }))
}

fn repo_commit(ctx: &Ctx, path: &str, message: &str) -> R {
    if message.trim().is_empty() {
        return Err("Wpisz opis zmian.".into());
    }
    let repo = open_repo(path)?;
    let id = p2pvc_net::sync::commit_signed(&repo, &identity(ctx)?, message.trim()).map_err(s)?;
    Ok(json!({ "id": id.to_hex(), "short": short(&id) }))
}

fn repo_log(path: &str, limit: usize) -> R {
    let repo = open_repo(path)?;
    let list: Vec<Value> = repo
        .log()
        .map_err(s)?
        .into_iter()
        .take(limit.clamp(1, 5000))
        .map(|(id, c)| json!({ "id": id.to_hex(), "short": short(&id), "author": short_id(&c.author), "time": c.time, "message": c.message, "signed": c.sig.is_some() }))
        .collect();
    Ok(json!(list))
}

fn repo_branches(path: &str) -> R {
    let repo = open_repo(path)?;
    Ok(json!(repo.branches().map_err(s)?.into_iter().map(|(name, current)| json!({ "name": name, "current": current })).collect::<Vec<_>>()))
}

fn repo_invite(ctx: &Ctx, path: &str) -> R {
    let repo = open_repo(path)?;
    let me = identity(ctx)?;
    let info = RepoInfo::ensure(repo.root(), &me.id()).map_err(s)?;
    let _ = p2pvc_net::roles::pin_local_genesis(&repo); // repositories older than the pin
    let genesis = repo.genesis().map_err(s)?.map(|(g, _)| g.0);
    Ok(json!({ "code": Invite { peer: me.id_bytes(), repo: Some(info.repo_id_bytes()), genesis }.encode(), "repo_id": info.repo_id, "fingerprint": me.fingerprint() }))
}

// ---------------------------------------------------------------- roots and paths

fn roots_list(path: &str) -> R {
    let repo = open_repo(path)?;
    let map = RootMap::load(repo.root()).map_err(s)?;
    let list: Vec<Value> = map
        .list()
        .into_iter()
        .map(|i| {
            let native = i.path.as_ref().map(RootPath::to_native_string);
            json!({ "token": i.token, "description": i.description, "path": native, "exists": native.as_ref().is_some_and(|p| Path::new(p).is_dir()) })
        })
        .collect();
    Ok(json!({ "roots": list, "search": map.search_dirs().iter().map(RootPath::to_native_string).collect::<Vec<_>>(), "unmapped": map.unmapped() }))
}

fn roots_suggest(path: &str) -> R {
    let repo = open_repo(path)?;
    let mapper = repo.mapper().map_err(s)?;
    let report = scan_folder(repo.root(), &mapper).map_err(s)?;
    let list: Vec<Value> = suggest_roots(&report, mapper.roots())
        .into_iter()
        .map(|g| json!({ "token": g.token, "path": g.path, "references": g.references, "files": g.files, "examples": g.examples, "exists": Path::new(&g.path).is_dir() }))
        .collect();
    Ok(json!(list))
}

/// After the roots changed on a freshly cloned repository: write the files again with this device's paths.
fn roots_reapply(path: &str) -> R {
    let repo = open_repo(path)?;
    match repo.head().map_err(s)? {
        // TODO: a dedicated "re-expand roots" call in p2pvc-vcs; a forced checkout of the current branch does it for now
        // and (as with any forced checkout) overwrites uncommitted changes, so the UI only calls it right after a clone.
        p2pvc_vcs::Head::Branch(b) => repo.checkout(&b, true).map_err(s)?,
        p2pvc_vcs::Head::Detached(id) => repo.checkout(&id.to_hex(), true).map_err(s)?,
    }
    Ok(json!(true))
}

/// The project-relative path of `native` when it lies inside the repository, for looking up a tracked file.
fn project_rel(map: &RootMap, native: &str) -> Option<String> {
    let project = map.get(p2pvc_pathmap::PROJECT)?;
    let p = RootPath::parse(native).ok()?;
    let ok = p.prefix == project.prefix && p.segments.len() > project.segments.len() && project.segments.iter().zip(&p.segments).all(|(a, b)| a.eq_ignore_ascii_case(b));
    ok.then(|| p.segments[project.segments.len()..].join("/"))
}

/// What is known about a missing file: its name, and size and hash when it is tracked in this repository.
fn wanted_for(repo: &Repo, map: &RootMap, native: &str) -> Wanted {
    let mut wanted = Wanted::from_path(native);
    if let Some(rel) = project_rel(map, native) {
        if let Ok(files) = tracked(repo) {
            if let Some((_, blob)) = files.iter().find(|(p, _)| p.eq_ignore_ascii_case(&rel)) {
                if let Ok(b) = repo.read_blob(blob) {
                    wanted.size = Some(b.size);
                    wanted.hash = Some(b.hash.0);
                }
            }
        }
    }
    wanted
}

fn inside_roots(map: &RootMap, native: &str) -> bool {
    let Ok(p) = RootPath::parse(native) else { return false };
    let n = p.to_native_string().to_lowercase();
    map.resolved().any(|(_, r)| {
        let root = r.to_native_string().to_lowercase();
        let root = root.trim_end_matches(['\\', '/']);
        n.starts_with(&format!("{root}\\")) || n.starts_with(&format!("{root}/"))
    })
}

fn paths_scan(path: &str, missing: bool) -> R {
    let repo = open_repo(path)?;
    let mapper = repo.mapper().map_err(s)?;
    let report = scan_folder(repo.root(), &mapper).map_err(s)?;
    let map = mapper.roots();
    let index = if missing {
        let dirs: Vec<PathBuf> = map.search_dirs().iter().chain(map.resolved().map(|(_, r)| r)).map(RootPath::to_path_buf).filter(|p| p.is_dir()).collect();
        Some(FileIndex::build(&dirs).map_err(s)?)
    } else {
        None
    };
    let (mut inside, mut foreign, mut irregular, mut absent) = (0, 0, 0, 0);
    let mut files = Vec::new();
    for f in &report.files {
        let mut refs = Vec::new();
        for r in &f.refs {
            let class = match (&r.token, r.regular) {
                (None, _) => "foreign",
                (Some(_), false) => "irregular",
                (Some(_), true) => "inside",
            };
            match class {
                "foreign" => foreign += 1,
                "irregular" => irregular += 1,
                _ => inside += 1,
            }
            let mut candidates = Vec::new();
            let mut is_missing = false;
            if let (Some(index), true) = (&index, r.in_root() && cfg!(windows) && !Path::new(&r.native).exists()) {
                is_missing = true;
                absent += 1;
                let wanted = wanted_for(&repo, map, &r.native);
                for c in index.find(&wanted).iter().take(5) {
                    candidates.push(json!({ "path": c.path.to_string_lossy(), "confidence": format!("{:?}", c.confidence), "can_fix": c.auto_fix_allowed() }));
                }
            }
            refs.push(json!({ "text": r.text, "class": class, "token": r.token, "native": r.native, "missing": is_missing, "candidates": candidates }));
        }
        files.push(json!({ "rel": f.rel, "binary": f.binary, "refs": refs }));
    }
    Ok(json!({ "files": files, "inside": inside, "foreign": foreign, "irregular": irregular, "missing": absent, "skipped_large": report.skipped_large, "unmapped": map.unmapped(), "checked_missing": missing }))
}

/// "Napraw": puts an identical copy (verified by BLAKE3) of a found file at the missing path. Only for files that
/// are tracked in the repository (so the expected hash is known) and only inside the mapped roots.
fn paths_fix(path: &str, target: &str, source: &str) -> R {
    let repo = open_repo(path)?;
    let mapper = repo.mapper().map_err(s)?;
    let map = mapper.roots();
    if !inside_roots(map, target) {
        return Err("Docelowa ścieżka jest poza zmapowanymi korzeniami.".into());
    }
    if Path::new(target).exists() {
        return Err("Plik już istnieje.".into());
    }
    let wanted = wanted_for(&repo, map, target);
    let hash = wanted.hash.ok_or("Nie znam sumy kontrolnej tego pliku (nie jest w repozytorium) - napraw ręcznie.")?;
    if p2pvc_pathmap::missing::blake3_file(Path::new(source)).map_err(s)? != hash {
        return Err("Znaleziony plik różni się zawartością - nie kopiuję.".into());
    }
    if let Some(parent) = Path::new(target).parent() {
        std::fs::create_dir_all(parent).map_err(s)?;
    }
    std::fs::copy(source, target).map_err(s)?;
    Ok(json!(true))
}

// ---------------------------------------------------------------- join wizard helpers

/// Is the chosen folder empty, a repository already, or a non-empty folder to compare with the repository?
fn join_inspect(folder: &str) -> R {
    let p = registry::absolute(folder)?;
    let (exists, count) = match std::fs::read_dir(&p) {
        Ok(rd) => (true, rd.count()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (false, 0),
        Err(e) => return Err(e.to_string()),
    };
    Ok(json!({ "path": p.to_string_lossy(), "exists": exists, "empty": count == 0, "entries": count, "is_repo": Repo::open(&p).is_ok() }))
}

/// Understands an invite code or a bare repository id.
fn join_parse(ctx: &Ctx, input: &str) -> R {
    let input = input.trim();
    if is_id(input) {
        return Ok(json!({ "repo_id": input.to_ascii_lowercase(), "inviter": null, "inviter_fingerprint": null, "inviter_is_friend": false }));
    }
    let invite = Invite::parse(input).map_err(s)?;
    let repo = invite.repo_id().ok_or("Ten kod jest zaproszeniem do znajomych, nie do repozytorium (dodaj go w „Znajomi”).")?;
    let inviter = invite.peer_id();
    Ok(json!({
        "repo_id": repo, "genesis": invite.genesis_id(), "inviter": inviter, "inviter_fingerprint": fingerprint(&inviter),
        "inviter_is_friend": Friends::open(&ctx.home).contains(&inviter),
    }))
}

// ---------------------------------------------------------------- friends and members

fn friends_me(ctx: &Ctx) -> R {
    let me = identity(ctx)?;
    Ok(json!({ "id": me.id(), "fingerprint": me.fingerprint(), "code": Invite { peer: me.id_bytes(), repo: None, genesis: None }.encode() }))
}

fn friend_json(f: &p2pvc_net::friends::Friend) -> Value {
    json!({ "id": f.id, "name": f.name, "fingerprint": fingerprint(&f.id), "verified": f.verified, "added_at": f.added_at, "online": false })
}

fn friends_list(ctx: &Ctx) -> R {
    Ok(json!(Friends::open(&ctx.home).list().map_err(s)?.iter().map(friend_json).collect::<Vec<_>>()))
}

/// Step 1 of adding a friend: decode the code and show the fingerprint to compare out of band. Nothing is saved.
fn friends_preview(ctx: &Ctx, code: &str) -> R {
    let id = hex(&parse_peer(code).map_err(s)?);
    let me = identity(ctx)?.id();
    Ok(json!({ "id": id, "fingerprint": fingerprint(&id), "is_self": id == me, "already": Friends::open(&ctx.home).contains(&id) }))
}

fn friends_add(ctx: &Ctx, code: &str, name: &str, verified: bool) -> R {
    let id = hex(&parse_peer(code).map_err(s)?);
    if id == identity(ctx)?.id() {
        return Err("To Twój własny identyfikator.".into());
    }
    let friends = Friends::open(&ctx.home);
    friends.add(&id, name).map_err(s)?;
    if verified {
        friends.set_verified(&id, true).map_err(s)?;
    }
    let f = friends.list().map_err(s)?.into_iter().find(|f| f.id == id).ok_or("friend vanished")?;
    Ok(friend_json(&f))
}

fn members_list(ctx: &Ctx, path: &str) -> R {
    let repo = open_repo(path)?;
    let me = identity(ctx)?.id();
    let Some(info) = RepoInfo::load(repo.root()).map_err(s)? else {
        return Ok(json!({ "members": [], "my_role": null, "has_info": false }));
    };
    let friends = Friends::open(&ctx.home).list().map_err(s)?;
    let members: Vec<Value> = info
        .members
        .iter()
        .map(|m| {
            let name = friends.iter().find(|f| f.id == m.id).map(|f| f.name.clone());
            json!({ "id": m.id, "role": m.role.as_str(), "name": name, "fingerprint": fingerprint(&m.id), "is_me": m.id == me })
        })
        .collect();
    Ok(json!({ "members": members, "my_role": info.role_of(&me).map(|r| r.as_str()), "has_info": true }))
}

/// Sets (`Some(role)`) or removes (`None`) a member. Only an owner may change roles; the file is saved in the
/// working folder and reaches others with the next commit.
fn members_set(ctx: &Ctx, path: &str, id: &str, role: Option<&str>) -> R {
    let repo = open_repo(path)?;
    let me = identity(ctx)?.id();
    let mut info = RepoInfo::ensure(repo.root(), &me).map_err(s)?;
    if info.role_of(&me) != Some(Role::Owner) {
        return Err("Role może zmieniać tylko właściciel repozytorium.".into());
    }
    match role {
        Some(r) => info.set_member(id, Role::parse(r).map_err(s)?).map_err(s)?,
        None => {
            info.remove_member(id).map_err(s)?;
        }
    }
    info.save(repo.root()).map_err(s)?;
    Ok(json!(true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::OnceLock;

    /// All tests share one temporary p2pvc home, never the real one (P2PVC_HOME makes the key a plain file there).
    fn ctx() -> Ctx {
        static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        std::env::set_var("P2PVC_HOME", home.path());
        Ctx { home: home.path().to_path_buf() }
    }

    fn call(c: &Ctx, ch: &str, args: &[Value]) -> R {
        dispatch(c, ch, args)
    }

    fn p(path: &Path) -> Value {
        json!(path.to_string_lossy())
    }

    #[test]
    fn repository_workflow() {
        let c = ctx();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("proj");
        assert!(call(&c, "repos:add", &[p(dir.path())]).is_err(), "a plain folder is not a repository");
        call(&c, "repos:init", &[p(&root)]).unwrap();
        assert!(call(&c, "repos:init", &[p(&root)]).is_err(), "init twice fails");
        let list = call(&c, "repos:list", &[]).unwrap();
        assert!(list.as_array().unwrap().iter().any(|e| e["name"] == "proj" && e["is_repo"] == true));

        std::fs::write(root.join("a.txt"), "a").unwrap();
        let st = call(&c, "repo:status", &[p(&root)]).unwrap();
        assert_eq!(st["counts"]["added"], 1);
        assert_eq!(st["files"][0]["status"], "added");
        assert!(call(&c, "repo:commit", &[p(&root), json!("  ")]).is_err());
        let commit = call(&c, "repo:commit", &[p(&root), json!("pierwszy")]).unwrap();
        assert_eq!(commit["short"].as_str().unwrap().len(), 12);

        std::fs::write(root.join("a.txt"), "b").unwrap();
        std::fs::write(root.join("new.txt"), "n").unwrap();
        let st = call(&c, "repo:status", &[p(&root)]).unwrap();
        let status_of = |name: &str| st["files"].as_array().unwrap().iter().find(|f| f["path"] == name).unwrap()["status"].clone();
        assert_eq!((status_of("a.txt"), status_of("new.txt")), (json!("modified"), json!("added")));
        assert_eq!(st["my_role"], "owner");
        assert!(call(&c, "repo:commit", &[p(&root), json!("drugi")]).is_ok());

        let log = call(&c, "repo:log", &[p(&root)]).unwrap();
        assert_eq!(log.as_array().unwrap().len(), 2);
        assert_eq!(log[0]["message"], "drugi");
        assert_eq!(log[0]["signed"], true);

        call(&c, "repo:branch-create", &[p(&root), json!("dev")]).unwrap();
        call(&c, "repo:branch-switch", &[p(&root), json!("dev")]).unwrap();
        let branches = call(&c, "repo:branches", &[p(&root)]).unwrap();
        assert!(branches.as_array().unwrap().iter().any(|b| b["name"] == "dev" && b["current"] == true));
        assert!(call(&c, "repo:branch-switch", &[p(&root), json!("nope")]).is_err());

        assert_eq!(call(&c, "repos:remove", &[p(&root)]).unwrap(), json!(true));
        assert!(root.join(".p2pvc").is_dir(), "removing from the registry never deletes the folder");
    }

    #[test]
    fn roots_and_path_scan() {
        let c = ctx();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("r");
        call(&c, "repos:init", &[p(&root)]).unwrap();
        std::fs::write(root.join("a.cfg"), "lib=E:/Biblioteka/models/a.fbx\nsys=C:/Windows/x.dll\n").unwrap();
        let sug = call(&c, "roots:suggest", &[p(&root)]).unwrap();
        assert_eq!(sug[0]["path"], "E:\\Biblioteka\\models");
        call(&c, "roots:set", &[p(&root), json!("LIB"), json!("E:\\Biblioteka")]).unwrap();
        assert!(call(&c, "roots:set", &[p(&root), json!("PROJECT"), json!("E:\\x")]).is_err());
        let roots = call(&c, "roots:list", &[p(&root)]).unwrap();
        assert!(roots["roots"].as_array().unwrap().iter().any(|r| r["token"] == "LIB" && r["path"] == "E:\\Biblioteka"));
        let scan = call(&c, "paths:scan", &[p(&root), json!(true)]).unwrap();
        assert_eq!(scan["inside"], 1);
        assert_eq!(scan["foreign"], 1);
        // a copy can only be placed inside a mapped root, and only for a file that is tracked (hash known)
        assert!(call(&c, "paths:fix", &[p(&root), json!("D:\\elsewhere\\x.txt"), json!("src")]).is_err());
    }

    #[test]
    fn friends_flow_and_roles() {
        let c = ctx();
        let me = call(&c, "friends:me", &[]).unwrap();
        assert_eq!(me["id"].as_str().unwrap().len(), 64);
        assert_eq!(call(&c, "friends:preview", &[me["code"].clone()]).unwrap()["is_self"], true);
        assert!(call(&c, "friends:add", &[me["code"].clone()]).is_err(), "cannot befriend yourself");
        assert!(call(&c, "friends:preview", &[json!("garbage")]).is_err());

        let friend_id = "05".repeat(32);
        let code = Invite { peer: [5; 32], repo: None, genesis: None }.encode();
        let preview = call(&c, "friends:preview", &[json!(code)]).unwrap();
        assert_eq!(preview["id"], friend_id.as_str());
        assert_eq!(preview["fingerprint"].as_str().unwrap().len(), 19);
        let added = call(&c, "friends:add", &[json!(code), json!("Ola"), json!(true)]).unwrap();
        assert_eq!((added["name"].clone(), added["verified"].clone()), (json!("Ola"), json!(true)));
        assert!(call(&c, "friends:list", &[]).unwrap().as_array().unwrap().iter().any(|f| f["id"] == friend_id.as_str()));

        let dir = tempfile::tempdir().unwrap();
        call(&c, "repos:init", &[p(dir.path())]).unwrap();
        let invite = call(&c, "repo:invite", &[p(dir.path())]).unwrap();
        let parsed = call(&c, "join:parse", &[invite["code"].clone()]).unwrap();
        assert_eq!(parsed["repo_id"], invite["repo_id"]);
        assert!(call(&c, "join:parse", &[json!(code)]).is_err(), "a friend code is not a repository invite");
        call(&c, "members:set", &[p(dir.path()), json!(friend_id), json!("read")]).unwrap();
        let members = call(&c, "members:list", &[p(dir.path())]).unwrap();
        assert_eq!(members["members"].as_array().unwrap().len(), 2);
        assert!(members["members"].as_array().unwrap().iter().any(|m| m["role"] == "read" && m["name"] == "Ola"));
        assert!(call(&c, "members:set", &[p(dir.path()), json!(friend_id), json!("boss")]).is_err());

        // a non-owner (the repository is owned by somebody else) cannot change roles
        let mut info = RepoInfo::load(dir.path()).unwrap().unwrap();
        info.set_member(&friend_id, Role::Owner).unwrap();
        info.set_member(&identity(&c).unwrap().id(), Role::Write).unwrap();
        info.save(dir.path()).unwrap();
        assert!(call(&c, "members:remove", &[p(dir.path()), json!(friend_id)]).is_err());

        assert_eq!(call(&c, "friends:remove", &[json!(friend_id)]).unwrap(), json!(true));
    }

    #[test]
    fn join_inspect_and_settings() {
        let c = ctx();
        let dir = tempfile::tempdir().unwrap();
        let empty = dir.path().join("empty");
        std::fs::create_dir(&empty).unwrap();
        assert_eq!(call(&c, "join:inspect", &[p(&empty)]).unwrap()["empty"], true);
        std::fs::write(empty.join("x"), "1").unwrap();
        let st = call(&c, "join:inspect", &[p(&empty)]).unwrap();
        assert_eq!((st["empty"].clone(), st["entries"].clone()), (json!(false), json!(1)));
        assert_eq!(call(&c, "join:inspect", &[p(&dir.path().join("nope"))]).unwrap()["exists"], false);

        let mut s = registry::Settings::load(&c.home);
        assert_eq!(s.theme, "default");
        s.theme = "funicular".into();
        s.history_keep = 0;
        let saved = call(&c, "settings:set", &[serde_json::to_value(&s).unwrap()]).unwrap();
        assert_eq!((saved["theme"].clone(), saved["history_keep"].clone()), (json!("funicular"), json!(1)));
        s.theme = "bogus".into();
        assert_eq!(call(&c, "settings:set", &[serde_json::to_value(&s).unwrap()]).unwrap()["theme"], "default");
        assert!(call(&c, "no:such", &[]).is_err());
    }
}
