use crate::error::{Error, Result};
use p2pvc_chunkstore::{ChunkId, ChunkRef};
use serde::{de::DeserializeOwned, Deserialize, Serialize};

const FORMAT_VERSION: u8 = 1;

/// A file: its chunks, total size and the BLAKE3 hash of the whole content.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Blob {
    pub chunks: Vec<ChunkRef>,
    pub size: u64,
    pub hash: ChunkId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    File,
    Dir,
}

/// One tree entry; `id` is a blob id for files and a tree id for directories.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TreeEntry {
    pub name: String,
    pub kind: Kind,
    /// Executable bit (only meaningful on Unix-like systems).
    pub exec: bool,
    pub id: ChunkId,
}

/// A directory: entries sorted by name (byte order).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tree {
    pub entries: Vec<TreeEntry>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Commit {
    pub tree: ChunkId,
    pub parents: Vec<ChunkId>,
    /// Free-form for now; becomes a public key once identities exist.
    pub author: String,
    /// Seconds since the Unix epoch.
    pub time: i64,
    pub message: String,
    /// Hex Ed25519 signature by `author` (a public key in hex) over [`Commit::signing_payload`]; absent on local,
    /// unsigned commits. Part of the serialized commit, so it is part of the commit id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sig: Option<String>,
}

impl Commit {
    /// The bytes that are signed: a domain tag plus the commit serialized without its signature.
    pub fn signing_payload(&self) -> Vec<u8> {
        let mut unsigned = self.clone();
        unsigned.sig = None;
        let mut out = b"p2pvc/commit/v1\0".to_vec();
        out.extend(encode(&unsigned).expect("a commit always serializes"));
        out
    }
}

pub fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    let mut out = vec![FORMAT_VERSION];
    ciborium::into_writer(value, &mut out).map_err(|e| Error::Format(e.to_string()))?;
    Ok(out)
}

pub fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    match bytes.split_first() {
        Some((&FORMAT_VERSION, rest)) => ciborium::from_reader(rest).map_err(|e| Error::Format(e.to_string())),
        _ => Err(Error::Format("unsupported object version".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_roundtrip() {
        let c = Commit { tree: ChunkId::of(b"t"), parents: vec![ChunkId::of(b"p")], author: "me".into(), time: 42, message: "hi".into(), sig: None };
        assert_eq!(decode::<Commit>(&encode(&c).unwrap()).unwrap(), c);
        assert!(decode::<Commit>(&[9, 1, 2]).is_err());
    }
}
