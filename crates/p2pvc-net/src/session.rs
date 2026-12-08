//! One connection: the signed hello (bound to the transport keys), admission, and then request/response traffic
//! on the protomux channel `p2pvc/sync/1`. A connected peer is a [`RemotePeer`] handle (client side: refs, probe,
//! want) while the same connection answers the peer's requests from the repository's [`Provider`] (server side).

use crate::identity::{verify, Identity};
use crate::proto::{self, LockEvent, Msg, SignedRef, Unlock, MAX_LOCK_LIST, MAX_PROBE, MAX_REFS, MAX_WANT, PROTOCOL, PROTOCOL_VERSION};
use p2pvc_vcs::LockRecord;
use crate::util::{hex, unhex32};
use crate::{Error, Result};
use p2pvc_chunkstore::{ChunkId, MAX_OBJECT_SIZE};
use p2pvc_shared::rel_path::sanitize_rel_path;
use peeroxide_dht::protomux::{Channel, ChannelEvent, Mux};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(20);
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// Decides whether a peer (by its verified public id) may talk to a repository.
pub trait Admit: Send + Sync {
    fn admit(&self, peer_id: &str) -> std::result::Result<(), String>;
}

impl<F: Fn(&str) -> std::result::Result<(), String> + Send + Sync> Admit for F {
    fn admit(&self, peer_id: &str) -> std::result::Result<(), String> {
        self(peer_id)
    }
}

/// The repository data this node serves.
pub trait Provider: Send + Sync {
    /// Local branch tips.
    fn refs(&self) -> Vec<(String, ChunkId)>;
    fn has(&self, id: &ChunkId) -> bool;
    /// The object's bytes, `None` when missing or unreadable.
    fn get(&self, id: &ChunkId) -> Option<Vec<u8>>;
    /// The lock table sent to every new peer (default: none).
    fn lock_list(&self) -> Vec<LockRecord> {
        Vec::new()
    }
    /// Lock traffic from the verified peer `from`; the implementation checks signatures and roles (default: ignored).
    fn on_lock_event(&self, _repo_id: &[u8; 32], _from: &str, _event: LockEvent) {}
}

/// A repository this node takes part in.
pub struct RepoCtx {
    pub topic: [u8; 32],
    pub repo_id: [u8; 32],
    pub admit: Arc<dyn Admit>,
    /// `None`: this node only fetches (it answers every request with "nothing").
    pub provider: Option<Arc<dyn Provider>>,
    /// Called with each newly verified peer.
    pub on_peer: Box<dyn Fn(Arc<RemotePeer>) + Send + Sync>,
}

pub trait Hub: Send + Sync {
    fn resolve(&self, topic: &[u8; 32]) -> Option<Arc<RepoCtx>>;
}

/// The transport facts a hello is bound to.
#[derive(Clone, Debug)]
pub struct ConnInfo {
    pub local_key: [u8; 32],
    pub remote_key: [u8; 32],
    pub is_initiator: bool,
    /// Topics the swarm found the peer under (initiator side).
    pub topic_hints: Vec<[u8; 32]>,
}

enum Out {
    Msg(Msg),
    Close,
}

#[derive(Default)]
struct Pending {
    refs: Vec<oneshot::Sender<Vec<SignedRef>>>,
    have: HashMap<u32, oneshot::Sender<Vec<u8>>>,
    objs: HashMap<ChunkId, Vec<oneshot::Sender<Option<Vec<u8>>>>>,
}

/// A verified peer on an open connection.
pub struct RemotePeer {
    /// Hex public key.
    pub id: String,
    repo_id: [u8; 32],
    out: mpsc::UnboundedSender<Out>,
    pending: Arc<Mutex<Pending>>,
    next_rid: AtomicU32,
    closed: Arc<AtomicBool>,
}

/// A branch name usable as a ref: safe relative path without dot-prefixed segments.
pub fn valid_branch(name: &str) -> bool {
    sanitize_rel_path(name).is_some_and(|(n, segs)| n == name && !segs.iter().any(|s| s.starts_with('.')))
}

/// Checks the signature of every ref entry; all must be signed by `peer_id` for this repository.
pub fn verify_refs(peer_id: &str, repo_id: &[u8; 32], refs: &[SignedRef]) -> Result<Vec<(String, ChunkId)>> {
    if refs.len() > MAX_REFS {
        return Err(Error::peer("too many refs"));
    }
    let mut out = Vec::with_capacity(refs.len());
    for r in refs {
        if !valid_branch(&r.branch) {
            return Err(Error::peer(format!("invalid branch name in refs: {:?}", r.branch)));
        }
        if r.signer != peer_id || !verify(&r.signer, &proto::ref_payload(repo_id, &r.branch, &r.commit), &r.sig) {
            return Err(Error::peer(format!("invalid signature on ref {}", r.branch)));
        }
        out.push((r.branch.clone(), r.commit));
    }
    Ok(out)
}

