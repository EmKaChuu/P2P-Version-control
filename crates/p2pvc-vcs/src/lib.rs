//! Local version control: snapshots of a folder stored in a content-addressed chunk store.
//!
//! Layout inside the working folder:
//! ```text
//! .p2pvc/objects/..          loose objects (chunks, blobs, trees, commits), see p2pvc-chunkstore
//! .p2pvc/refs/heads/<name>   branch tips (hex commit id)
//! .p2pvc/HEAD                "ref: refs/heads/<name>" or a bare commit id (detached)
//! .p2pvc/index               scan cache: path -> (size, mtime, blob id)
//! ```
//! Objects are serialized as CBOR (`ciborium`) behind a one-byte format version; ids are the
//! BLAKE3 hash of those bytes. Empty directories and symlinks are not tracked.

mod attributes;
mod checkout;
mod error;
mod index;
mod locks;
mod merge;
mod merge3;
mod objects;
mod refs;
mod repo;
mod scan;
mod sync;
mod text;

pub use attributes::{Attributes, FileAttrs};
pub use error::{Error, Result};
pub use locks::{LockRecord, MAX_LOCKS};
pub use merge::{MergeConflict, MergeOutcome, Side};
pub use merge3::{has_markers, merge3, Merged};
pub use objects::{Blob, Commit, Kind, Tree, TreeEntry};
pub use p2pvc_chunkstore::{ChunkId, ChunkRef};
pub use refs::Head;
pub use repo::{Repo, Status, MAX_TREE_ENTRIES};
pub use scan::ScanStats;
pub use sync::Advance;
pub use text::is_text;
