//! Content-addressed chunk store.
//!
//! * Files are split with FastCDC (v2020): min 256 KiB, avg 1 MiB, max 4 MiB; a file smaller
//!   than the minimum is a single chunk.
//! * A chunk id is the BLAKE3 hash of the chunk's raw bytes.
//! * Objects live as loose files `<dir>/objects/<2 hex>/<62 hex>`: one format byte
//!   (`0` = raw, `1` = zstd) followed by the payload. Writes go to a temp file and are renamed.
//!
//! The store also holds arbitrary objects (the VCS stores serialized trees and commits here);
//! their id is the hash of their serialized bytes.

use fastcdc::v2020::StreamCDC;
use serde::{de, Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub const MIN_CHUNK: u32 = 256 * 1024;
pub const AVG_CHUNK: u32 = 1024 * 1024;
pub const MAX_CHUNK: u32 = 4 * 1024 * 1024;

const FORMAT_RAW: u8 = 0;
const FORMAT_ZSTD: u8 = 1;
const ZSTD_LEVEL: i32 = 3;

/// Largest decoded object `get` will return. Chunks are at most `MAX_CHUNK`; trees and commits
/// share the store, so the limit is generous. Guards against decompression bombs.
pub const MAX_OBJECT_SIZE: usize = 64 * 1024 * 1024;

/// Streams a zstd payload, failing as soon as the decoded output would exceed `limit` bytes.
fn decode_zstd_limited(payload: &[u8], limit: usize) -> io::Result<Vec<u8>> {
    let decoder = zstd::stream::read::Decoder::new(payload)?;
    let mut out = Vec::new();
    // Read one byte past the limit so an oversized object is detected rather than truncated.
    decoder.take(limit as u64 + 1).read_to_end(&mut out)?;
    if out.len() > limit {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("decoded size exceeds {limit} bytes")));
    }
    Ok(out)
}

/// BLAKE3 hash of an object or chunk.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ChunkId(pub [u8; 32]);

impl ChunkId {
    pub fn of(data: &[u8]) -> Self {
        ChunkId(*blake3::hash(data).as_bytes())
    }

    pub fn to_hex(&self) -> String {
        blake3::Hash::from_bytes(self.0).to_hex().to_string()
    }

    pub fn from_hex(s: &str) -> Option<Self> {
        blake3::Hash::from_hex(s).ok().map(|h| ChunkId(*h.as_bytes()))
    }
}

impl fmt::Display for ChunkId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl fmt::Debug for ChunkId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ChunkId({})", self.to_hex())
    }
}

// Serialized as a 32-byte byte string (compact in CBOR) instead of an array of integers.
impl Serialize for ChunkId {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_bytes(&self.0)
    }
}

impl<'de> Deserialize<'de> for ChunkId {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> de::Visitor<'de> for V {
            type Value = ChunkId;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("32 bytes")
            }
            fn visit_bytes<E: de::Error>(self, v: &[u8]) -> Result<ChunkId, E> {
                <[u8; 32]>::try_from(v).map(ChunkId).map_err(|_| E::invalid_length(v.len(), &self))
            }
        }
        d.deserialize_bytes(V)
    }
}

/// A chunk of a file: its id and length in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChunkRef {
    pub id: ChunkId,
    pub len: u32,
}

pub struct ChunkStore {
    objects: PathBuf,
}

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

impl ChunkStore {
    /// Opens (creating if needed) a store inside `dir`, e.g. `<repo>/.p2pvc`; objects go to `dir/objects`.
    pub fn open(dir: impl AsRef<Path>) -> io::Result<Self> {
        let objects = dir.as_ref().join("objects");
        fs::create_dir_all(&objects)?;
        Ok(ChunkStore { objects })
    }

    fn path_of(&self, id: &ChunkId) -> PathBuf {
        let hex = id.to_hex();
        self.objects.join(&hex[..2]).join(&hex[2..])
    }

    pub fn has(&self, id: &ChunkId) -> bool {
        self.path_of(id).is_file()
    }