async fn await_reply<T>(rx: oneshot::Receiver<T>) -> Result<T> {
    match tokio::time::timeout(REQUEST_TIMEOUT, rx).await {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(_)) => Err(Error::peer("connection closed")),
        Err(_) => Err(Error::peer("request timed out")),
    }
}

impl RemotePeer {
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed) || self.out.is_closed()
    }

    pub fn close(&self) {
        let _ = self.out.send(Out::Close);
    }

    fn send(&self, msg: Msg) -> Result<()> {
        self.out.send(Out::Msg(msg)).map_err(|_| Error::peer("connection closed"))
    }

    /// The peer's branch tips, with every signature verified.
    pub async fn refs(&self) -> Result<Vec<(String, ChunkId)>> {
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().refs.push(tx);
        self.send(Msg::GetRefs)?;
        let refs = await_reply(rx).await?;
        verify_refs(&self.id, &self.repo_id, &refs)
    }

    /// Tells the peer that a lock was taken (the record is signed by its owner).
    pub fn send_lock(&self, lock: &LockRecord) -> Result<()> {
        self.send(Msg::Lock { lock: lock.clone() })
    }

    /// Tells the peer that a lock was released or broken.
    pub fn send_unlock(&self, unlock: &Unlock) -> Result<()> {
        self.send(Msg::Unlock { unlock: unlock.clone() })
    }

    /// Which of `ids` the peer has.
    pub async fn probe(&self, ids: &[ChunkId]) -> Result<Vec<bool>> {
        let mut out = Vec::with_capacity(ids.len());
        for batch in ids.chunks(MAX_PROBE) {
            let rid = self.next_rid.fetch_add(1, Ordering::Relaxed);
            let (tx, rx) = oneshot::channel();
            self.pending.lock().unwrap().have.insert(rid, tx);
            self.send(Msg::Probe { rid, ids: batch.to_vec() })?;
            let bits = await_reply(rx).await?;
            out.extend(proto::unbitmap(&bits, batch.len()).ok_or_else(|| Error::peer("malformed availability bitmap"))?);
        }
        Ok(out)
    }

    /// Requests objects (at most [`MAX_WANT`] at once, no duplicates). The bytes are NOT verified here: the caller
    /// must check each against its id.
    pub async fn want(&self, ids: &[ChunkId]) -> Result<Vec<Option<Vec<u8>>>> {
        if ids.len() > MAX_WANT {
            return Err(Error::msg("too many objects in one request"));
        }
        let mut waiting = Vec::with_capacity(ids.len());
        {
            let mut pending = self.pending.lock().unwrap();
            for id in ids {
                let (tx, rx) = oneshot::channel();
                pending.objs.entry(*id).or_default().push(tx);
                waiting.push(rx);
            }
        }
        let sent = self.send(Msg::Want { ids: ids.to_vec() });
        let result = match sent {
            Ok(()) => {
                let mut out = Vec::with_capacity(ids.len());
                let mut failed = None;
                for rx in waiting {
                    match await_reply(rx).await {
                        Ok(v) => out.push(v),
                        Err(e) => {
                            failed = Some(e);
                            break;
                        }
                    }
                }
                failed.map_or(Ok(out), Err)
            }
            Err(e) => Err(e),
        };
        if result.is_err() {
            let mut pending = self.pending.lock().unwrap();
            pending.objs.retain(|_, v| {
                v.retain(|s| !s.is_closed());
                !v.is_empty()
            });
        }
        result
    }
}

/// The next protocol message of the channel.
async fn recv_msg(chan: &mut Channel) -> Result<Msg> {
    loop {
        match chan.recv().await {
            Some(ChannelEvent::Message { message_type: 0, data }) => return proto::decode(&data).map_err(Error::Peer),
            Some(ChannelEvent::Closed { .. }) | None => return Err(Error::peer("connection closed during the handshake")),
            Some(_) => {}
        }
    }
}

fn send_msg(chan: &Channel, msg: &Msg) -> Result<()> {
    chan.send(0, &proto::encode(msg)).map_err(|e| Error::peer(e.to_string()))
}

/// Checks a peer's hello and returns the peer's id. `topic` is the topic both sides agreed on.
fn check_hello(msg: Msg, topic: &[u8; 32], info: &ConnInfo, own_id: &str) -> Result<String> {
    let Msg::Hello { v, topic: t, id, sig } = msg else { return Err(Error::peer("expected a hello")) };
    if v != PROTOCOL_VERSION {
        return Err(Error::peer(format!("unsupported protocol version {v}")));
    }
    if t != hex(topic) {
        return Err(Error::peer("the peer is in another repository"));
    }
    let id = id.to_ascii_lowercase();
    // The peer signed with its local key as sender and our local key as receiver.
    if unhex32(&id).is_none() || !verify(&id, &proto::hello_payload(topic, &info.remote_key, &info.local_key), &sig) {
        return Err(Error::peer("invalid identity signature in hello"));
    }
    if id == own_id {
        return Err(Error::peer("connected to ourselves"));
    }
    Ok(id)
}

