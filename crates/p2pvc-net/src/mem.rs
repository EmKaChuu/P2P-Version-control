//! In-process transport for tests and embedding: two protomux endpoints joined by channels, with no network. The
//! same [`establish`] code runs over it as over a real Noise stream.

use crate::identity::Identity;
use crate::session::{establish, ConnInfo, Hub, RemotePeer};
use crate::Result;
use peeroxide_dht::protomux::{FramedStream, Mux};
use std::io;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

struct Pipe {
    input: mpsc::UnboundedReceiver<Vec<u8>>,
    output: mpsc::UnboundedSender<Vec<u8>>,
}

impl FramedStream for Pipe {
    async fn read_frame(&mut self) -> io::Result<Option<Vec<u8>>> {
        Ok(self.input.recv().await)
    }

    async fn write_frame(&mut self, data: &[u8]) -> io::Result<()> {
        self.output.send(data.to_vec()).map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))
    }
}

/// Two muxes whose frames go straight to each other. Must be called inside a tokio runtime.
pub fn mux_pair() -> (Mux, Mux) {
    let (a_out, b_in) = mpsc::unbounded_channel();
    let (b_out, a_in) = mpsc::unbounded_channel();
    let (a, run_a) = Mux::new(Pipe { input: a_in, output: a_out });
    let (b, run_b) = Mux::new(Pipe { input: b_in, output: b_out });
    tokio::spawn(run_a);
    tokio::spawn(run_b);
    (a, b)
}

/// One side of an in-memory connection.
pub struct Side {
    pub identity: Arc<Identity>,
    pub hub: Arc<dyn Hub>,
    /// Stands in for the node's Noise public key.
    pub transport_key: [u8; 32],
    /// Topics this side looks for (used when it is the initiator).
    pub topics: Vec<[u8; 32]>,
}

/// Connects `initiator` to `acceptor` and runs the handshake on both; returns (initiator's view, acceptor's view).
pub async fn connect(initiator: &Side, acceptor: &Side, timeout: Duration) -> (Result<Arc<RemotePeer>>, Result<Arc<RemotePeer>>) {
    let (ma, mb) = mux_pair();
    let ia = ConnInfo { local_key: initiator.transport_key, remote_key: acceptor.transport_key, is_initiator: true, topic_hints: initiator.topics.clone() };
    let ib = ConnInfo { local_key: acceptor.transport_key, remote_key: initiator.transport_key, is_initiator: false, topic_hints: Vec::new() };
    tokio::join!(
        establish(ma, ia, initiator.identity.clone(), initiator.hub.clone(), timeout),
        establish(mb, ib, acceptor.identity.clone(), acceptor.hub.clone(), timeout),
    )
}