    /// Stores `data` and returns its id. Idempotent: an existing object is left untouched.
    pub fn put(&self, data: &[u8]) -> io::Result<ChunkId> {
        let id = ChunkId::of(data);
        let path = self.path_of(&id);
        if path.is_file() {
            return Ok(id);
        }
        let mut payload = vec![FORMAT_ZSTD];
        payload.extend(zstd::encode_all(data, ZSTD_LEVEL)?);
        if payload.len() > data.len() {
            payload = std::iter::once(FORMAT_RAW).chain(data.iter().copied()).collect();
        }
        fs::create_dir_all(path.parent().expect("object path has a parent"))?;
        let tmp = self.objects.join(format!("tmp-{}-{}", std::process::id(), TMP_COUNTER.fetch_add(1, Ordering::Relaxed)));
        File::create(&tmp).and_then(|mut f| f.write_all(&payload))?;
        if let Err(e) = fs::rename(&tmp, &path) {
            let _ = fs::remove_file(&tmp);
            // A concurrent writer may have stored the same object first.
            if !path.is_file() {
                return Err(e);
            }
        }
        Ok(id)
    }

    /// Reads an object and verifies that its hash matches `id`.
    /// Objects decoding to more than [`MAX_OBJECT_SIZE`] bytes are rejected.
    pub fn get(&self, id: &ChunkId) -> io::Result<Vec<u8>> {
        self.get_limited(id, MAX_OBJECT_SIZE)
    }

