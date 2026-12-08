//! The network node: one peeroxide swarm (HyperDHT discovery, Noise streams, UDP holepunching) that joins the
//! topic of each repository and runs [`establish`] on every connection. Port of the minimal parts of Funicular's
//! `node.rs`/`peer.rs`, without chat, groups, invites or presence.

use crate::identity::Identity;
use crate::policy::repo_topic;
use crate::session::{establish, Admit, ConnInfo, Hub, Provider, RemotePeer, RepoCtx, HANDSHAKE_TIMEOUT};
use crate::{Error, Result};
use peeroxide::{spawn, JoinOpts, SwarmConfig, SwarmHandle};
use peeroxide_dht::protomux::Mux;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

/// Verified, still connected peers of one repository.
#[derive(Default)]
pub struct PeerSet {
    map: Mutex<HashMap<String, Arc<RemotePeer>>>,
    changed: Notify,
}

impl PeerSet {
    fn add(&self, peer: Arc<RemotePeer>) {
        let old = self.map.lock().unwrap().insert(peer.id.clone(), peer);
        // A second connection of the same peer replaces the first.
        if let Some(old) = old {
            old.close();
        }
        self.changed.notify_waiters();
    }

    pub fn peers(&self) -> Vec<Arc<RemotePeer>> {
        let mut map = self.map.lock().unwrap();
        map.retain(|_, p| !p.is_closed());
        let mut list: Vec<_> = map.values().cloned().collect();
        list.sort_by(|a, b| a.id.cmp(&b.id));
        list
    }

    /// Waits until at least `n` peers are connected (or `timeout` passes) and returns whoever is there.
    pub async fn wait_peers(&self, n: usize, timeout: Duration) -> Vec<Arc<RemotePeer>> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let peers = self.peers();
            if peers.len() >= n || tokio::time::Instant::now() >= deadline {
                return peers;
            }
            let slice = (deadline - tokio::time::Instant::now()).min(Duration::from_millis(500));
            let _ = tokio::time::timeout(slice, notified).await;
        }
    }

    /// Waits for the next peer connection after this call.
    pub async fn next_change(&self, timeout: Duration) {
        let _ = tokio::time::timeout(timeout, self.changed.notified()).await;
    }
}

#[derive(Default)]
struct Repos(Mutex<HashMap<[u8; 32], Arc<RepoCtx>>>);

impl Hub for Repos {
    fn resolve(&self, topic: &[u8; 32]) -> Option<Arc<RepoCtx>> {
        self.0.lock().unwrap().get(topic).cloned()
    }
}

pub struct Node {
    swarm: SwarmHandle,
    identity: Arc<Identity>,
    repos: Arc<Repos>,
    _task: tokio::task::JoinHandle<()>,
}

/// A repository joined on a node.
pub struct RepoHandle {
    pub repo_id: [u8; 32],
    pub topic: [u8; 32],
    pub peers: Arc<PeerSet>,
}

impl Node {
    pub async fn start(identity: Arc<Identity>, mut config: SwarmConfig) -> Result<Node> {
        // As in Funicular: no LAN shortcut (two firewalled peers on one network do connect by holepunching).
        config.local_connection = false;
        let (_dht_task, swarm, mut connections) = spawn(config).await.map_err(|e| Error::msg(format!("cannot start the network: {e}")))?;
        let local_key = swarm.key_pair().public_key;
        let repos = Arc::new(Repos::default());
        let hub: Arc<dyn Hub> = repos.clone();
        let id = identity.clone();
        let task = tokio::spawn(async move {
            while let Some(conn) = connections.recv().await {
                let info = ConnInfo { local_key, remote_key: *conn.remote_public_key(), is_initiator: conn.is_initiator, topic_hints: conn.topics.clone() };
                let stream = conn.peer.stream;
                let (mux, run) = Mux::new(stream);
                tokio::spawn(run);
                let (id, hub) = (id.clone(), hub.clone());
                tokio::spawn(async move {
                    if let Err(e) = establish(mux, info, id, hub, HANDSHAKE_TIMEOUT).await {
                        if std::env::var_os("P2PVC_DEBUG").is_some() {
                            eprintln!("connection dropped: {e}");
                        }
                    }
                });
            }
        });
        Ok(Node { swarm, identity, repos, _task: task })
    }

    pub fn identity(&self) -> &Arc<Identity> {
        &self.identity
    }

    /// Joins a repository: announces and looks up its topic. `provider` is what this node serves (`None`: fetch only).
    pub async fn join(&self, repo_id: [u8; 32], admit: Arc<dyn Admit>, provider: Option<Arc<dyn Provider>>) -> Result<RepoHandle> {
        let topic = repo_topic(&repo_id);
        let peers = Arc::new(PeerSet::default());
        let sink = peers.clone();
        let ctx = Arc::new(RepoCtx { topic, repo_id, admit, provider, on_peer: Box::new(move |p| sink.add(p)) });
        self.repos.0.lock().unwrap().insert(topic, ctx);
        self.swarm.join(topic, JoinOpts::default()).await.map_err(|e| Error::msg(format!("cannot join the repository topic: {e}")))?;
        let _ = self.swarm.flush().await;
        Ok(RepoHandle { repo_id, topic, peers })
    }

    /// Leaves the repository's topic and closes its connections (they belong to the handle that joined it).
    pub async fn leave(&self, handle: &RepoHandle) {
        self.repos.0.lock().unwrap().remove(&handle.topic);
        for peer in handle.peers.peers() {
            peer.close();
        }
        let _ = self.swarm.leave(handle.topic).await;
    }

    pub async fn shutdown(self) {
        let _ = self.swarm.destroy().await;
    }
}

/// Swarm settings: the public HyperDHT bootstrap, or the nodes in `P2PVC_BOOTSTRAP` (comma-separated `host:port`).
pub fn swarm_config() -> SwarmConfig {
    let mut config = SwarmConfig::with_public_bootstrap();
    if let Some(list) = std::env::var("P2PVC_BOOTSTRAP").ok().filter(|v| !v.trim().is_empty()) {
        config.dht.dht.bootstrap = list.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    }
    config
}

/// Settings for an isolated DHT on this machine (tests): the given bootstrap nodes on 127.0.0.1, no public network.
pub fn local_swarm_config(bootstrap: Vec<String>) -> SwarmConfig {
    let mut config = SwarmConfig::default();
    config.dht = local_dht(bootstrap);
    config
}

/// A HyperDHT node config that stays on 127.0.0.1 (a bootstrap or participant of a local test network).
pub fn local_dht(bootstrap: Vec<String>) -> peeroxide_dht::hyperdht::HyperDhtConfig {
    let mut dht = peeroxide_dht::rpc::DhtConfig::default();
    dht.bootstrap = bootstrap;
    dht.port = 0;
    dht.host = "127.0.0.1".into();
    dht.firewalled = false;
    dht.ephemeral = Some(false);
    let mut config = peeroxide_dht::hyperdht::HyperDhtConfig::default();
    config.dht = dht;
    config
}
