//! Multi-peer object download (simplified port of Funicular's `fileSwarm.js`): every needed object is verified by
//! its BLAKE3 id before it is stored; peers are asked what they have, the rarest objects go first, and each peer
//! serves several requests at once ([`IN_FLIGHT`]). A peer that sends bytes that do not match the id is dropped.
//!
//! [`Fetcher::fetch_closure`] downloads everything a commit needs: the commit history down to commits already
//! complete locally, then trees, blobs and chunks level by level, so only objects missing locally are transferred.

use crate::identity::verify;
use crate::session::RemotePeer;
use crate::util::is_id;
use crate::{Error, Result};
use p2pvc_chunkstore::{ChunkId, MAX_CHUNK, MAX_OBJECT_SIZE};
use p2pvc_shared::rel_path::{sanitize_rel_path, MAX_DEPTH};
use p2pvc_vcs::{Kind as EntryKind, Repo, MAX_TREE_ENTRIES};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

/// Requests in flight per peer.
pub const IN_FLIGHT: usize = 4;
/// Most objects (or about [`BATCH_BYTES`]) asked for in one request.
const BATCH_COUNT: usize = 64;
const BATCH_BYTES: u64 = 8 * 1024 * 1024;
/// Size assumed for an object whose length is not known in advance (commits, trees, blobs).
const UNKNOWN_SIZE: u64 = 256 * 1024;
const MAX_COMMITS: usize = 1_000_000;
const WAIT_SLICE: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FetchStats {
    pub commits: usize,
    pub trees: usize,
    pub blobs: usize,
    pub chunks: usize,
    /// Object bytes received (decoded).
    pub bytes: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Commit,
    Tree,
    Blob,
    Chunk,
}

#[derive(Clone, Copy)]
struct Item {
    id: ChunkId,
    /// Expected length, when the referencing blob states it.
    len: Option<u32>,
}

type Check = Arc<dyn Fn(&ChunkId, &[u8]) -> std::result::Result<(), String> + Send + Sync>;

#[derive(Default)]
struct State {
    /// Indices of items still to fetch, rarest first.
    todo: Vec<usize>,
    inflight: usize,
    done: usize,
    failed: HashMap<usize, HashSet<usize>>,
    /// An object that is invalid by content (not by transport): the whole fetch is aborted.
    fatal: Option<String>,
    /// Peers that sent bytes not matching an id.
    corrupt: Vec<String>,
}

struct Inner {
    repo: Arc<Repo>,
    peers: Vec<Arc<RemotePeer>>,
    banned: Mutex<Vec<bool>>,
    stats: Mutex<FetchStats>,
}

impl Inner {
    fn is_live(&self, p: usize) -> bool {
        !self.banned.lock().unwrap()[p] && !self.peers[p].is_closed()
    }
}

pub struct Fetcher {
    inner: Arc<Inner>,
    repo: Arc<Repo>,
    peers: Vec<Arc<RemotePeer>>,
    in_flight: usize,
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f).await.map_err(|e| Error::msg(format!("background task failed: {e}")))
}

impl Fetcher {
    pub fn new(repo: Arc<Repo>, peers: Vec<Arc<RemotePeer>>) -> Fetcher {
        let inner = Arc::new(Inner { repo: repo.clone(), peers: peers.clone(), banned: Mutex::new(vec![false; peers.len()]), stats: Mutex::new(FetchStats::default()) });
        Fetcher { inner, repo, peers, in_flight: IN_FLIGHT }
    }

    pub fn stats(&self) -> FetchStats {
        *self.inner.stats.lock().unwrap()
    }

    fn is_live(&self, p: usize) -> bool {
        self.inner.is_live(p)
    }

    fn ban(&self, p: usize) {
        self.inner.banned.lock().unwrap()[p] = true;
    }

    fn live_count(&self) -> usize {
        (0..self.peers.len()).filter(|p| self.is_live(*p)).count()
    }

