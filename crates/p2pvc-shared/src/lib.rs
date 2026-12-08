//! Shared helpers: local path validation, relative-path sanitizing and Windows long-path handling.

pub mod long_path;
pub mod path_guard;
pub mod rel_path;
pub mod windows_names;

pub use rel_path::METADATA_DIR;
