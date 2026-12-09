//! Network commands: the background "serve" (one swarm node that joins every registered repository and answers
//! peers), fetch/pull and clone. They run on a private tokio runtime; progress goes out as events.

use crate::ops::{arg_bool, arg_str, identity, s, Ctx};
use crate::registry;
use p2pvc_net::friends::Friends;
use p2pvc_net::identity::short_id;
use p2pvc_net::invite::Invite;
use p2pvc_net::node::{swarm_config, Node, RepoHandle};
use p2pvc_net::policy::{RepoPolicy, RepoProvider};
use p2pvc_net::repoinfo::RepoInfo;
use p2pvc_net::session::Provider;
use p2pvc_net::sync::{clone_repo, fetch, update_branches, CloneOptions};
use p2pvc_net::util::unhex32;
use p2pvc_vcs::{Advance, ChunkId, Repo};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Sends a named event to the page: (event name, payload).
pub type Emit = Arc<dyn Fn(&str, Value) + Send + Sync>;

pub const EVENT_PROGRESS: &str = "p2pvc:progress";
pub const EVENT_SERVE: &str = "p2pvc:serve";

struct Joined {
    repo: Arc<Repo>,
    handle: Arc<RepoHandle>,
}

pub struct Net {
    rt: tokio::runtime::Runtime,
    node: tokio::sync::Mutex<Option<Arc<Node>>>,
    joined: Mutex<HashMap<String, Joined>>,
    last_error: Mutex<Option<String>>,
}

impl Net {
    pub fn new() -> Net {
        Net {
            rt: tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("tokio runtime"),
            node: tokio::sync::Mutex::new(None),
            joined: Mutex::new(HashMap::new()),
            last_error: Mutex::new(None),
        }
    }

    /// Runs a network handler on the private runtime from a blocking thread (the handlers' futures need not be `Send`).
    pub async fn call(self: Arc<Self>, ctx: Ctx, emit: Emit, channel: String, args: Vec<Value>) -> Result<Value, String> {
        let handle = self.rt.handle().clone();
        tauri::async_runtime::spawn_blocking(move || handle.block_on(self.handle(&ctx, &emit, &channel, &args))).await.map_err(s)?
    }

    pub fn is_net_channel(channel: &str) -> bool {
        channel.starts_with("net:") || channel.starts_with("serve:")
    }

    /// Whether this peer id is connected on any served repository.
    pub fn online_ids(&self) -> Vec<String> {
        let joined = self.joined.lock().unwrap();
        let mut ids: Vec<String> = joined.values().flat_map(|j| j.handle.peers.peers()).map(|p| p.id.clone()).collect();
        ids.sort();
        ids.dedup();
        ids
    }

    async fn handle(&self, ctx: &Ctx, emit: &Emit, channel: &str, args: &[Value]) -> Result<Value, String> {
        match channel {
            "serve:start" => self.serve_start(ctx, emit).await,
            "serve:stop" => {
                self.serve_stop().await;
                emit(EVENT_SERVE, json!({ "running": false }));
                Ok(json!(true))
            }
            "serve:status" => Ok(self.status(ctx).await),
            // After a repository was added or got its identity file: join it right away.
            "serve:refresh" => {
                if self.node.lock().await.is_some() {
                    self.sync_repos(ctx).await?;
                }
                Ok(self.status(ctx).await)
            }
            "net:fetch" => self.fetch_cmd(ctx, emit, &arg_str(args, 0)?, false, false).await,
            "net:pull" => self.fetch_cmd(ctx, emit, &arg_str(args, 0)?, true, arg_bool(args, 1)).await,
            "net:clone" => self.clone_cmd(ctx, emit, args).await,
            _ => Err(format!("Nieznany kanaĹ‚: {channel}")),
        }
    }

    async fn ensure_node(&self, ctx: &Ctx) -> Result<Arc<Node>, String> {
        let mut slot = self.node.lock().await;
        if let Some(n) = slot.as_ref() {
            return Ok(n.clone());
        }
        let me = Arc::new(identity(ctx)?);
        let node = Arc::new(Node::start(me, swarm_config()).await.map_err(s)?);
        *slot = Some(node.clone());
        Ok(node)
    }

