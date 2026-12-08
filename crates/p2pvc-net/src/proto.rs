//! Wire protocol on the protomux channel `p2pvc/sync/1`: one CBOR-encoded [`Msg`] per channel message (type 0).
//!
//! ```text
//! initiator                       acceptor
//!   Hello  ------------------>      (checks topic, signature, admission)
//!          <------------------  Hello
//!   GetRefs ----------------->
//!          <------------------  Refs { signed branch tips }
//!   Probe(ids) -------------->
//!          <------------------  Have(bitmap)
//!   Want(ids) --------------->
//!          <------------------  Obj{id,data} ... / Missing(ids)
//! ```
//! Both sides may send every request.

use p2pvc_chunkstore::ChunkId;
use p2pvc_vcs::LockRecord;
use serde::{de, Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;

pub const PROTOCOL: &str = "p2pvc/sync/1";
pub const PROTOCOL_VERSION: u8 = 1;

/// Most ids in one `Want`.
pub const MAX_WANT: usize = 256;
/// Most ids in one `Probe`.
pub const MAX_PROBE: usize = 8192;
/// Most refs in one `Refs`.
pub const MAX_REFS: usize = 4096;

/// A branch tip as advertised by a peer. The signature only proves WHICH PEER advertised the ref (it binds the
/// announcement to the connection's verified identity, so it cannot be forged by a third party). It does not say
/// that the ref is valid and it need not come from the commit's author: a seed that merely relays history
/// advertises tips it did not write. A ref is valid exactly when the commit it names is signed by its author and
/// the author had the write role (see `roles`), which the fetcher checks for the whole new history.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedRef {
    pub branch: String,
    pub commit: ChunkId,
    /// Hex public key of the advertising peer.
    pub signer: String,
    /// Hex signature over [`ref_payload`].
    pub sig: String,
}

/// A lock release. Signed by `by`, who is either the holder (`owner`) or, to break a lock, an owner of the repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unlock {
    pub path: String,
    /// The holder of the lock being released.
    pub owner: String,
    pub by: String,
    pub time: u64,
    pub sig: String,
}

/// Lock traffic handed to the repository (see `locks`).
#[derive(Clone, Debug, PartialEq)]
pub enum LockEvent {
    Lock(LockRecord),
    Unlock(Unlock),
    /// The sender's complete lock table (sent right after the handshake).
    List(Vec<LockRecord>),
}

/// Most records in one `LockList` message.
pub const MAX_LOCK_LIST: usize = 1000;

pub fn lock_payload(repo_id: &[u8; 32], path: &str, owner: &str, time: u64) -> Vec<u8> {
    [&b"p2pvc/lock/v1\0"[..], repo_id, path.as_bytes(), &[0], owner.as_bytes(), &[0], &time.to_be_bytes()].concat()
}