    /// Like [`get`](Self::get), with an explicit limit on the decoded size.
    fn get_limited(&self, id: &ChunkId, limit: usize) -> io::Result<Vec<u8>> {
        let path = self.path_of(id);
        // A stored object is at most one format byte plus `limit` bytes (raw fallback), so a
        // larger file cannot be valid; reject it before reading it into memory.
        if fs::metadata(&path)?.len() > limit as u64 + 1 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!("object {id}: stored size exceeds limit")));
        }
        let raw = fs::read(&path)?;
        let data = match raw.split_first() {
            Some((&FORMAT_RAW, rest)) if rest.len() <= limit => rest.to_vec(),
            Some((&FORMAT_RAW, _)) => {
                return Err(io::Error::new(io::ErrorKind::InvalidData, format!("object {id}: size exceeds limit")))
            }
            Some((&FORMAT_ZSTD, rest)) => decode_zstd_limited(rest, limit)
                .map_err(|e| io::Error::new(e.kind(), format!("object {id}: {e}")))?,
            _ => return Err(io::Error::new(io::ErrorKind::InvalidData, format!("object {id}: unknown format"))),
        };
        if ChunkId::of(&data) != *id {
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!("object {id}: hash mismatch")));
        }
        Ok(data)
    }

    /// Splits a file into chunks (streaming), stores them, and returns the chunk list.
    pub fn chunk_file(&self, path: impl AsRef<Path>) -> io::Result<Vec<ChunkRef>> {
        Ok(self.chunk_file_hashed(path)?.0)
    }

    /// Like [`chunk_file`](Self::chunk_file), also returning the BLAKE3 hash of the whole file.
    pub fn chunk_file_hashed(&self, path: impl AsRef<Path>) -> io::Result<(Vec<ChunkRef>, ChunkId)> {
        self.chunk_reader(File::open(path)?)
    }

    pub fn chunk_reader<R: Read>(&self, reader: R) -> io::Result<(Vec<ChunkRef>, ChunkId)> {
        let mut whole = blake3::Hasher::new();
        let mut refs = Vec::new();
        for chunk in StreamCDC::new(reader, MIN_CHUNK, AVG_CHUNK, MAX_CHUNK) {
            let chunk = chunk.map_err(|e| io::Error::other(e.to_string()))?;
            whole.update(&chunk.data);
            refs.push(ChunkRef { id: self.put(&chunk.data)?, len: chunk.data.len() as u32 });
        }
        Ok((refs, ChunkId(*whole.finalize().as_bytes())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    /// Deterministic pseudo-random bytes (xorshift), so tests need no extra crate.
    fn random_bytes(len: usize, mut seed: u64) -> Vec<u8> {
        let mut out = Vec::with_capacity(len + 8);
        while out.len() < len {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            out.extend_from_slice(&seed.to_le_bytes());
        }
        out.truncate(len);
        out
    }

    #[test]
    fn put_get_roundtrip_and_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let store = ChunkStore::open(dir.path()).unwrap();
        let data = b"hello hello hello hello".repeat(100);
        let id = store.put(&data).unwrap();
        assert_eq!(id, store.put(&data).unwrap());
        assert!(store.has(&id));
        assert_eq!(store.get(&id).unwrap(), data);
        assert_eq!(ChunkId::from_hex(&id.to_hex()), Some(id));
        // incompressible data falls back to the raw format and still roundtrips
        let rnd = random_bytes(5000, 7);
        assert_eq!(store.get(&store.put(&rnd).unwrap()).unwrap(), rnd);
        assert!(!store.has(&ChunkId::of(b"missing")));
    }

    #[test]
    fn get_detects_corruption() {
        let dir = tempfile::tempdir().unwrap();
        let store = ChunkStore::open(dir.path()).unwrap();
        let id = store.put(b"original").unwrap();
        let hex = id.to_hex();
        let path = dir.path().join("objects").join(&hex[..2]).join(&hex[2..]);
        fs::write(path, [FORMAT_RAW, b'x', b'y']).unwrap();
        assert!(store.get(&id).is_err());
    }

    #[test]
    fn get_rejects_decompression_bomb_and_oversized_raw() {
        let dir = tempfile::tempdir().unwrap();
        let store = ChunkStore::open(dir.path()).unwrap();
        // 10 KiB of zeros compresses to a few bytes but must not decode past a 1 KiB limit.
        let zeros = vec![0u8; 10 * 1024];
        let bomb = zstd::encode_all(&zeros[..], ZSTD_LEVEL).unwrap();
        let id = ChunkId::of(&zeros);
        let path = store.path_of(&id);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, [&[FORMAT_ZSTD][..], &bomb[..]].concat()).unwrap();
        let err = store.get_limited(&id, 1024).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        // The same object is accepted when the limit covers it.
        assert_eq!(store.get_limited(&id, 10 * 1024).unwrap(), zeros);

        // A raw (uncompressed) object above the limit is rejected too.
        let raw_id = ChunkId::of(&zeros);
        let raw_path = store.path_of(&raw_id);
        fs::write(&raw_path, [&[FORMAT_RAW][..], &zeros[..]].concat()).unwrap();
        assert!(store.get_limited(&raw_id, 1024).is_err());
        assert_eq!(store.get_limited(&raw_id, 10 * 1024).unwrap(), zeros);
    }

    #[test]
    fn small_and_empty_files() {
        let dir = tempfile::tempdir().unwrap();
        let store = ChunkStore::open(dir.path().join("s")).unwrap();
        let small = dir.path().join("small");
        fs::write(&small, random_bytes(100_000, 1)).unwrap();
        assert_eq!(store.chunk_file(&small).unwrap().len(), 1);
        let empty = dir.path().join("empty");
        fs::write(&empty, b"").unwrap();
        let (refs, hash) = store.chunk_file_hashed(&empty).unwrap();
        assert!(refs.is_empty());
        assert_eq!(hash, ChunkId::of(b""));
    }

    #[test]
    fn same_content_same_ids_and_whole_hash() {
        let dir = tempfile::tempdir().unwrap();
        let store = ChunkStore::open(dir.path().join("s")).unwrap();
        let data = random_bytes(6 * 1024 * 1024, 3);
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        fs::write(&a, &data).unwrap();
        fs::write(&b, &data).unwrap();
        let (ra, ha) = store.chunk_file_hashed(&a).unwrap();
        let (rb, _) = store.chunk_file_hashed(&b).unwrap();
        assert_eq!(ra, rb);
        assert_eq!(ha, ChunkId::of(&data));
        assert_eq!(ra.iter().map(|r| r.len as usize).sum::<usize>(), data.len());
        assert!(ra.iter().all(|r| r.len <= MAX_CHUNK));
    }

    #[test]
    fn one_byte_insert_changes_few_chunks() {
        let dir = tempfile::tempdir().unwrap();
        let store = ChunkStore::open(dir.path().join("s")).unwrap();
        let old = random_bytes(10 * 1024 * 1024, 11);
        let mut new = old.clone();
        new.insert(5 * 1024 * 1024, 0xAB);
        let (po, pn) = (dir.path().join("old"), dir.path().join("new"));
        fs::write(&po, &old).unwrap();
        fs::write(&pn, &new).unwrap();
        let (ro, rn) = (store.chunk_file(&po).unwrap(), store.chunk_file(&pn).unwrap());
        let old_ids: HashSet<ChunkId> = ro.iter().map(|r| r.id).collect();
        let changed = rn.iter().filter(|r| !old_ids.contains(&r.id)).count();
        assert!(ro.len() >= 4, "expected several chunks, got {}", ro.len());
        assert!((1..=3).contains(&changed), "{changed} of {} chunks changed", rn.len());
    }
}