fn hello(identity: &Identity, topic: &[u8; 32], info: &ConnInfo) -> Msg {
    Msg::Hello {
        v: PROTOCOL_VERSION,
        topic: hex(topic),
        id: identity.id(),
        sig: identity.sign(&proto::hello_payload(topic, &info.local_key, &info.remote_key)),
    }
}

async fn handshake(chan: &mut Channel, info: &ConnInfo, identity: &Identity, hub: &dyn Hub) -> Result<(Arc<RepoCtx>, String)> {
    let own = identity.id();
    if info.is_initiator {
        let ctx = info.topic_hints.iter().find_map(|t| hub.resolve(t)).ok_or_else(|| Error::peer("no shared repository topic"))?;
        send_msg(chan, &hello(identity, &ctx.topic, info))?;
        let peer = check_hello(recv_msg(chan).await?, &ctx.topic, info, &own)?;
        ctx.admit.admit(&peer).map_err(|why| Error::peer(format!("refused {peer}: {why}")))?;
        Ok((ctx, peer))
    } else {
        let first = recv_msg(chan).await?;
        let Msg::Hello { topic, .. } = &first else { return Err(Error::peer("expected a hello")) };
        let topic: [u8; 32] = unhex32(topic).ok_or_else(|| Error::peer("malformed topic"))?;
        let ctx = hub.resolve(&topic).ok_or_else(|| Error::peer("unknown repository"))?;
        let peer = check_hello(first, &topic, info, &own)?;
        // Refuse before answering: a stranger learns nothing, not even that we know the repository.
        ctx.admit.admit(&peer).map_err(|why| Error::peer(format!("refused {peer}: {why}")))?;
        send_msg(chan, &hello(identity, &topic, info))?;
        Ok((ctx, peer))
    }
}

/// Runs the handshake on a new connection and, when the peer is admitted, starts serving it. The returned handle
/// is also passed to the repository's `on_peer`.
pub async fn establish(mux: Mux, info: ConnInfo, identity: Arc<Identity>, hub: Arc<dyn Hub>, timeout: Duration) -> Result<Arc<RemotePeer>> {
    let mut chan = mux.create_channel(PROTOCOL, None, None).await.map_err(|e| Error::peer(e.to_string()))?;
    let step = async {
        chan.wait_opened().await.map_err(|e| Error::peer(e.to_string()))?;
        handshake(&mut chan, &info, &identity, hub.as_ref()).await
    };
    let (ctx, peer_id) = match tokio::time::timeout(timeout, step).await {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => {
            chan.close();
            return Err(e);
        }
        Err(_) => {
            chan.close();
            return Err(Error::peer("handshake timed out"));
        }
    };
    let (out, out_rx) = mpsc::unbounded_channel();
    let pending = Arc::new(Mutex::new(Pending::default()));
    let closed = Arc::new(AtomicBool::new(false));
    let peer = Arc::new(RemotePeer { id: peer_id, repo_id: ctx.repo_id, out: out.clone(), pending: pending.clone(), next_rid: AtomicU32::new(1), closed: closed.clone() });
    let id = peer.id.clone();
    tokio::spawn(run(chan, mux, out_rx, out, pending, closed, ctx.clone(), identity, id));
    (ctx.on_peer)(peer.clone());
    Ok(peer)
}

#[allow(clippy::too_many_arguments)]
async fn run(
    mut chan: Channel,
    _mux: Mux,
    mut out_rx: mpsc::UnboundedReceiver<Out>,
    out: mpsc::UnboundedSender<Out>,
    pending: Arc<Mutex<Pending>>,
    closed: Arc<AtomicBool>,
    ctx: Arc<RepoCtx>,
    identity: Arc<Identity>,
    peer_id: String,
) {
    // Every new peer learns our locks right away.
    if let Some(provider) = ctx.provider.clone() {
        let out = out.clone();
        tokio::task::spawn_blocking(move || {
            for chunk in provider.lock_list().chunks(MAX_LOCK_LIST) {
                let _ = out.send(Out::Msg(Msg::LockList { locks: chunk.to_vec() }));
            }
        });
    }
    loop {
        tokio::select! {
            event = chan.recv() => match event {
                Some(ChannelEvent::Message { message_type: 0, data }) => {
                    let Ok(msg) = proto::decode(&data) else { break };
                    if !handle(msg, &pending, &out, &ctx, &identity, &peer_id) {
                        break;
                    }
                }
                Some(ChannelEvent::Closed { .. }) | None => break,
                Some(_) => {}
            },
            next = out_rx.recv() => match next {
                Some(Out::Msg(m)) => {
                    if chan.send(0, &proto::encode(&m)).is_err() {
                        break;
                    }
                }
                Some(Out::Close) | None => break,
            },
        }
    }
    closed.store(true, Ordering::Relaxed);
    chan.close();
    // Dropping the waiting senders wakes every requester with "connection closed".
    *pending.lock().unwrap() = Pending::default();
}

