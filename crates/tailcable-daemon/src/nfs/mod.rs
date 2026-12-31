//! Zero-external-dependency pure-Rust ONC-RPC v2 + MOUNTv3 + NFSv3 full read/write server.
//!
//! Designed for TailCable's high-speed macOS Storage Fast-Path (`mount_nfs -o vers=3,tcp,...`):
//! - Pipelined single-port ONC-RPC server multiplexing `MOUNTv3` (`100005`) and `NFSv3` (`100003`)
//! - Strict symlink/traversal sandbox and Windows NTFS safety checks
//! - Bounded LRU open-file cache with explicit handle closure before destructive ops (prevents
//!   Windows `ERROR_SHARING_VIOLATION` / `os error 32`)
//! - Optional bounded RAM virtualization of macOS `.DS_Store` and `._*` AppleDouble files so
//!   Finder drag-and-drop works seamlessly without polluting physical USB drives.

pub mod handle_table;
pub mod server;
pub mod xdr;

pub use server::{serve_nfs_stream, NfsExportState, NfsServerConfig};