    /// Joins every registered repository that has an identity file, leaves the ones that were removed.
    async fn sync_repos(&self, ctx: &Ctx) -> Result<(), String> {
        let node = self.ensure_node(ctx).await?;
        let me = identity(ctx)?.id();
        let wanted: Vec<registry::Entry> = registry::list(&ctx.home)?;
        let stale: Vec<(String, Joined)> = {
            let mut joined = self.joined.lock().unwrap();
            let gone: Vec<String> = joined.keys().filter(|k| !wanted.iter().any(|e| &e.path == *k)).cloned().collect();
            gone.into_iter().filter_map(|k| joined.remove(&k).map(|j| (k, j))).collect()
        };
        for (_, j) in stale {
            node.leave(&j.handle).await;
        }
        for e in wanted {
            if self.joined.lock().unwrap().contains_key(&e.path) {
                continue;
            }
            let Ok(repo) = Repo::open(&e.path) else { continue };
            let Ok(Some(info)) = RepoInfo::load(repo.root()) else { continue };
            let repo = Arc::new(repo);
            let policy = RepoPolicy { root: Some(repo.root().to_path_buf()), home: ctx.home.clone(), own_id: me.clone(), pinned: Vec::new() };
            let provider: Arc<dyn Provider> = Arc::new(RepoProvider { repo: repo.clone() });
            match node.join(info.repo_id_bytes(), Arc::new(policy), Some(provider)).await {
                Ok(handle) => {
                    self.joined.lock().unwrap().insert(e.path.clone(), Joined { repo, handle: Arc::new(handle) });
                }
                Err(err) => *self.last_error.lock().unwrap() = Some(format!("{}: {err}", e.name)),
            }
        }
        Ok(())
    }

    async fn serve_start(&self, ctx: &Ctx, emit: &Emit) -> Result<Value, String> {
        *self.last_error.lock().unwrap() = None;
        let result = self.sync_repos(ctx).await;
        if let Err(e) = &result {
            *self.last_error.lock().unwrap() = Some(e.clone());
        }
        let status = self.status(ctx).await;
        emit(EVENT_SERVE, status.clone());
        result.map(|()| status)
    }

    async fn serve_stop(&self) {
        let node = self.node.lock().await.take();
        let all: Vec<Joined> = self.joined.lock().unwrap().drain().map(|(_, j)| j).collect();
        if let Some(node) = node {
            for j in all {
                node.leave(&j.handle).await;
            }
            if let Ok(node) = Arc::try_unwrap(node) {
                node.shutdown().await;
            }
        }
    }

    async fn status(&self, ctx: &Ctx) -> Value {
        let friends = Friends::open(&ctx.home).list().unwrap_or_default();
        let repos: Vec<Value> = self
            .joined
            .lock()
            .unwrap()
            .iter()
            .map(|(path, j)| {
                let peers: Vec<Value> = j.handle.peers.peers().iter().map(|p| json!({ "id": p.id, "short": short_id(&p.id), "name": friends.iter().find(|f| f.id == p.id).map(|f| f.name.clone()) })).collect();
                json!({ "path": path, "peers": peers })
            })
            .collect();
        json!({ "running": self.node.lock().await.is_some(), "repos": repos, "error": *self.last_error.lock().unwrap() })
    }

    async fn fetch_cmd(&self, ctx: &Ctx, emit: &Emit, path: &str, pull: bool, force: bool) -> Result<Value, String> {
        let abs = registry::absolute(path)?.to_string_lossy().into_owned();
        let progress = |stage: &str, text: &str| emit(EVENT_PROGRESS, json!({ "op": if pull { "pull" } else { "fetch" }, "path": abs, "stage": stage, "text": text }));
        progress("start", "ĹÄ…czenie z sieciÄ… P2Pâ€¦");
        if RepoInfo::load(std::path::Path::new(&abs)).map_err(s)?.is_none() {
            return Err("To repozytorium nie ma jeszcze toĹĽsamoĹ›ci sieciowej: zrĂłb pierwszy commit albo utwĂłrz zaproszenie.".into());
        }
        self.sync_repos(ctx).await?;
        let (repo, handle) = {
            let joined = self.joined.lock().unwrap();
            let j = joined.iter().find(|(k, _)| k.eq_ignore_ascii_case(&abs)).map(|(_, j)| j).ok_or("Repozytorium nie jest udostÄ™pniane w sieci.")?;
            (j.repo.clone(), j.handle.clone())
        };
        progress("peers", "Czekam na zaufanych peerĂłwâ€¦");
        let peers = handle.peers.wait_peers(1, Duration::from_secs(20)).await;
        if peers.is_empty() {
            return Err("Ĺ»aden zaufany peer nie jest teraz poĹ‚Ä…czony (po 20 s).".into());
        }
        progress("fetch", &format!("Pobieranie od {} peer(Ăłw)â€¦", peers.len()));
        let report = fetch(&repo, &peers).await.map_err(s)?;
        let remote: Vec<Value> = report.remote.iter().map(|b| json!({ "peer": b.peer, "branch": b.branch, "tip": b.tip.to_hex()[..12], "relation": relation(&repo, &b.branch, &b.tip) })).collect();
        let updates = if pull { updates_json(&update_branches(&repo, &report, force)) } else { json!([]) };
        progress("done", "Gotowe.");
        let st = report.stats;
        Ok(json!({ "remote": remote, "updates": updates, "errors": report.errors,
            "stats": { "commits": st.commits, "trees": st.trees, "blobs": st.blobs, "chunks": st.chunks, "bytes": st.bytes } }))
    }

