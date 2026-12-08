//! Peer-to-peer transport and sync for p2pvc repositories (stage 4).
//!
//! * [`identity`]: Ed25519 device/user key; [`friends`]: trusted friends; [`invite`]: invite codes;
//!   [`repoinfo`]: repository id and members (`.p2pvcrepo.toml`).
//! * [`proto`], [`session`]: the signed hello and the `p2pvc/sync/1` protomux channel.
//! * [`fetch`]: verified multi-peer object download; [`sync`]: fetch, fast-forward, clone.
//! * [`node`]: the peeroxide swarm; [`mem`]: an in-process transport with the same session code.

pub mod error;
pub mod fetch;
pub mod friends;
pub mod identity;
pub mod invite;
pub mod mem;
pub mod node;
pub mod policy;
pub mod proto;
pub mod repoinfo;
pub mod session;
pub mod sync;
pub mod util;

pub use error::{Error, Result};