    /// Downloads everything needed to have `tip` and its history locally, then marks the commits complete.
    pub async fn fetch_closure(&self, tip: &ChunkId) -> Result<()> {
        if self.repo.is_complete(tip) {
            return Ok(());
        }
        // 1. commits down to ones already complete
        let mut new_commits: Vec<ChunkId> = Vec::new();
        let mut roots: Vec<ChunkId> = Vec::new();
        let mut seen: HashSet<ChunkId> = HashSet::new();
        let mut frontier = vec![*tip];
        while !frontier.is_empty() {
            let repo = self.repo.clone();
            let ids: Vec<ChunkId> = std::mem::take(&mut frontier).into_iter().filter(|id| seen.insert(*id)).collect();
            let (ids, missing) = blocking(move || {
                let ids: Vec<ChunkId> = ids.into_iter().filter(|id| !repo.is_complete(id)).collect();
                let missing: Vec<Item> = ids.iter().filter(|id| !repo.has_object(id)).map(|id| Item { id: *id, len: None }).collect();
                (ids, missing)
            })
            .await?;
            if !missing.is_empty() {
                self.fetch_set(missing, Kind::Commit, Arc::new(check_commit)).await?;
            }
            let repo = self.repo.clone();
            let commits = blocking(move || ids.iter().map(|id| repo.read_commit(id).map(|c| (*id, c))).collect::<std::result::Result<Vec<_>, _>>()).await??;
            for (id, c) in commits {
                if new_commits.len() >= MAX_COMMITS {
                    return Err(Error::peer("history has too many commits"));
                }
                new_commits.push(id);
                roots.push(c.tree);
                frontier.extend(c.parents);
            }
        }

        // 2. trees, level by level; files collect their blobs
        let mut blob_ids: Vec<ChunkId> = Vec::new();
        let mut blob_seen: HashSet<ChunkId> = HashSet::new();
        let mut tree_seen: HashSet<ChunkId> = HashSet::new();
        let mut level: Vec<ChunkId> = roots.into_iter().filter(|t| tree_seen.insert(*t)).collect();
        let mut budget = MAX_TREE_ENTRIES;
        let mut depth = 0;
        while !level.is_empty() {
            depth += 1;
            if depth > MAX_DEPTH + 2 {
                return Err(Error::peer("tree too deep"));
            }
            let repo = self.repo.clone();
            let ids = level.clone();
            let missing: Vec<Item> = blocking(move || ids.iter().filter(|id| !repo.has_object(id)).map(|id| Item { id: *id, len: None }).collect()).await?;
            if !missing.is_empty() {
                self.fetch_set(missing, Kind::Tree, Arc::new(check_tree)).await?;
            }
            let repo = self.repo.clone();
            let ids = std::mem::take(&mut level);
            let trees = blocking(move || ids.iter().map(|id| repo.read_tree(id)).collect::<std::result::Result<Vec<_>, _>>()).await??;
            for tree in trees {
                for e in tree.entries {
                    budget = budget.checked_sub(1).ok_or_else(|| Error::peer("tree has too many entries"))?;
                    match e.kind {
                        EntryKind::File => {
                            if blob_seen.insert(e.id) {
                                blob_ids.push(e.id);
                            }
                        }
                        EntryKind::Dir => {
                            if tree_seen.insert(e.id) {
                                level.push(e.id);
                            }
                        }
                    }
                }
            }
        }

        // 3. blobs, then the chunks they list
        let repo = self.repo.clone();
        let ids = blob_ids.clone();
        let missing: Vec<Item> = blocking(move || ids.iter().filter(|id| !repo.has_object(id)).map(|id| Item { id: *id, len: None }).collect()).await?;
        if !missing.is_empty() {
            self.fetch_set(missing, Kind::Blob, Arc::new(check_blob)).await?;
        }
        let repo = self.repo.clone();
        let chunks: Vec<Item> = blocking(move || -> Result<Vec<Item>> {
            let mut lens: HashMap<ChunkId, u32> = HashMap::new();
            let mut order = Vec::new();
            for id in &blob_ids {
                for c in repo.read_blob(id)?.chunks {
                    match lens.insert(c.id, c.len) {
                        None => order.push(c.id),
                        Some(old) if old != c.len => return Err(Error::peer("blobs disagree about a chunk length")),
                        Some(_) => {}
                    }
                }
            }
            Ok(order.into_iter().filter(|id| !repo.has_object(id)).map(|id| Item { id, len: Some(lens[&id]) }).collect())
        })
        .await??;
        if !chunks.is_empty() {
            self.fetch_set(chunks, Kind::Chunk, Arc::new(|_: &ChunkId, _: &[u8]| Ok(()))).await?;
        }

        let repo = self.repo.clone();
        blocking(move || new_commits.iter().try_for_each(|id| repo.mark_complete(id))).await??;
        Ok(())
    }