    /// `net:clone [invite-or-repo-id, folder, force, [[token, path], ...], timeout-seconds]`.
    async fn clone_cmd(&self, ctx: &Ctx, emit: &Emit, args: &[Value]) -> Result<Value, String> {
        let target = arg_str(args, 0)?;
        let folder = registry::absolute(&arg_str(args, 1)?)?;
        let force = arg_bool(args, 2);
        let roots: Vec<(String, String)> = args
            .get(3)
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|p| Some((p.get(0)?.as_str()?.to_string(), p.get(1)?.as_str()?.to_string()))).collect())
            .unwrap_or_default();
        let timeout = Duration::from_secs(args.get(4).and_then(Value::as_u64).unwrap_or(60).clamp(5, 600));
        let (repo_id, pinned, genesis) = match unhex32(target.trim()) {
            Some(id) => (id, Vec::new(), None),
            None => {
                let invite = Invite::parse(&target).map_err(s)?;
                (invite.repo.ok_or("Ten kod jest zaproszeniem do znajomych, nie do repozytorium.")?, vec![invite.peer_id()], invite.genesis)
            }
        };
        let progress = |stage: &str, text: &str| emit(EVENT_PROGRESS, json!({ "op": "clone", "path": folder.to_string_lossy(), "stage": stage, "text": text }));
        progress("start", "ĹÄ…czenie z sieciÄ… P2Pâ€¦");
        let node = self.ensure_node(ctx).await?;
        progress("peers", "Szukam peera z repozytoriumâ€¦");
        let opts = CloneOptions { folder: folder.clone(), repo_id, pinned, genesis, force, roots, timeout };
        // TODO: byte-level progress needs a callback in p2pvc_net::fetch (it only reports totals at the end).
        progress("fetch", "Pobieranie repozytoriumâ€¦");
        let report = clone_repo(&node, &ctx.home, opts).await.map_err(s)?;
        registry::add(&ctx.home, &folder)?;
        let _ = self.sync_repos(ctx).await;
        progress("done", "Repozytorium pobrane.");
        let st = report.fetch.stats;
        Ok(json!({ "path": folder.to_string_lossy(), "branch": report.branch, "tip": report.tip.to_hex()[..12],
            "updates": updates_json(&report.updates), "errors": report.fetch.errors,
            "stats": { "commits": st.commits, "trees": st.trees, "blobs": st.blobs, "chunks": st.chunks, "bytes": st.bytes } }))
    }
}

impl Default for Net {
    fn default() -> Self {
        Net::new()
    }
}

fn updates_json(updates: &[p2pvc_net::sync::Update]) -> Value {
    json!(updates
        .iter()
        .map(|u| {
            let what = match &u.outcome {
                Ok(Advance::Created) => "created".to_string(),
                Ok(Advance::FastForward) => "fast-forward".to_string(),
                Ok(Advance::UpToDate) => "up-to-date".to_string(),
                Ok(Advance::Diverged { local }) => format!("diverged:{}", &local.to_hex()[..12]),
                Err(why) => format!("error:{why}"),
            };
            json!({ "branch": u.branch, "peer": u.peer, "outcome": what })
        })
        .collect::<Vec<_>>())
}

/// How a fetched remote tip relates to the local branch of the same name.
fn relation(repo: &Repo, branch: &str, tip: &ChunkId) -> &'static str {
    match repo.branch_tip(branch).ok().flatten() {
        None => "new",
        Some(local) if local == *tip => "same",
        Some(local) => match (repo.is_ancestor(&local, tip), repo.is_ancestor(tip, &local)) {
            (Ok(true), _) => "ahead",
            (_, Ok(true)) => "behind",
            _ => "diverged",
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn emit() -> Emit {
        Arc::new(|_, _| {})
    }

    /// Argument validation happens before any network is touched.
    #[test]
    fn clone_validates_arguments_before_connecting() {
        let home = tempfile::tempdir().unwrap();
        let ctx = Ctx { home: home.path().to_path_buf() };
        let net = Arc::new(Net::new());
        let run = |args: Vec<Value>| net.rt.block_on(net.handle(&ctx, &emit(), "net:clone", &args));
        assert!(run(vec![]).is_err());
        assert!(run(vec![json!("notacode"), json!("out")]).is_err());
        let friend = Invite { peer: [1; 32], repo: None, genesis: None }.encode();
        let err = run(vec![json!(friend), json!(home.path().join("out").to_string_lossy())]).unwrap_err();
        assert!(err.contains("znajomych"), "{err}");
        assert!(!home.path().join("out").exists());
        assert!(net.rt.block_on(net.handle(&ctx, &emit(), "net:nope", &[])).is_err());
    }

    #[test]
    fn serve_status_when_stopped() {
        let home = tempfile::tempdir().unwrap();
        let ctx = Ctx { home: home.path().to_path_buf() };
        let net = Net::new();
        let st = net.rt.block_on(net.status(&ctx));
        assert_eq!(st["running"], false);
        assert!(net.online_ids().is_empty());
        assert!(Net::is_net_channel("net:fetch") && !Net::is_net_channel("repo:log"));
    }
}