pub fn unlock_payload(repo_id: &[u8; 32], path: &str, owner: &str, by: &str, time: u64) -> Vec<u8> {
    [&b"p2pvc/unlock/v1\0"[..], repo_id, path.as_bytes(), &[0], owner.as_bytes(), &[0], by.as_bytes(), &[0], &time.to_be_bytes()].concat()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Msg {
    Hello { v: u8, topic: String, id: String, sig: String },
    GetRefs,
    Refs { refs: Vec<SignedRef> },
    Probe { rid: u32, ids: Vec<ChunkId> },
    /// Bit `i` (LSB first in each byte) is set when the sender has `ids[i]` of the probe with this `rid`.
    Have { rid: u32, #[serde(with = "bytes")] bits: Vec<u8> },
    Want { ids: Vec<ChunkId> },
    Obj { id: ChunkId, #[serde(with = "bytes")] data: Vec<u8> },
    Missing { ids: Vec<ChunkId> },
    /// A lock was taken (signed by its owner, so any peer may relay it).
    Lock { lock: LockRecord },
    Unlock { unlock: Unlock },
    /// The sender's whole lock table, at most [`MAX_LOCK_LIST`] records per message.
    LockList { locks: Vec<LockRecord> },
}

pub fn encode(msg: &Msg) -> Vec<u8> {
    let mut out = Vec::new();
    ciborium::into_writer(msg, &mut out).expect("a message always serializes");
    out
}

pub fn decode(bytes: &[u8]) -> Result<Msg, String> {
    ciborium::from_reader(bytes).map_err(|e| format!("bad message: {e}"))
}

/// What a hello signature covers: the topic and both transport (Noise) keys of this very connection, so a hello
/// cannot be replayed on another connection or relayed by a third party.
pub fn hello_payload(topic: &[u8; 32], sender_key: &[u8; 32], receiver_key: &[u8; 32]) -> Vec<u8> {
    [&b"p2pvc/hello/v1\0"[..], topic, sender_key, receiver_key].concat()
}

/// What a ref signature covers: the repository, the branch and the commit it points at.
pub fn ref_payload(repo_id: &[u8; 32], branch: &str, commit: &ChunkId) -> Vec<u8> {
    [&b"p2pvc/ref/v1\0"[..], repo_id, branch.as_bytes(), &[0], &commit.0].concat()
}

pub fn bitmap(flags: &[bool]) -> Vec<u8> {
    let mut out = vec![0u8; flags.len().div_ceil(8)];
    for (i, f) in flags.iter().enumerate() {
        if *f {
            out[i / 8] |= 1 << (i % 8);
        }
    }
    out
}

pub fn unbitmap(bits: &[u8], count: usize) -> Option<Vec<bool>> {
    (bits.len() == count.div_ceil(8)).then(|| (0..count).map(|i| bits[i / 8] >> (i % 8) & 1 == 1).collect())
}

/// Byte strings as CBOR bytes (not arrays of integers).
mod bytes {
    use super::*;

    pub fn serialize<S: Serializer>(v: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_bytes(v)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        struct V;
        impl<'de> de::Visitor<'de> for V {
            type Value = Vec<u8>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a byte string")
            }
            fn visit_bytes<E: de::Error>(self, v: &[u8]) -> Result<Vec<u8>, E> {
                Ok(v.to_vec())
            }
            fn visit_byte_buf<E: de::Error>(self, v: Vec<u8>) -> Result<Vec<u8>, E> {
                Ok(v)
            }
        }
        d.deserialize_byte_buf(V)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_roundtrip() {
        let id = ChunkId::of(b"x");
        let msgs = vec![
            Msg::Hello { v: 1, topic: "t".into(), id: "i".into(), sig: "s".into() },
            Msg::GetRefs,
            Msg::Refs { refs: vec![SignedRef { branch: "main".into(), commit: id, signer: "a".into(), sig: "b".into() }] },
            Msg::Probe { rid: 3, ids: vec![id, id] },
            Msg::Have { rid: 3, bits: vec![0b101] },
            Msg::Want { ids: vec![id] },
            Msg::Obj { id, data: vec![0, 1, 2, 255] },
            Msg::Missing { ids: vec![] },
            Msg::Lock { lock: LockRecord { path: "a.bin".into(), owner: "o".into(), time: 7, sig: "s".into() } },
            Msg::Unlock { unlock: Unlock { path: "a.bin".into(), owner: "o".into(), by: "b".into(), time: 9, sig: "s".into() } },
            Msg::LockList { locks: vec![LockRecord { path: "x".into(), owner: "o".into(), time: 1, sig: "s".into() }] },
        ];
        for m in msgs {
            assert_eq!(decode(&encode(&m)).unwrap(), m);
        }
        // object data is a CBOR byte string: 1 MiB of payload costs about 1 MiB on the wire
        let big = Msg::Obj { id, data: vec![9; 1 << 20] };
        assert!(encode(&big).len() < (1 << 20) + 100);
        assert!(decode(&[0xff, 0x00]).is_err());
    }

    #[test]
    fn bitmaps() {
        let flags = vec![true, false, true, true, false, false, false, false, true];
        let bits = bitmap(&flags);
        assert_eq!(bits.len(), 2);
        assert_eq!(unbitmap(&bits, flags.len()).unwrap(), flags);
        assert!(unbitmap(&bits, 30).is_none());
    }
}
