//! Path mapping: makes absolute paths inside project files independent of the device.
//!
//! * [`roots`]: token declarations (`.p2pvcroots.toml`, versioned) and the per-device mapping (`.p2pvc/local/roots.toml`).
//! * [`detect`]: finds absolute paths in text and records their style.
//! * [`rewrite`]: commit-time canonicalization (`D:\proj\a.txt` -> `{PROJECT}/a.txt`) and checkout-time expansion
//!   back into the original style; see the module docs for the token syntax.
//! * [`mapper::PathMapper`]: bytes-level entry point for the version control layer.
//! * [`binary`]: report-only scanning of binaries plus the per-format [`binary::BinaryHandler`] registry.
//! * [`suggest`], [`missing`], [`report`]: root suggestions, missing-file finder, folder reports.

pub mod binary;
pub mod detect;
mod encoding;
mod error;
pub mod mapper;
pub mod missing;
pub mod report;
pub mod rewrite;
pub mod roots;
pub mod suggest;

pub use binary::{BinaryHandler, HandlerRegistry, StringEncoding};
pub use detect::{detect, Escaping, PathKind, PathSpan, PathStyle, Quote, Separator};
pub use error::{Error, Result};
pub use mapper::{PathMapper, MAX_MAPPED_SIZE};
pub use missing::{Candidate, Confidence, FileIndex, Wanted};
pub use report::{scan_folder, FileReport, FolderReport, PathRef};
pub use rewrite::{canonicalize_str, expand_str, Canonicalized, Expanded, Rewrite, Skipped};
pub use roots::{add_search_dir, declare_root, DECL_FILE, is_valid_token, preset_local_root, set_local_root, RootInfo, RootMap, RootPath, RootPrefix, PROJECT};
pub use suggest::{suggest_roots, Suggestion};