    /// Fetches objects that are missing locally from the live peers and stores them.
    async fn fetch_set(&self, items: Vec<Item>, kind: Kind, check: Check) -> Result<()> {
        let total = items.len();
        // availability: who has what
        let ids: Vec<ChunkId> = items.iter().map(|i| i.id).collect();
        let probes = {
            let mut tasks = Vec::new();
            for p in 0..self.peers.len() {
                if !self.is_live(p) {
                    continue;
                }
                let peer = self.peers[p].clone();
                let ids = ids.clone();
                tasks.push((p, tokio::spawn(async move { peer.probe(&ids).await })));
            }
            let mut out = Vec::new();
            for (p, t) in tasks {
                match t.await {
                    Ok(Ok(flags)) => out.push((p, flags)),
                    _ => self.ban(p),
                }
            }
            out
        };
        let mut holders: Vec<Vec<usize>> = vec![Vec::new(); total];
        for (p, flags) in probes {
            for (i, has) in flags.into_iter().enumerate() {
                if has {
                    holders[i].push(p);
                }
            }
        }
        if let Some(i) = holders.iter().position(|h| h.is_empty()) {
            let n = holders.iter().filter(|h| h.is_empty()).count();
            return Err(Error::peer(format!("{n} needed object(s) are not available from any connected peer (first: {})", items[i].id)));
        }
        // rarest first, ties in the original order
        let mut order: Vec<usize> = (0..total).collect();
        order.sort_by_key(|&i| holders[i].len());

        let state = Arc::new(Mutex::new(State { todo: order, ..State::default() }));
        let notify = Arc::new(Notify::new());
        let shared = Arc::new((items, holders));
        let mut tasks = tokio::task::JoinSet::new();
        for p in 0..self.peers.len() {
            if !self.is_live(p) {
                continue;
            }
            for _ in 0..self.in_flight {
                let ctx = WorkerCtx {
                    inner: self.inner.clone(),
                    p,
                    shared: shared.clone(),
                    state: state.clone(),
                    notify: notify.clone(),
                    check: check.clone(),
                    kind,
                };
                tasks.spawn(worker(ctx));
            }
        }
        while tasks.join_next().await.is_some() {}
        let st = state.lock().unwrap();
        if let Some(why) = &st.fatal {
            return Err(Error::peer(why.clone()));
        }
        if st.done < total {
            let mut msg = format!("could only fetch {} of {} object(s)", st.done, total);
            if !st.corrupt.is_empty() {
                msg.push_str(&format!("; dropped peer(s) that sent corrupt data: {}", st.corrupt.join(", ")));
            }
            if self.live_count() == 0 {
                msg.push_str("; no live peers left");
            }
            return Err(Error::peer(msg));
        }
        Ok(())
    }

}

struct WorkerCtx {
    inner: Arc<Inner>,
    p: usize,
    shared: Arc<(Vec<Item>, Vec<Vec<usize>>)>,
    state: Arc<Mutex<State>>,
    notify: Arc<Notify>,
    check: Check,
    kind: Kind,
}

fn commit_check_error(why: impl std::fmt::Display) -> String {
    format!("rejected commit: {why}")
}

/// Network commits must be signed by their author, whose id is the author field.
fn check_commit(id: &ChunkId, bytes: &[u8]) -> std::result::Result<(), String> {
    let commit = Repo::decode_commit(bytes).map_err(|e| commit_check_error(format!("{id}: {e}")))?;
    let Some(sig) = commit.sig.as_deref() else { return Err(commit_check_error(format!("{id} is not signed"))) };
    if !is_id(&commit.author) {
        return Err(commit_check_error(format!("{id} has an author that is not a public key")));
    }
    if !verify(&commit.author, &commit.signing_payload(), sig) {
        return Err(commit_check_error(format!("{id} has an invalid signature")));
    }
    Ok(())
}

fn check_tree(id: &ChunkId, bytes: &[u8]) -> std::result::Result<(), String> {
    let tree = Repo::decode_tree(bytes).map_err(|e| format!("rejected tree {id}: {e}"))?;
    if tree.entries.len() > MAX_TREE_ENTRIES {
        return Err(format!("rejected tree {id}: too many entries"));
    }
    for e in &tree.entries {
        match sanitize_rel_path(&e.name) {
            Some((n, segs)) if segs.len() == 1 && n == e.name => {}
            _ => return Err(format!("rejected tree {id}: unsafe path {:?}", e.name)),
        }
    }
    Ok(())
}

fn check_blob(id: &ChunkId, bytes: &[u8]) -> std::result::Result<(), String> {
    let blob = Repo::decode_blob(bytes).map_err(|e| format!("rejected blob {id}: {e}"))?;
    let mut total: u64 = 0;
    for c in &blob.chunks {
        if c.len == 0 || c.len > MAX_CHUNK {
            return Err(format!("rejected blob {id}: bad chunk length {}", c.len));
        }
        total += u64::from(c.len);
    }
    if total != blob.size {
        return Err(format!("rejected blob {id}: size {} does not match its chunks ({total})", blob.size));
    }
    Ok(())
}