/// Handles one incoming message; `false` ends the connection (protocol violation).
fn handle(msg: Msg, pending: &Arc<Mutex<Pending>>, out: &mpsc::UnboundedSender<Out>, ctx: &Arc<RepoCtx>, identity: &Arc<Identity>, peer_id: &str) -> bool {
    let lock_event = |event: LockEvent| {
        if let Some(provider) = ctx.provider.clone() {
            let (repo_id, from) = (ctx.repo_id, peer_id.to_string());
            tokio::task::spawn_blocking(move || provider.on_lock_event(&repo_id, &from, event));
        }
    };
    match msg {
        Msg::Lock { lock } => lock_event(LockEvent::Lock(lock)),
        Msg::Unlock { unlock } => lock_event(LockEvent::Unlock(unlock)),
        Msg::LockList { locks } => {
            if locks.len() > MAX_LOCK_LIST {
                return false;
            }
            lock_event(LockEvent::List(locks));
        }
        Msg::GetRefs => {
            let refs = ctx.provider.as_ref().map(|p| p.refs()).unwrap_or_default();
            let signed = refs
                .into_iter()
                .take(MAX_REFS)
                .map(|(branch, commit)| {
                    let sig = identity.sign(&proto::ref_payload(&ctx.repo_id, &branch, &commit));
                    SignedRef { branch, commit, signer: identity.id(), sig }
                })
                .collect();
            let _ = out.send(Out::Msg(Msg::Refs { refs: signed }));
        }
        Msg::Probe { rid, ids } => {
            if ids.len() > MAX_PROBE {
                return false;
            }
            match ctx.provider.clone() {
                Some(provider) => {
                    let out = out.clone();
                    tokio::task::spawn_blocking(move || {
                        let flags: Vec<bool> = ids.iter().map(|id| provider.has(id)).collect();
                        let _ = out.send(Out::Msg(Msg::Have { rid, bits: proto::bitmap(&flags) }));
                    });
                }
                None => {
                    let _ = out.send(Out::Msg(Msg::Have { rid, bits: proto::bitmap(&vec![false; ids.len()]) }));
                }
            }
        }
        Msg::Want { ids } => {
            if ids.len() > MAX_WANT {
                return false;
            }
            match ctx.provider.clone() {
                Some(provider) => {
                    let out = out.clone();
                    tokio::task::spawn_blocking(move || {
                        let mut missing = Vec::new();
                        for id in ids {
                            match provider.get(&id).filter(|d| d.len() <= MAX_OBJECT_SIZE) {
                                Some(data) => {
                                    let _ = out.send(Out::Msg(Msg::Obj { id, data }));
                                }
                                None => missing.push(id),
                            }
                        }
                        if !missing.is_empty() {
                            let _ = out.send(Out::Msg(Msg::Missing { ids: missing }));
                        }
                    });
                }
                None => {
                    let _ = out.send(Out::Msg(Msg::Missing { ids }));
                }
            }
        }
        Msg::Refs { refs } => {
            for waiter in std::mem::take(&mut pending.lock().unwrap().refs) {
                let _ = waiter.send(refs.clone());
            }
        }
        Msg::Have { rid, bits } => {
            if let Some(waiter) = pending.lock().unwrap().have.remove(&rid) {
                let _ = waiter.send(bits);
            }
        }
        Msg::Obj { id, data } => {
            if data.len() > MAX_OBJECT_SIZE {
                return false;
            }
            // Unsolicited objects find no waiter and are dropped.
            let waiters = pending.lock().unwrap().objs.remove(&id).unwrap_or_default();
            for waiter in waiters {
                let _ = waiter.send(Some(data.clone()));
            }
        }
        Msg::Missing { ids } => {
            let mut pending = pending.lock().unwrap();
            for id in ids {
                for waiter in pending.objs.remove(&id).unwrap_or_default() {
                    let _ = waiter.send(None);
                }
            }
        }
        Msg::Hello { .. } => return false,
    }
    true
}

/// A hub over a fixed list of repositories.
pub struct StaticHub(pub Vec<Arc<RepoCtx>>);

impl Hub for StaticHub {
    fn resolve(&self, topic: &[u8; 32]) -> Option<Arc<RepoCtx>> {
        self.0.iter().find(|c| &c.topic == topic).cloned()
    }
}