impl WorkerCtx {
    fn ban(&self) {
        self.inner.banned.lock().unwrap()[self.p] = true;
    }

    /// Takes the next batch this peer can serve (rarest first).
    fn take_batch(&self) -> Batch {
        let mut st = self.state.lock().unwrap();
        if st.fatal.is_some() {
            return Batch::Stop;
        }
        let (items, holders) = &*self.shared;
        let mut picked = Vec::new();
        let mut bytes = 0u64;
        let mut keep = Vec::with_capacity(st.todo.len());
        let todo = std::mem::take(&mut st.todo);
        for i in todo {
            let serves = picked.len() < BATCH_COUNT && bytes < BATCH_BYTES && holders[i].contains(&self.p) && !st.failed.get(&i).is_some_and(|f| f.contains(&self.p));
            if serves {
                bytes += items[i].len.map_or(UNKNOWN_SIZE, u64::from);
                picked.push(i);
            } else {
                keep.push(i);
            }
        }
        st.todo = keep;
        if !picked.is_empty() {
            st.inflight += picked.len();
            return Batch::Work(picked);
        }
        if st.inflight == 0 {
            Batch::Stop
        } else {
            Batch::Wait
        }
    }

    fn give_back(&self, failed: &[usize], finished: usize, fatal: Option<String>) {
        let mut st = self.state.lock().unwrap();
        for &i in failed {
            st.failed.entry(i).or_default().insert(self.p);
            st.todo.push(i);
        }
        st.inflight -= failed.len() + finished;
        st.done += finished;
        if let (Some(why), None) = (fatal, &st.fatal) {
            st.fatal = Some(why);
        }
        drop(st);
        self.notify.notify_waiters();
    }
}

enum Batch {
    Work(Vec<usize>),
    Wait,
    Stop,
}

async fn worker(ctx: WorkerCtx) {
    let (items, _) = &*ctx.shared;
    let peer = ctx.inner.peers[ctx.p].clone();
    loop {
        if !ctx.inner.is_live(ctx.p) {
            return;
        }
        let batch = match ctx.take_batch() {
            Batch::Stop => return,
            Batch::Wait => {
                let wake = ctx.notify.notified();
                tokio::pin!(wake);
                wake.as_mut().enable();
                let _ = tokio::time::timeout(WAIT_SLICE, wake).await;
                continue;
            }
            Batch::Work(b) => b,
        };
        let ids: Vec<ChunkId> = batch.iter().map(|&i| items[i].id).collect();
        let reply = match peer.want(&ids).await {
            Ok(r) => r,
            Err(_) => {
                // The connection is unusable: hand everything back and stop serving from this peer.
                ctx.ban();
                ctx.give_back(&batch, 0, None);
                return;
            }
        };
        let mut failed = Vec::new();
        let mut finished = 0usize;
        let mut fatal = None;
        let mut corrupt = false;
        for (&i, data) in batch.iter().zip(reply) {
            let item = items[i];
            let Some(data) = data else {
                failed.push(i);
                continue;
            };
            if ChunkId::of(&data) != item.id || data.len() > MAX_OBJECT_SIZE || item.len.is_some_and(|l| l as usize != data.len()) {
                corrupt = true;
                failed.push(i);
                continue;
            }
            if let Err(why) = (ctx.check)(&item.id, &data) {
                fatal = Some(why);
                failed.push(i);
                continue;
            }
            let repo = ctx.inner.repo.clone();
            let len = data.len() as u64;
            let stored = tokio::task::spawn_blocking(move || repo.put_object(&data)).await;
            match stored {
                Ok(Ok(id)) if id == item.id => {
                    finished += 1;
                    count(&ctx, len);
                }
                _ => {
                    fatal.get_or_insert_with(|| format!("could not store object {}", item.id));
                    failed.push(i);
                }
            }
        }
        if corrupt {
            {
                let mut st = ctx.state.lock().unwrap();
                st.corrupt.push(crate::identity::short_id(&peer.id));
            }
            ctx.ban();
        }
        ctx.give_back(&failed, finished, fatal);
        if corrupt {
            return;
        }
    }
}

fn count(ctx: &WorkerCtx, bytes: u64) {
    let mut s = ctx.inner.stats.lock().unwrap();
    s.bytes += bytes;
    match ctx.kind {
        Kind::Commit => s.commits += 1,
        Kind::Tree => s.trees += 1,
        Kind::Blob => s.blobs += 1,
        Kind::Chunk => s.chunks += 1,
    }
}
