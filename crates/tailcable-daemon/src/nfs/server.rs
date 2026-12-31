//! Pipelined ONC-RPC v2 + MOUNTv3 + NFSv3 full read/write server implementation.

use std::collections::HashMap;
use std::fs::{File, FileTimes, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};

use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, Semaphore};
use tokio_util::sync::CancellationToken;
use tracing::{debug, trace, warn};

use crate::nfs::handle_table::{
    is_macos_junk_name, validate_component_name, HandleTable, HandleTarget, NfsExportTopology,
    ROOT_FILEID,
};
use crate::nfs::xdr::{
    access3, create_mode, encode_rpc_accepted_reply, encode_rpc_prog_mismatch,
    encode_rpc_version_mismatch, fsinfo_props, ftype3, mount_proc, mount_stat, nfs_proc, nfs_stat,
    read_rpc_record, stable_how, write_rpc_record_unflushed, xdr_padded_len, CallerCred, Fattr3,
    NfsTime3, RpcCallHeader, Sattr3, SetTime3, WccAttr, WccData, XdrError, XdrReader, XdrWriter,
    ACCEPT_GARBAGE_ARGS, ACCEPT_PROC_UNAVAIL, ACCEPT_PROG_UNAVAIL, ACCEPT_SUCCESS, AUTH_NONE,
    AUTH_UNIX, MOUNT_V3, NFS3_COOKIEVERFSIZE, NFS3_CREATEVERFSIZE, NFS3_FHSIZE, NFS3_WRITEVERFSIZE,
    NFS_V3, PROG_MOUNT, PROG_NFS, RPC_VERSION,
};
use crate::webdav::WebDavExportRoot;
use crate::{DaemonError, Result};

/// Maximum single NFSv3 READ/WRITE transfer size (128 KiB — matches macOS `rsize=131072,wsize=131072`).
const MAX_IO_BYTES: u32 = 131_072;
/// Preferred `READDIR` / `READDIRPLUS` chunk size (32 KiB).
const PREFERRED_READDIR_BYTES: u32 = 32_768;
/// Maximum concurrent in-flight ONC-RPC requests per TCP stream.
const MAX_CONCURRENT_RPCS: usize = 16;
/// Reply writer channel depth.
const REPLY_CHANNEL_CAPACITY: usize = 32;
/// Maximum number of open `std::fs::File` descriptors retained in the per-export LRU cache.
const MAX_OPEN_FILE_CACHE: usize = 16;

/// Configuration for the embedded pure-Rust NFSv3 server.
#[derive(Debug, Clone)]
pub struct NfsServerConfig {
    /// Virtualize newly created macOS `.DS_Store` and `._*` AppleDouble files in RAM
    /// so Finder drag-and-drop never errors (-36) and physical Windows USB drives stay clean.
    pub virtualize_macos_junk: bool,
}

impl Default for NfsServerConfig {
    fn default() -> Self {
        Self {
            virtualize_macos_junk: true,
        }
    }
}

struct CachedFileEntry {
    file: Arc<StdMutex<Option<File>>>,
    last_used: u64,
}

struct OpenFileCacheInner {
    clock: u64,
    entries: HashMap<(u64, bool), CachedFileEntry>,
}

/// Bounded LRU cache of open `std::fs::File` handles (`cap = 16`).
///
/// Wrapping each handle in `Arc<StdMutex<Option<File>>>` lets destructive operations
/// (`REMOVE`, `RMDIR`, `RENAME`, `SETATTR(size)`) and `clear_open_handles()` explicitly close
/// the underlying OS handle synchronously before mutating the path — preventing Windows
/// `ERROR_SHARING_VIOLATION` (`os error 32`).
struct OpenFileCache {
    inner: StdMutex<OpenFileCacheInner>,
}

impl OpenFileCache {
    fn new() -> Self {
        Self {
            inner: StdMutex::new(OpenFileCacheInner {
                clock: 0,
                entries: HashMap::new(),
            }),
        }
    }

    fn get_or_open(
        &self,
        fileid: u64,
        writable: bool,
        path: &Path,
    ) -> io::Result<Arc<StdMutex<Option<File>>>> {
        {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.clock = guard.clock.wrapping_add(1);
            let now = guard.clock;
            if let Some(entry) = guard.entries.get_mut(&(fileid, writable)) {
                entry.last_used = now;
                return Ok(Arc::clone(&entry.file));
            }
        }

        let file = OpenOptions::new().read(true).write(writable).open(path)?;
        let shared = Arc::new(StdMutex::new(Some(file)));

        let evicted = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.clock = guard.clock.wrapping_add(1);
            let now = guard.clock;
            let mut evicted_arc = None;
            if guard.entries.len() >= MAX_OPEN_FILE_CACHE
                && !guard.entries.contains_key(&(fileid, writable))
            {
                if let Some(oldest_key) = guard
                    .entries
                    .iter()
                    .min_by_key(|(_, e)| e.last_used)
                    .map(|(&k, _)| k)
                {
                    if let Some(old) = guard.entries.remove(&oldest_key) {
                        evicted_arc = Some(old.file);
                    }
                }
            }
            guard.entries.insert(
                (fileid, writable),
                CachedFileEntry {
                    file: Arc::clone(&shared),
                    last_used: now,
                },
            );
            evicted_arc
        };

        if let Some(arc) = evicted {
            close_cached_arc(&arc);
        }

        Ok(shared)
    }

    fn get_existing(&self, fileid: u64, writable: bool) -> Option<Arc<StdMutex<Option<File>>>> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.clock = guard.clock.wrapping_add(1);
        let now = guard.clock;
        let entry = guard.entries.get_mut(&(fileid, writable))?;
        entry.last_used = now;
        Some(Arc::clone(&entry.file))
    }

    fn evict_fileid(&self, fileid: u64) {
        let removed = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut out = Vec::with_capacity(2);
            if let Some(e) = guard.entries.remove(&(fileid, false)) {
                out.push(e.file);
            }
            if let Some(e) = guard.entries.remove(&(fileid, true)) {
                out.push(e.file);
            }
            out
        };
        for arc in removed {
            close_cached_arc(&arc);
        }
    }

    fn evict_fileids(&self, fileids: &[u64]) {
        if fileids.is_empty() {
            return;
        }
        let removed = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut out = Vec::new();
            for &id in fileids {
                if let Some(e) = guard.entries.remove(&(id, false)) {
                    out.push(e.file);
                }
                if let Some(e) = guard.entries.remove(&(id, true)) {
                    out.push(e.file);
                }
            }
            out
        };
        for arc in removed {
            close_cached_arc(&arc);
        }
    }

    fn clear_all(&self) {
        let removed: Vec<Arc<StdMutex<Option<File>>>> = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.entries.drain().map(|(_, e)| e.file).collect()
        };
        for arc in removed {
            close_cached_arc(&arc);
        }
    }
}

fn close_cached_arc(arc: &Arc<StdMutex<Option<File>>>) {
    let mut guard = arc.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let _ = guard.take();
}

/// Shared export state held across concurrent ONC-RPC connections for a single mounted USB slot.
pub struct NfsExportState {
    handles: HandleTable,
    writeverf: [u8; NFS3_WRITEVERFSIZE],
    open_files: OpenFileCache,
}

impl NfsExportState {
    /// Construct a new NFSv3 export state backed by `export_root`.
    pub fn new(export_root: WebDavExportRoot, config: NfsServerConfig) -> Result<Self> {
        let topology = NfsExportTopology::from_webdav_root(&export_root)?;
        let mut gen_bytes = [0u8; 8];
        getrandom::getrandom(&mut gen_bytes)
            .map_err(|err| DaemonError::InvalidConfig(format!("getrandom failed: {err}")))?;
        let session_gen = u64::from_be_bytes(gen_bytes) | 1;

        let mut writeverf = [0u8; NFS3_WRITEVERFSIZE];
        getrandom::getrandom(&mut writeverf)
            .map_err(|err| DaemonError::InvalidConfig(format!("getrandom failed: {err}")))?;

        let handles = HandleTable::new(session_gen, topology, config.virtualize_macos_junk);
        Ok(Self {
            handles,
            writeverf,
            open_files: OpenFileCache::new(),
        })
    }

    /// Human-readable display name of the exported volume/label.
    pub fn display_name(&self) -> &str {
        self.handles.topology().display_name()
    }

    /// Immediately close all cached OS file descriptors (e.g. before detaching/ejecting a USB drive).
    pub fn clear_open_handles(&self) {
        self.open_files.clear_all();
    }

    fn cookieverf(&self) -> [u8; NFS3_COOKIEVERFSIZE] {
        self.handles.session_gen().to_be_bytes()
    }
}

/// Serve pipelined ONC-RPC v2 (MOUNTv3 + NFSv3) traffic over `stream` until EOF or `cancel`.
pub async fn serve_nfs_stream<S>(
    state: Arc<NfsExportState>,
    stream: S,
    cancel: CancellationToken,
) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut reader, mut writer) = tokio::io::split(stream);
    let (reply_tx, mut reply_rx) = mpsc::channel::<Vec<u8>>(REPLY_CHANNEL_CAPACITY);
    let writer_cancel = cancel.clone();

    let writer_task = tokio::spawn(async move {
        loop {
            let first = tokio::select! {
                biased;
                _ = writer_cancel.cancelled() => break,
                msg = reply_rx.recv() => match msg {
                    Some(m) => m,
                    None => break,
                },
            };
            if let Err(err) = write_rpc_record_unflushed(&mut writer, &first).await {
                debug!(error = %err, "NFSv3 reply write error");
                break;
            }
            // Coalesce immediately ready pipelined replies before flushing to minimize syscalls.
            while let Ok(next) = reply_rx.try_recv() {
                if let Err(err) = write_rpc_record_unflushed(&mut writer, &next).await {
                    debug!(error = %err, "NFSv3 coalesced reply write error");
                    return;
                }
            }
            if let Err(err) = writer.flush().await {
                debug!(error = %err, "NFSv3 reply flush error");
                break;
            }
        }
    });

    let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_RPCS));

    loop {
        let permit = tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            res = Arc::clone(&sem).acquire_owned() => match res {
                Ok(p) => p,
                Err(_) => break,
            },
        };

        let record = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                drop(permit);
                break;
            }
            res = read_rpc_record(&mut reader) => match res {
                Ok(Some(rec)) => rec,
                Ok(None) => {
                    drop(permit);
                    break;
                }
                Err(err) => {
                    debug!(error = %err, "NFSv3 RPC record read terminated");
                    drop(permit);
                    break;
                }
            },
        };

        let state_bg = Arc::clone(&state);
        let tx_bg = reply_tx.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let reply =
                tokio::task::spawn_blocking(move || dispatch_rpc_record(&state_bg, &record))
                    .await
                    .ok()
                    .flatten();
            if let Some(bytes) = reply {
                let _ = tx_bg.send(bytes).await;
            }
        });
    }

    drop(reply_tx);
    let _ = writer_task.await;
    Ok(())
}

/// Dispatch a single decoded ONC-RPC v2 TCP record to MOUNTv3 or NFSv3.
fn dispatch_rpc_record(state: &NfsExportState, record: &[u8]) -> Option<Vec<u8>> {
    let mut reader = XdrReader::new(record);
    let hdr = match reader.read_rpc_call_header() {
        Ok(h) => h,
        Err(err) => {
            warn!(error = ?err, len = record.len(), "malformed ONC-RPC call header");
            return None;
        }
    };

    if hdr.rpcvers != RPC_VERSION {
        return Some(encode_rpc_version_mismatch(hdr.xid));
    }

    trace!(
        xid = format_args!("0x{:08x}", hdr.xid),
        prog = hdr.prog,
        vers = hdr.vers,
        proc = hdr.proc_num,
        uid = hdr.cred.uid,
        gid = hdr.cred.gid,
        "dispatching ONC-RPC call"
    );

    match hdr.prog {
        PROG_MOUNT => {
            if hdr.vers != MOUNT_V3 {
                return Some(encode_rpc_prog_mismatch(hdr.xid, MOUNT_V3, MOUNT_V3));
            }
            Some(dispatch_mount_v3(state, &hdr, &mut reader))
        }
        PROG_NFS => {
            if hdr.vers != NFS_V3 {
                return Some(encode_rpc_prog_mismatch(hdr.xid, NFS_V3, NFS_V3));
            }
            Some(dispatch_nfs_v3(state, &hdr, &mut reader))
        }
        _ => Some(encode_rpc_accepted_reply(hdr.xid, ACCEPT_PROG_UNAVAIL, &[])),
    }
}

fn dispatch_mount_v3(
    state: &NfsExportState,
    hdr: &RpcCallHeader,
    r: &mut XdrReader<'_>,
) -> Vec<u8> {
    match hdr.proc_num {
        mount_proc::NULL => encode_rpc_accepted_reply(hdr.xid, ACCEPT_SUCCESS, &[]),
        mount_proc::MNT => {
            let dirpath = match r.read_string(4096) {
                Ok(p) => p,
                Err(_) => return encode_rpc_accepted_reply(hdr.xid, ACCEPT_GARBAGE_ARGS, &[]),
            };
            let mut w = XdrWriter::with_capacity(48);
            if dirpath.contains('\0')
                || dirpath.split('/').any(|seg| seg == "..")
                || dirpath.contains('\\')
            {
                w.write_u32(mount_stat::MNT3ERR_ACCES);
                return encode_rpc_accepted_reply(hdr.xid, ACCEPT_SUCCESS, &w.into_vec());
            }
            // Accept "/" or "/<display_seg>" mapped directly to export root.
            w.write_u32(mount_stat::MNT3_OK);
            w.write_opaque(&state.handles.root_fh());
            // Auth flavors supported: AUTH_NONE (0) and AUTH_UNIX (1).
            w.write_u32(2);
            w.write_u32(AUTH_NONE);
            w.write_u32(AUTH_UNIX);
            encode_rpc_accepted_reply(hdr.xid, ACCEPT_SUCCESS, &w.into_vec())
        }
        mount_proc::DUMP => {
            let mut w = XdrWriter::with_capacity(4);
            w.write_bool(false);
            encode_rpc_accepted_reply(hdr.xid, ACCEPT_SUCCESS, &w.into_vec())
        }
        mount_proc::UMNT => {
            let _ = r.read_string(4096);
            encode_rpc_accepted_reply(hdr.xid, ACCEPT_SUCCESS, &[])
        }
        mount_proc::UMNTALL => encode_rpc_accepted_reply(hdr.xid, ACCEPT_SUCCESS, &[]),
        mount_proc::EXPORT => {
            let mut w = XdrWriter::with_capacity(32);
            w.write_bool(true);
            w.write_string("/");
            w.write_bool(false); // no group restriction (world/loopback export)
            w.write_bool(false); // end of export list
            encode_rpc_accepted_reply(hdr.xid, ACCEPT_SUCCESS, &w.into_vec())
        }
        _ => encode_rpc_accepted_reply(hdr.xid, ACCEPT_PROC_UNAVAIL, &[]),
    }
}

fn dispatch_nfs_v3(state: &NfsExportState, hdr: &RpcCallHeader, r: &mut XdrReader<'_>) -> Vec<u8> {
    let body_res: std::result::Result<Vec<u8>, XdrError> = match hdr.proc_num {
        nfs_proc::NULL => Ok(Vec::new()),
        nfs_proc::GETATTR => handle_getattr(state, hdr.cred, r),
        nfs_proc::SETATTR => handle_setattr(state, hdr.cred, r),
        nfs_proc::LOOKUP => handle_lookup(state, hdr.cred, r),
        nfs_proc::ACCESS => handle_access(state, hdr.cred, r),
        nfs_proc::READLINK => handle_readlink(state, hdr.cred, r),
        nfs_proc::READ => handle_read(state, hdr.cred, r),
        nfs_proc::WRITE => handle_write(state, hdr.cred, r),
        nfs_proc::CREATE => handle_create(state, hdr.cred, r),
        nfs_proc::MKDIR => handle_mkdir(state, hdr.cred, r),
        nfs_proc::SYMLINK => handle_unsupported_dirop(state, hdr.cred, r),
        nfs_proc::MKNOD => handle_unsupported_dirop(state, hdr.cred, r),
        nfs_proc::REMOVE => handle_remove(state, hdr.cred, r),
        nfs_proc::RMDIR => handle_rmdir(state, hdr.cred, r),
        nfs_proc::RENAME => handle_rename(state, hdr.cred, r),
        nfs_proc::LINK => handle_unsupported_link(state, hdr.cred, r),
        nfs_proc::READDIR => handle_readdir(state, hdr.cred, r),
        nfs_proc::READDIRPLUS => handle_readdirplus(state, hdr.cred, r),
        nfs_proc::FSSTAT => handle_fsstat(state, hdr.cred, r),
        nfs_proc::FSINFO => handle_fsinfo(state, hdr.cred, r),
        nfs_proc::PATHCONF => handle_pathconf(state, hdr.cred, r),
        nfs_proc::COMMIT => handle_commit(state, hdr.cred, r),
        _ => return encode_rpc_accepted_reply(hdr.xid, ACCEPT_PROC_UNAVAIL, &[]),
    };

    match body_res {
        Ok(body) => encode_rpc_accepted_reply(hdr.xid, ACCEPT_SUCCESS, &body),
        Err(_) => encode_rpc_accepted_reply(hdr.xid, ACCEPT_GARBAGE_ARGS, &[]),
    }
}

// ---------------------------------------------------------------------------
// Attribute & error mapping helpers
// ---------------------------------------------------------------------------

fn io_err_to_nfs3(err: &io::Error) -> u32 {
    match err.kind() {
        io::ErrorKind::NotFound => return nfs_stat::NFS3ERR_NOENT,
        io::ErrorKind::PermissionDenied => return nfs_stat::NFS3ERR_ACCES,
        io::ErrorKind::AlreadyExists => return nfs_stat::NFS3ERR_EXIST,
        io::ErrorKind::InvalidInput => return nfs_stat::NFS3ERR_INVAL,
        io::ErrorKind::NotADirectory => return nfs_stat::NFS3ERR_NOTDIR,
        io::ErrorKind::IsADirectory => return nfs_stat::NFS3ERR_ISDIR,
        io::ErrorKind::DirectoryNotEmpty => return nfs_stat::NFS3ERR_NOTEMPTY,
        io::ErrorKind::ReadOnlyFilesystem => return nfs_stat::NFS3ERR_ROFS,
        io::ErrorKind::StorageFull => return nfs_stat::NFS3ERR_NOSPC,
        io::ErrorKind::FileTooLarge => return nfs_stat::NFS3ERR_FBIG,
        io::ErrorKind::InvalidFilename => return nfs_stat::NFS3ERR_NAMETOOLONG,
        _ => {}
    }

    #[cfg(unix)]
    if let Some(code) = err.raw_os_error() {
        return match code {
            libc::ENOENT => nfs_stat::NFS3ERR_NOENT,
            libc::EACCES => nfs_stat::NFS3ERR_ACCES,
            libc::EPERM => nfs_stat::NFS3ERR_PERM,
            libc::EEXIST => nfs_stat::NFS3ERR_EXIST,
            libc::EXDEV => nfs_stat::NFS3ERR_XDEV,
            libc::ENOTDIR => nfs_stat::NFS3ERR_NOTDIR,
            libc::EISDIR => nfs_stat::NFS3ERR_ISDIR,
            libc::EINVAL => nfs_stat::NFS3ERR_INVAL,
            libc::EFBIG => nfs_stat::NFS3ERR_FBIG,
            libc::ENOSPC => nfs_stat::NFS3ERR_NOSPC,
            libc::EROFS => nfs_stat::NFS3ERR_ROFS,
            libc::ENAMETOOLONG => nfs_stat::NFS3ERR_NAMETOOLONG,
            libc::ENOTEMPTY => nfs_stat::NFS3ERR_NOTEMPTY,
            _ => nfs_stat::NFS3ERR_IO,
        };
    }

    #[cfg(windows)]
    if let Some(code) = err.raw_os_error() {
        return match code {
            2 | 3 => nfs_stat::NFS3ERR_NOENT, // ERROR_FILE_NOT_FOUND / PATH_NOT_FOUND
            5 => nfs_stat::NFS3ERR_ACCES,     // ERROR_ACCESS_DENIED
            19 => nfs_stat::NFS3ERR_ROFS,     // ERROR_WRITE_PROTECT
            80 | 183 => nfs_stat::NFS3ERR_EXIST, // ERROR_FILE_EXISTS / ALREADY_EXISTS
            112 => nfs_stat::NFS3ERR_NOSPC,   // ERROR_DISK_FULL
            145 => nfs_stat::NFS3ERR_NOTEMPTY, // ERROR_DIR_NOT_EMPTY
            206 => nfs_stat::NFS3ERR_NAMETOOLONG, // ERROR_FILENAME_EXCED_RANGE
            267 => nfs_stat::NFS3ERR_NOTDIR,  // ERROR_DIRECTORY
            _ => nfs_stat::NFS3ERR_IO,
        };
    }

    nfs_stat::NFS3ERR_IO
}

fn metadata_to_fattr3(
    meta: &std::fs::Metadata,
    fileid: u64,
    fsid: u64,
    cred: CallerCred,
) -> Fattr3 {
    let ft = meta.file_type();
    let (ftype, mode, nlink, size) = if ft.is_dir() {
        (ftype3::NF3DIR, 0o755u32, 2u32, meta.len().max(4096))
    } else if ft.is_symlink() {
        (ftype3::NF3LNK, 0o777u32, 1u32, meta.len())
    } else {
        #[cfg(unix)]
        let file_mode = {
            use std::os::unix::fs::PermissionsExt;
            if (meta.permissions().mode() & 0o100) != 0 {
                0o755u32
            } else {
                0o644u32
            }
        };
        #[cfg(not(unix))]
        let file_mode = 0o644u32;
        (ftype3::NF3REG, file_mode, 1u32, meta.len())
    };

    let used = if size == 0 {
        0
    } else {
        size.div_ceil(4096) * 4096
    };

    let mtime = meta
        .modified()
        .map(NfsTime3::from_system_time)
        .unwrap_or_else(|_| NfsTime3::now());
    let atime = meta
        .accessed()
        .map(NfsTime3::from_system_time)
        .unwrap_or(mtime);

    #[cfg(unix)]
    let ctime = {
        use std::os::unix::fs::MetadataExt;
        let secs = meta.ctime();
        let nsecs = meta.ctime_nsec();
        if secs >= 0 && nsecs >= 0 {
            NfsTime3 {
                seconds: u32::try_from(secs).unwrap_or(u32::MAX),
                nseconds: u32::try_from(nsecs).unwrap_or(0).min(999_999_999),
            }
        } else {
            mtime
        }
    };
    #[cfg(not(unix))]
    let ctime = mtime;

    Fattr3 {
        ftype,
        mode,
        nlink,
        uid: cred.uid,
        gid: cred.gid,
        size,
        used,
        rdev1: 0,
        rdev2: 0,
        fsid,
        fileid,
        atime,
        mtime,
        ctime,
    }
}

fn virtual_multi_root_fattr3(state: &NfsExportState, cred: CallerCred) -> Fattr3 {
    let now = NfsTime3::now();
    let nlink = (2 + state.handles.topology().all_volumes().len()) as u32;
    Fattr3 {
        ftype: ftype3::NF3DIR,
        mode: 0o555,
        nlink,
        uid: cred.uid,
        gid: cred.gid,
        size: 4096,
        used: 4096,
        rdev1: 0,
        rdev2: 0,
        fsid: state.handles.fsid(),
        fileid: ROOT_FILEID,
        atime: now,
        mtime: now,
        ctime: now,
    }
}

fn stat_target(
    state: &NfsExportState,
    fileid: u64,
    target: &HandleTarget,
    cred: CallerCred,
) -> std::result::Result<Fattr3, u32> {
    match target {
        HandleTarget::VirtualMultiRoot => Ok(virtual_multi_root_fattr3(state, cred)),
        HandleTarget::Physical {
            volume_idx,
            rel_path,
        } => {
            let path = state.handles.host_path(*volume_idx, rel_path)?;
            let meta = std::fs::symlink_metadata(&path).map_err(|e| io_err_to_nfs3(&e))?;
            Ok(metadata_to_fattr3(
                &meta,
                fileid,
                state.handles.fsid(),
                cred,
            ))
        }
        HandleTarget::VirtualJunk { .. } => {
            let file = state
                .handles
                .get_junk_by_id(fileid)
                .ok_or(nfs_stat::NFS3ERR_STALE)?;
            Ok(file.to_fattr3(cred, state.handles.fsid()))
        }
    }
}

fn apply_physical_sattr(
    state: &NfsExportState,
    fileid: u64,
    path: &Path,
    sattr: &Sattr3,
) -> std::result::Result<(), u32> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| io_err_to_nfs3(&e))?;

    if let Some(new_size) = sattr.size {
        if meta.file_type().is_dir() {
            return Err(nfs_stat::NFS3ERR_ISDIR);
        }
        // Close any cached file descriptor before truncating/extending so Windows never hits sharing errors.
        state.open_files.evict_fileid(fileid);
        let file = OpenOptions::new()
            .write(true)
            .open(path)
            .map_err(|e| io_err_to_nfs3(&e))?;
        file.set_len(new_size).map_err(|e| io_err_to_nfs3(&e))?;
    }

    if !matches!(sattr.atime, SetTime3::DontChange) || !matches!(sattr.mtime, SetTime3::DontChange)
    {
        let now = std::time::SystemTime::now();
        let mut times = FileTimes::new();
        match sattr.atime {
            SetTime3::DontChange => {}
            SetTime3::SetToServerTime => {
                times = times.set_accessed(now);
            }
            SetTime3::SetToClientTime(t) => {
                times = times.set_accessed(t.to_system_time());
            }
        }
        match sattr.mtime {
            SetTime3::DontChange => {}
            SetTime3::SetToServerTime => {
                times = times.set_modified(now);
            }
            SetTime3::SetToClientTime(t) => {
                times = times.set_modified(t.to_system_time());
            }
        }

        if let Ok(file) = OpenOptions::new()
            .write(true)
            .open(path)
            .or_else(|_| File::open(path))
        {
            // Tolerate filesystems/OS targets (e.g. FAT32 / Windows directories) where set_times is unsupported.
            let _ = file.set_times(times);
        }
    }

    if let Some(mode) = sattr.mode {
        #[cfg(unix)]
        if !meta.file_type().is_symlink() {
            use std::os::unix::fs::PermissionsExt;
            let perm = std::fs::Permissions::from_mode(mode & 0o777);
            // Gracefully tolerate FAT32/exFAT where chmod returns EPERM/ENOTSUP.
            let _ = std::fs::set_permissions(path, perm);
        }
        #[cfg(not(unix))]
        let _ = mode;
    }

    // uid/gid changes are intentionally tolerated as no-ops (Windows/FAT32/exFAT have no POSIX chown).
    Ok(())
}

// ---------------------------------------------------------------------------
// NFSv3 Procedure Handlers
// ---------------------------------------------------------------------------

fn handle_getattr(
    state: &NfsExportState,
    cred: CallerCred,
    r: &mut XdrReader<'_>,
) -> std::result::Result<Vec<u8>, XdrError> {
    let fh_raw = r.read_opaque(64)?;
    let mut w = XdrWriter::with_capacity(96);
    match state
        .handles
        .resolve_fh(&fh_raw)
        .and_then(|(id, target)| stat_target(state, id, &target, cred))
    {
        Ok(attr) => {
            w.write_u32(nfs_stat::NFS3_OK);
            w.write_fattr3(&attr);
        }
        Err(status) => w.write_u32(status),
    }
    Ok(w.into_vec())
}

fn handle_setattr(
    state: &NfsExportState,
    cred: CallerCred,
    r: &mut XdrReader<'_>,
) -> std::result::Result<Vec<u8>, XdrError> {
    let fh_raw = r.read_opaque(64)?;
    let sattr = r.read_sattr3()?;
    let has_guard = r.read_bool()?;
    let guard_ctime = if has_guard {
        Some(r.read_nfstime3()?)
    } else {
        None
    };

    let mut w = XdrWriter::with_capacity(128);
    let (fileid, target) = match state.handles.resolve_fh(&fh_raw) {
        Ok(res) => res,
        Err(status) => {
            w.write_u32(status);
            w.write_wcc_data(&WccData::default());
            return Ok(w.into_vec());
        }
    };

    let before_fattr = match stat_target(state, fileid, &target, cred) {
        Ok(a) => a,
        Err(status) => {
            w.write_u32(status);
            w.write_wcc_data(&WccData::default());
            return Ok(w.into_vec());
        }
    };
    let before_wcc = WccAttr::from(before_fattr);

    if let Some(expected_ctime) = guard_ctime {
        if before_fattr.ctime != expected_ctime {
            w.write_u32(nfs_stat::NFS3ERR_NOT_SYNC);
            w.write_wcc_data(&WccData {
                before: Some(before_wcc),
                after: Some(before_fattr),
            });
            return Ok(w.into_vec());
        }
    }

    match &target {
        HandleTarget::VirtualMultiRoot => {
            w.write_u32(nfs_stat::NFS3ERR_ROFS);
            w.write_wcc_data(&WccData {
                before: Some(before_wcc),
                after: Some(before_fattr),
            });
        }
        HandleTarget::VirtualJunk { .. } => match state.handles.setattr_junk(fileid, sattr) {
            Ok((before_j, after_j)) => {
                let b = WccAttr::from(before_j.to_fattr3(cred, state.handles.fsid()));
                let a = after_j.to_fattr3(cred, state.handles.fsid());
                w.write_u32(nfs_stat::NFS3_OK);
                w.write_wcc_data(&WccData {
                    before: Some(b),
                    after: Some(a),
                });
            }
            Err(status) => {
                w.write_u32(status);
                w.write_wcc_data(&WccData {
                    before: Some(before_wcc),
                    after: stat_target(state, fileid, &target, cred).ok(),
                });
            }
        },
        HandleTarget::Physical {
            volume_idx,
            rel_path,
        } => {
            let path = match state.handles.host_path(*volume_idx, rel_path) {
                Ok(p) => p,
                Err(status) => {
                    w.write_u32(status);
                    w.write_wcc_data(&WccData::default());
                    return Ok(w.into_vec());
                }
            };
            match apply_physical_sattr(state, fileid, &path, &sattr) {
                Ok(()) => {
                    let after = stat_target(state, fileid, &target, cred).ok();
                    w.write_u32(nfs_stat::NFS3_OK);
                    w.write_wcc_data(&WccData {
                        before: Some(before_wcc),
                        after,
                    });
                }
                Err(status) => {
                    let after = stat_target(state, fileid, &target, cred).ok();
                    w.write_u32(status);
                    w.write_wcc_data(&WccData {
                        before: Some(before_wcc),
                        after,
                    });
                }
            }
        }
    }

    Ok(w.into_vec())
}

fn handle_lookup(
    state: &NfsExportState,
    cred: CallerCred,
    r: &mut XdrReader<'_>,
) -> std::result::Result<Vec<u8>, XdrError> {
    let args = r.read_diropargs3()?;
    let mut w = XdrWriter::with_capacity(224);

    let (dir_id, dir_target) = match state.handles.resolve_fh(&args.dir) {
        Ok(res) => res,
        Err(status) => {
            w.write_u32(status);
            w.write_post_op_attr(None);
            return Ok(w.into_vec());
        }
    };
    let dir_attr = stat_target(state, dir_id, &dir_target, cred).ok();

    if args.name == "." {
        w.write_u32(nfs_stat::NFS3_OK);
        w.write_opaque(&state.handles.encode_fh(dir_id));
        w.write_post_op_attr(dir_attr.as_ref());
        w.write_post_op_attr(dir_attr.as_ref());
        return Ok(w.into_vec());
    }
    if args.name == ".." {
        let parent_id = state.handles.parent_fileid(dir_id, &dir_target);
        let parent_fh = state.handles.encode_fh(parent_id);
        let parent_attr = state
            .handles
            .resolve_fh(&parent_fh)
            .ok()
            .and_then(|(pid, pt)| stat_target(state, pid, &pt, cred).ok());
        w.write_u32(nfs_stat::NFS3_OK);
        w.write_opaque(&parent_fh);
        w.write_post_op_attr(parent_attr.as_ref());
        w.write_post_op_attr(dir_attr.as_ref());
        return Ok(w.into_vec());
    }

    if let Err(status) = validate_component_name(&args.name) {
        w.write_u32(status);
        w.write_post_op_attr(dir_attr.as_ref());
        return Ok(w.into_vec());
    }

    match &dir_target {
        HandleTarget::VirtualMultiRoot => {
            let found = state
                .handles
                .topology()
                .all_volumes()
                .iter()
                .enumerate()
                .find(|(_, v)| v.segment == args.name)
                .map(|(idx, _)| idx);
            match found {
                Some(vol_idx) => {
                    let child_id = state
                        .handles
                        .get_or_insert_physical(vol_idx, PathBuf::new());
                    let child_target = HandleTarget::Physical {
                        volume_idx: vol_idx,
                        rel_path: PathBuf::new(),
                    };
                    let child_attr = stat_target(state, child_id, &child_target, cred).ok();
                    w.write_u32(nfs_stat::NFS3_OK);
                    w.write_opaque(&state.handles.encode_fh(child_id));
                    w.write_post_op_attr(child_attr.as_ref());
                    w.write_post_op_attr(dir_attr.as_ref());
                }
                None => {
                    w.write_u32(nfs_stat::NFS3ERR_NOENT);
                    w.write_post_op_attr(dir_attr.as_ref());
                }
            }
        }
        HandleTarget::VirtualJunk { .. } => {
            w.write_u32(nfs_stat::NFS3ERR_NOTDIR);
            w.write_post_op_attr(dir_attr.as_ref());
        }
        HandleTarget::Physical {
            volume_idx,
            rel_path,
        } => {
            let dir_path = match state.handles.host_path(*volume_idx, rel_path) {
                Ok(p) => p,
                Err(status) => {
                    w.write_u32(status);
                    w.write_post_op_attr(dir_attr.as_ref());
                    return Ok(w.into_vec());
                }
            };
            if !dir_path.is_dir() {
                w.write_u32(nfs_stat::NFS3ERR_NOTDIR);
                w.write_post_op_attr(dir_attr.as_ref());
                return Ok(w.into_vec());
            }

            let child_rel = if rel_path.as_os_str().is_empty() {
                PathBuf::from(&args.name)
            } else {
                rel_path.join(&args.name)
            };
            let child_path = dir_path.join(&args.name);

            // Fast negative LOOKUP path: check symlink_metadata first to avoid canonicalize on NOENT.
            match std::fs::symlink_metadata(&child_path) {
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    // Check RAM-virtualized macOS junk only when absent on physical disk.
                    if state.handles.virtualize_macos_junk() && is_macos_junk_name(&args.name) {
                        if let Some((junk_id, junk_file)) =
                            state.handles.lookup_junk(dir_id, &args.name)
                        {
                            let junk_attr = junk_file.to_fattr3(cred, state.handles.fsid());
                            w.write_u32(nfs_stat::NFS3_OK);
                            w.write_opaque(&state.handles.encode_fh(junk_id));
                            w.write_post_op_attr(Some(&junk_attr));
                            w.write_post_op_attr(dir_attr.as_ref());
                            return Ok(w.into_vec());
                        }
                    }
                    w.write_u32(nfs_stat::NFS3ERR_NOENT);
                    w.write_post_op_attr(dir_attr.as_ref());
                }
                Err(err) => {
                    w.write_u32(io_err_to_nfs3(&err));
                    w.write_post_op_attr(dir_attr.as_ref());
                }
                Ok(meta) => {
                    // Sandbox check: verify entry stays strictly inside volume root.
                    if let Err(status) = state
                        .handles
                        .verify_existing_within_volume(*volume_idx, &child_path)
                    {
                        w.write_u32(status);
                        w.write_post_op_attr(dir_attr.as_ref());
                        return Ok(w.into_vec());
                    }
                    let child_id = state.handles.get_or_insert_physical(*volume_idx, child_rel);
                    let child_attr =
                        metadata_to_fattr3(&meta, child_id, state.handles.fsid(), cred);
                    w.write_u32(nfs_stat::NFS3_OK);
                    w.write_opaque(&state.handles.encode_fh(child_id));
                    w.write_post_op_attr(Some(&child_attr));
                    w.write_post_op_attr(dir_attr.as_ref());
                }
            }
        }
    }

    Ok(w.into_vec())
}

fn handle_access(
    state: &NfsExportState,
    cred: CallerCred,
    r: &mut XdrReader<'_>,
) -> std::result::Result<Vec<u8>, XdrError> {
    let fh_raw = r.read_opaque(64)?;
    let requested = r.read_u32()?;
    let mut w = XdrWriter::with_capacity(104);

    let (fileid, target) = match state.handles.resolve_fh(&fh_raw) {
        Ok(res) => res,
        Err(status) => {
            w.write_u32(status);
            w.write_post_op_attr(None);
            return Ok(w.into_vec());
        }
    };

    let attr = match stat_target(state, fileid, &target, cred) {
        Ok(a) => a,
        Err(status) => {
            w.write_u32(status);
            w.write_post_op_attr(None);
            return Ok(w.into_vec());
        }
    };

    let allowed = match &target {
        HandleTarget::VirtualMultiRoot => access3::READ | access3::LOOKUP | access3::EXECUTE,
        HandleTarget::Physical { .. } | HandleTarget::VirtualJunk { .. } => {
            if attr.ftype == ftype3::NF3DIR {
                access3::READ
                    | access3::LOOKUP
                    | access3::MODIFY
                    | access3::EXTEND
                    | access3::DELETE
                    | access3::EXECUTE
            } else {
                access3::READ
                    | access3::MODIFY
                    | access3::EXTEND
                    | access3::DELETE
                    | access3::EXECUTE
            }
        }
    };

    w.write_u32(nfs_stat::NFS3_OK);
    w.write_post_op_attr(Some(&attr));
    w.write_u32(requested & allowed);
    Ok(w.into_vec())
}

fn handle_readlink(
    state: &NfsExportState,
    cred: CallerCred,
    r: &mut XdrReader<'_>,
) -> std::result::Result<Vec<u8>, XdrError> {
    let fh_raw = r.read_opaque(64)?;
    let mut w = XdrWriter::with_capacity(160);

    let (fileid, target) = match state.handles.resolve_fh(&fh_raw) {
        Ok(res) => res,
        Err(status) => {
            w.write_u32(status);
            w.write_post_op_attr(None);
            return Ok(w.into_vec());
        }
    };
    let attr = stat_target(state, fileid, &target, cred).ok();

    let HandleTarget::Physical {
        volume_idx,
        rel_path,
    } = target
    else {
        w.write_u32(nfs_stat::NFS3ERR_INVAL);
        w.write_post_op_attr(attr.as_ref());
        return Ok(w.into_vec());
    };

    let path = match state.handles.host_path(volume_idx, &rel_path) {
        Ok(p) => p,
        Err(status) => {
            w.write_u32(status);
            w.write_post_op_attr(attr.as_ref());
            return Ok(w.into_vec());
        }
    };

    let meta = match std::fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(err) => {
            w.write_u32(io_err_to_nfs3(&err));
            w.write_post_op_attr(attr.as_ref());
            return Ok(w.into_vec());
        }
    };
    if !meta.file_type().is_symlink() {
        w.write_u32(nfs_stat::NFS3ERR_INVAL);
        w.write_post_op_attr(attr.as_ref());
        return Ok(w.into_vec());
    }
    if let Err(status) = state
        .handles
        .verify_existing_within_volume(volume_idx, &path)
    {
        w.write_u32(status);
        w.write_post_op_attr(attr.as_ref());
        return Ok(w.into_vec());
    }

    match std::fs::read_link(&path) {
        Ok(link_target) => {
            let Some(link_str) = link_target.to_str() else {
                w.write_u32(nfs_stat::NFS3ERR_IO);
                w.write_post_op_attr(attr.as_ref());
                return Ok(w.into_vec());
            };
            w.write_u32(nfs_stat::NFS3_OK);
            w.write_post_op_attr(attr.as_ref());
            w.write_string(link_str);
        }
        Err(err) => {
            w.write_u32(io_err_to_nfs3(&err));
            w.write_post_op_attr(attr.as_ref());
        }
    }
    Ok(w.into_vec())
}

fn handle_read(
    state: &NfsExportState,
    cred: CallerCred,
    r: &mut XdrReader<'_>,
) -> std::result::Result<Vec<u8>, XdrError> {
    let fh_raw = r.read_opaque(64)?;
    let offset = r.read_u64()?;
    let count = r.read_u32()?;

    let (fileid, target) = match state.handles.resolve_fh(&fh_raw) {
        Ok(res) => res,
        Err(status) => {
            let mut w = XdrWriter::with_capacity(16);
            w.write_u32(status);
            w.write_post_op_attr(None);
            return Ok(w.into_vec());
        }
    };

    let req_len = count.min(MAX_IO_BYTES) as usize;

    match &target {
        HandleTarget::VirtualMultiRoot => {
            let mut w = XdrWriter::with_capacity(96);
            w.write_u32(nfs_stat::NFS3ERR_ISDIR);
            w.write_post_op_attr(stat_target(state, fileid, &target, cred).ok().as_ref());
            Ok(w.into_vec())
        }
        HandleTarget::VirtualJunk { .. } => {
            let Some(file) = state.handles.get_junk_by_id(fileid) else {
                let mut w = XdrWriter::with_capacity(16);
                w.write_u32(nfs_stat::NFS3ERR_STALE);
                w.write_post_op_attr(None);
                return Ok(w.into_vec());
            };
            let attr = file.to_fattr3(cred, state.handles.fsid());
            let total = file.data.len();
            let start = usize::try_from(offset).unwrap_or(total).min(total);
            let end = start.saturating_add(req_len).min(total);
            let slice = &file.data[start..end];
            let eof = end >= total;

            let mut w = XdrWriter::with_capacity(128 + slice.len());
            w.write_u32(nfs_stat::NFS3_OK);
            w.write_post_op_attr(Some(&attr));
            w.write_u32(slice.len() as u32);
            w.write_bool(eof);
            w.write_opaque(slice);
            Ok(w.into_vec())
        }
        HandleTarget::Physical {
            volume_idx,
            rel_path,
        } => {
            let path = match state.handles.host_path(*volume_idx, rel_path) {
                Ok(p) => p,
                Err(status) => {
                    let mut w = XdrWriter::with_capacity(16);
                    w.write_u32(status);
                    w.write_post_op_attr(None);
                    return Ok(w.into_vec());
                }
            };
            let meta = match std::fs::symlink_metadata(&path) {
                Ok(m) => m,
                Err(err) => {
                    let mut w = XdrWriter::with_capacity(16);
                    w.write_u32(io_err_to_nfs3(&err));
                    w.write_post_op_attr(None);
                    return Ok(w.into_vec());
                }
            };
            if meta.file_type().is_dir() {
                let mut w = XdrWriter::with_capacity(96);
                let attr = metadata_to_fattr3(&meta, fileid, state.handles.fsid(), cred);
                w.write_u32(nfs_stat::NFS3ERR_ISDIR);
                w.write_post_op_attr(Some(&attr));
                return Ok(w.into_vec());
            }

            let file_arc = match state.open_files.get_or_open(fileid, false, &path) {
                Ok(f) => f,
                Err(err) => {
                    let mut w = XdrWriter::with_capacity(96);
                    let attr = metadata_to_fattr3(&meta, fileid, state.handles.fsid(), cred);
                    w.write_u32(io_err_to_nfs3(&err));
                    w.write_post_op_attr(Some(&attr));
                    return Ok(w.into_vec());
                }
            };

            let read_res = (|| -> io::Result<(Vec<u8>, std::fs::Metadata)> {
                let mut guard = file_arc
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let mut fallback_file: File;
                let file_ref = match guard.as_mut() {
                    Some(f) => f,
                    None => {
                        fallback_file = File::open(&path)?;
                        &mut fallback_file
                    }
                };
                file_ref.seek(SeekFrom::Start(offset))?;
                let mut buf = vec![0u8; req_len];
                let mut filled = 0usize;
                while filled < req_len {
                    match file_ref.read(&mut buf[filled..]) {
                        Ok(0) => break,
                        Ok(n) => filled += n,
                        Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                        Err(err) => return Err(err),
                    }
                }
                buf.truncate(filled);
                let m = file_ref.metadata()?;
                Ok((buf, m))
            })();

            match read_res {
                Ok((data, post_meta)) => {
                    let attr = metadata_to_fattr3(&post_meta, fileid, state.handles.fsid(), cred);
                    let eof = offset.saturating_add(data.len() as u64) >= post_meta.len();
                    let mut w = XdrWriter::with_capacity(128 + data.len());
                    w.write_u32(nfs_stat::NFS3_OK);
                    w.write_post_op_attr(Some(&attr));
                    w.write_u32(data.len() as u32);
                    w.write_bool(eof);
                    w.write_opaque(&data);
                    Ok(w.into_vec())
                }
                Err(err) => {
                    let mut w = XdrWriter::with_capacity(96);
                    w.write_u32(io_err_to_nfs3(&err));
                    w.write_post_op_attr(stat_target(state, fileid, &target, cred).ok().as_ref());
                    Ok(w.into_vec())
                }
            }
        }
    }
}

fn handle_write(
    state: &NfsExportState,
    cred: CallerCred,
    r: &mut XdrReader<'_>,
) -> std::result::Result<Vec<u8>, XdrError> {
    let fh_raw = r.read_opaque(64)?;
    let offset = r.read_u64()?;
    let count = r.read_u32()?;
    let stable = r.read_u32()?;
    let data = r.read_opaque_slice(crate::nfs::xdr::MAX_RPC_RECORD_BYTES)?;
    let write_len = (count as usize).min(data.len());
    let payload = &data[..write_len];

    let mut w = XdrWriter::with_capacity(144);
    let (fileid, target) = match state.handles.resolve_fh(&fh_raw) {
        Ok(res) => res,
        Err(status) => {
            w.write_u32(status);
            w.write_wcc_data(&WccData::default());
            return Ok(w.into_vec());
        }
    };

    match &target {
        HandleTarget::VirtualMultiRoot => {
            let attr = stat_target(state, fileid, &target, cred).ok();
            w.write_u32(nfs_stat::NFS3ERR_ROFS);
            w.write_wcc_data(&WccData {
                before: attr.map(WccAttr::from),
                after: attr,
            });
            Ok(w.into_vec())
        }
        HandleTarget::VirtualJunk { .. } => {
            match state.handles.write_junk(fileid, offset, payload) {
                Ok((before_j, after_j)) => {
                    let b = WccAttr::from(before_j.to_fattr3(cred, state.handles.fsid()));
                    let a = after_j.to_fattr3(cred, state.handles.fsid());
                    w.write_u32(nfs_stat::NFS3_OK);
                    w.write_wcc_data(&WccData {
                        before: Some(b),
                        after: Some(a),
                    });
                    w.write_u32(write_len as u32);
                    w.write_u32(stable_how::FILE_SYNC);
                    w.write_fixed_opaque(&state.writeverf);
                }
                Err(status) => {
                    let attr = stat_target(state, fileid, &target, cred).ok();
                    w.write_u32(status);
                    w.write_wcc_data(&WccData {
                        before: attr.map(WccAttr::from),
                        after: attr,
                    });
                }
            }
            Ok(w.into_vec())
        }
        HandleTarget::Physical {
            volume_idx,
            rel_path,
        } => {
            let path = match state.handles.host_path(*volume_idx, rel_path) {
                Ok(p) => p,
                Err(status) => {
                    w.write_u32(status);
                    w.write_wcc_data(&WccData::default());
                    return Ok(w.into_vec());
                }
            };
            let before_meta = match std::fs::symlink_metadata(&path) {
                Ok(m) => m,
                Err(err) => {
                    w.write_u32(io_err_to_nfs3(&err));
                    w.write_wcc_data(&WccData::default());
                    return Ok(w.into_vec());
                }
            };
            let before_attr = metadata_to_fattr3(&before_meta, fileid, state.handles.fsid(), cred);
            let before_wcc = WccAttr::from(before_attr);

            if before_meta.file_type().is_dir() {
                w.write_u32(nfs_stat::NFS3ERR_ISDIR);
                w.write_wcc_data(&WccData {
                    before: Some(before_wcc),
                    after: Some(before_attr),
                });
                return Ok(w.into_vec());
            }

            let file_arc = match state.open_files.get_or_open(fileid, true, &path) {
                Ok(f) => f,
                Err(err) => {
                    w.write_u32(io_err_to_nfs3(&err));
                    w.write_wcc_data(&WccData {
                        before: Some(before_wcc),
                        after: Some(before_attr),
                    });
                    return Ok(w.into_vec());
                }
            };

            let write_res = (|| -> io::Result<(std::fs::Metadata, u32)> {
                let mut guard = file_arc
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let mut fallback_file: File;
                let file_ref = match guard.as_mut() {
                    Some(f) => f,
                    None => {
                        fallback_file = OpenOptions::new().read(true).write(true).open(&path)?;
                        &mut fallback_file
                    }
                };
                file_ref.seek(SeekFrom::Start(offset))?;
                file_ref.write_all(payload)?;
                let committed = match stable {
                    stable_how::FILE_SYNC => {
                        file_ref.sync_all()?;
                        stable_how::FILE_SYNC
                    }
                    stable_how::DATA_SYNC => {
                        file_ref.sync_data()?;
                        stable_how::DATA_SYNC
                    }
                    _ => stable_how::UNSTABLE,
                };
                let post_meta = file_ref.metadata()?;
                Ok((post_meta, committed))
            })();

            match write_res {
                Ok((post_meta, committed)) => {
                    let after_attr =
                        metadata_to_fattr3(&post_meta, fileid, state.handles.fsid(), cred);
                    w.write_u32(nfs_stat::NFS3_OK);
                    w.write_wcc_data(&WccData {
                        before: Some(before_wcc),
                        after: Some(after_attr),
                    });
                    w.write_u32(write_len as u32);
                    w.write_u32(committed);
                    w.write_fixed_opaque(&state.writeverf);
                }
                Err(err) => {
                    let after = stat_target(state, fileid, &target, cred).ok();
                    w.write_u32(io_err_to_nfs3(&err));
                    w.write_wcc_data(&WccData {
                        before: Some(before_wcc),
                        after,
                    });
                }
            }
            Ok(w.into_vec())
        }
    }
}

fn handle_create(
    state: &NfsExportState,
    cred: CallerCred,
    r: &mut XdrReader<'_>,
) -> std::result::Result<Vec<u8>, XdrError> {
    let where_args = r.read_diropargs3()?;
    let how_mode = r.read_u32()?;
    let (sattr, exclusive_verf) = match how_mode {
        create_mode::UNCHECKED | create_mode::GUARDED => (Some(r.read_sattr3()?), None),
        create_mode::EXCLUSIVE => (None, Some(r.read_fixed_opaque::<NFS3_CREATEVERFSIZE>()?)),
        other => return Err(XdrError::InvalidEnum(other)),
    };

    let mut w = XdrWriter::with_capacity(256);
    let (dir_id, dir_target) = match state.handles.resolve_fh(&where_args.dir) {
        Ok(res) => res,
        Err(status) => {
            w.write_u32(status);
            w.write_wcc_data(&WccData::default());
            return Ok(w.into_vec());
        }
    };
    let dir_before_fattr = stat_target(state, dir_id, &dir_target, cred).ok();
    let dir_before = dir_before_fattr.map(WccAttr::from);

    if let Err(status) = validate_component_name(&where_args.name) {
        w.write_u32(status);
        w.write_wcc_data(&WccData {
            before: dir_before,
            after: dir_before_fattr,
        });
        return Ok(w.into_vec());
    }

    let (volume_idx, dir_rel) = match &dir_target {
        HandleTarget::VirtualMultiRoot => {
            w.write_u32(nfs_stat::NFS3ERR_ROFS);
            w.write_wcc_data(&WccData {
                before: dir_before,
                after: dir_before_fattr,
            });
            return Ok(w.into_vec());
        }
        HandleTarget::VirtualJunk { .. } => {
            w.write_u32(nfs_stat::NFS3ERR_NOTDIR);
            w.write_wcc_data(&WccData {
                before: dir_before,
                after: dir_before_fattr,
            });
            return Ok(w.into_vec());
        }
        HandleTarget::Physical {
            volume_idx,
            rel_path,
        } => (*volume_idx, rel_path.clone()),
    };

    let dir_path = match state.handles.host_path(volume_idx, &dir_rel) {
        Ok(p) => p,
        Err(status) => {
            w.write_u32(status);
            w.write_wcc_data(&WccData::default());
            return Ok(w.into_vec());
        }
    };
    if !dir_path.is_dir() {
        w.write_u32(nfs_stat::NFS3ERR_NOTDIR);
        w.write_wcc_data(&WccData {
            before: dir_before,
            after: dir_before_fattr,
        });
        return Ok(w.into_vec());
    }

    let target_rel = if dir_rel.as_os_str().is_empty() {
        PathBuf::from(&where_args.name)
    } else {
        dir_rel.join(&where_args.name)
    };
    let target_path = dir_path.join(&where_args.name);
    let real_exists = std::fs::symlink_metadata(&target_path).is_ok();

    // Virtualize macOS `.DS_Store` / `._*` in RAM ONLY when no real file already exists on disk.
    if !real_exists && state.handles.virtualize_macos_junk() && is_macos_junk_name(&where_args.name)
    {
        match state.handles.create_junk(
            dir_id,
            where_args.name,
            sattr,
            exclusive_verf,
            how_mode == create_mode::GUARDED,
        ) {
            Ok((junk_id, junk_file)) => {
                let fh = state.handles.encode_fh(junk_id);
                let attr = junk_file.to_fattr3(cred, state.handles.fsid());
                let dir_after = stat_target(state, dir_id, &dir_target, cred).ok();
                w.write_u32(nfs_stat::NFS3_OK);
                w.write_post_op_fh3(Some(&fh));
                w.write_post_op_attr(Some(&attr));
                w.write_wcc_data(&WccData {
                    before: dir_before,
                    after: dir_after,
                });
            }
            Err(status) => {
                let dir_after = stat_target(state, dir_id, &dir_target, cred).ok();
                w.write_u32(status);
                w.write_wcc_data(&WccData {
                    before: dir_before,
                    after: dir_after,
                });
            }
        }
        return Ok(w.into_vec());
    }

    // Physical file creation.
    if real_exists {
        if let Err(status) = state
            .handles
            .verify_existing_within_volume(volume_idx, &target_path)
        {
            w.write_u32(status);
            w.write_wcc_data(&WccData {
                before: dir_before,
                after: stat_target(state, dir_id, &dir_target, cred).ok(),
            });
            return Ok(w.into_vec());
        }
    }

    let open_res = match how_mode {
        create_mode::UNCHECKED => OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&target_path),
        create_mode::GUARDED => OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&target_path),
        create_mode::EXCLUSIVE => {
            let verf = exclusive_verf.unwrap();
            match OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&target_path)
            {
                Ok(f) => {
                    state
                        .handles
                        .record_exclusive_verf(dir_id, &where_args.name, verf);
                    Ok(f)
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                    if state
                        .handles
                        .matches_exclusive_verf(dir_id, &where_args.name, verf)
                    {
                        OpenOptions::new().read(true).write(true).open(&target_path)
                    } else {
                        Err(err)
                    }
                }
                Err(err) => Err(err),
            }
        }
        _ => unreachable!(),
    };

    match open_res {
        Ok(file) => {
            drop(file);
            let child_id = state.handles.get_or_insert_physical(volume_idx, target_rel);
            if let Some(attr_req) = sattr {
                if let Err(status) = apply_physical_sattr(state, child_id, &target_path, &attr_req)
                {
                    let dir_after = stat_target(state, dir_id, &dir_target, cred).ok();
                    w.write_u32(status);
                    w.write_wcc_data(&WccData {
                        before: dir_before,
                        after: dir_after,
                    });
                    return Ok(w.into_vec());
                }
            }
            let child_meta = std::fs::symlink_metadata(&target_path).ok();
            let child_attr = child_meta
                .as_ref()
                .map(|m| metadata_to_fattr3(m, child_id, state.handles.fsid(), cred));
            let fh = state.handles.encode_fh(child_id);
            let dir_after = stat_target(state, dir_id, &dir_target, cred).ok();
            w.write_u32(nfs_stat::NFS3_OK);
            w.write_post_op_fh3(Some(&fh));
            w.write_post_op_attr(child_attr.as_ref());
            w.write_wcc_data(&WccData {
                before: dir_before,
                after: dir_after,
            });
        }
        Err(err) => {
            let dir_after = stat_target(state, dir_id, &dir_target, cred).ok();
            w.write_u32(io_err_to_nfs3(&err));
            w.write_wcc_data(&WccData {
                before: dir_before,
                after: dir_after,
            });
        }
    }

    Ok(w.into_vec())
}

fn handle_mkdir(
    state: &NfsExportState,
    cred: CallerCred,
    r: &mut XdrReader<'_>,
) -> std::result::Result<Vec<u8>, XdrError> {
    let where_args = r.read_diropargs3()?;
    let sattr = r.read_sattr3()?;

    let mut w = XdrWriter::with_capacity(256);
    let (dir_id, dir_target) = match state.handles.resolve_fh(&where_args.dir) {
        Ok(res) => res,
        Err(status) => {
            w.write_u32(status);
            w.write_wcc_data(&WccData::default());
            return Ok(w.into_vec());
        }
    };
    let dir_before_fattr = stat_target(state, dir_id, &dir_target, cred).ok();
    let dir_before = dir_before_fattr.map(WccAttr::from);

    if let Err(status) = validate_component_name(&where_args.name) {
        w.write_u32(status);
        w.write_wcc_data(&WccData {
            before: dir_before,
            after: dir_before_fattr,
        });
        return Ok(w.into_vec());
    }

    let (volume_idx, dir_rel) = match &dir_target {
        HandleTarget::VirtualMultiRoot => {
            w.write_u32(nfs_stat::NFS3ERR_ROFS);
            w.write_wcc_data(&WccData {
                before: dir_before,
                after: dir_before_fattr,
            });
            return Ok(w.into_vec());
        }
        HandleTarget::VirtualJunk { .. } => {
            w.write_u32(nfs_stat::NFS3ERR_NOTDIR);
            w.write_wcc_data(&WccData {
                before: dir_before,
                after: dir_before_fattr,
            });
            return Ok(w.into_vec());
        }
        HandleTarget::Physical {
            volume_idx,
            rel_path,
        } => (*volume_idx, rel_path.clone()),
    };

    let dir_path = match state.handles.host_path(volume_idx, &dir_rel) {
        Ok(p) => p,
        Err(status) => {
            w.write_u32(status);
            w.write_wcc_data(&WccData::default());
            return Ok(w.into_vec());
        }
    };
    let target_rel = if dir_rel.as_os_str().is_empty() {
        PathBuf::from(&where_args.name)
    } else {
        dir_rel.join(&where_args.name)
    };
    let target_path = dir_path.join(&where_args.name);

    match std::fs::create_dir(&target_path) {
        Ok(()) => {
            let child_id = state.handles.get_or_insert_physical(volume_idx, target_rel);
            let _ = apply_physical_sattr(state, child_id, &target_path, &sattr);
            let child_attr = std::fs::symlink_metadata(&target_path)
                .ok()
                .map(|m| metadata_to_fattr3(&m, child_id, state.handles.fsid(), cred));
            let fh = state.handles.encode_fh(child_id);
            let dir_after = stat_target(state, dir_id, &dir_target, cred).ok();
            w.write_u32(nfs_stat::NFS3_OK);
            w.write_post_op_fh3(Some(&fh));
            w.write_post_op_attr(child_attr.as_ref());
            w.write_wcc_data(&WccData {
                before: dir_before,
                after: dir_after,
            });
        }
        Err(err) => {
            let dir_after = stat_target(state, dir_id, &dir_target, cred).ok();
            w.write_u32(io_err_to_nfs3(&err));
            w.write_wcc_data(&WccData {
                before: dir_before,
                after: dir_after,
            });
        }
    }

    Ok(w.into_vec())
}

fn handle_unsupported_dirop(
    state: &NfsExportState,
    cred: CallerCred,
    r: &mut XdrReader<'_>,
) -> std::result::Result<Vec<u8>, XdrError> {
    let where_args = r.read_diropargs3()?;
    let dir_attr = state
        .handles
        .resolve_fh(&where_args.dir)
        .ok()
        .and_then(|(id, t)| stat_target(state, id, &t, cred).ok());
    let mut w = XdrWriter::with_capacity(128);
    w.write_u32(nfs_stat::NFS3ERR_NOTSUPP);
    w.write_wcc_data(&WccData {
        before: dir_attr.map(WccAttr::from),
        after: dir_attr,
    });
    Ok(w.into_vec())
}

fn handle_unsupported_link(
    state: &NfsExportState,
    cred: CallerCred,
    r: &mut XdrReader<'_>,
) -> std::result::Result<Vec<u8>, XdrError> {
    let file_fh = r.read_opaque(64)?;
    let link_args = r.read_diropargs3()?;
    let file_attr = state
        .handles
        .resolve_fh(&file_fh)
        .ok()
        .and_then(|(id, t)| stat_target(state, id, &t, cred).ok());
    let dir_attr = state
        .handles
        .resolve_fh(&link_args.dir)
        .ok()
        .and_then(|(id, t)| stat_target(state, id, &t, cred).ok());
    let mut w = XdrWriter::with_capacity(224);
    w.write_u32(nfs_stat::NFS3ERR_NOTSUPP);
    w.write_post_op_attr(file_attr.as_ref());
    w.write_wcc_data(&WccData {
        before: dir_attr.map(WccAttr::from),
        after: dir_attr,
    });
    Ok(w.into_vec())
}

fn handle_remove(
    state: &NfsExportState,
    cred: CallerCred,
    r: &mut XdrReader<'_>,
) -> std::result::Result<Vec<u8>, XdrError> {
    let args = r.read_diropargs3()?;
    let mut w = XdrWriter::with_capacity(128);

    let (dir_id, dir_target) = match state.handles.resolve_fh(&args.dir) {
        Ok(res) => res,
        Err(status) => {
            w.write_u32(status);
            w.write_wcc_data(&WccData::default());
            return Ok(w.into_vec());
        }
    };
    let dir_before_fattr = stat_target(state, dir_id, &dir_target, cred).ok();
    let dir_before = dir_before_fattr.map(WccAttr::from);

    if let Err(status) = validate_component_name(&args.name) {
        w.write_u32(status);
        w.write_wcc_data(&WccData {
            before: dir_before,
            after: dir_before_fattr,
        });
        return Ok(w.into_vec());
    }

    let (volume_idx, dir_rel) = match &dir_target {
        HandleTarget::VirtualMultiRoot => {
            w.write_u32(nfs_stat::NFS3ERR_ROFS);
            w.write_wcc_data(&WccData {
                before: dir_before,
                after: dir_before_fattr,
            });
            return Ok(w.into_vec());
        }
        HandleTarget::VirtualJunk { .. } => {
            w.write_u32(nfs_stat::NFS3ERR_NOTDIR);
            w.write_wcc_data(&WccData {
                before: dir_before,
                after: dir_before_fattr,
            });
            return Ok(w.into_vec());
        }
        HandleTarget::Physical {
            volume_idx,
            rel_path,
        } => (*volume_idx, rel_path.clone()),
    };

    let dir_path = match state.handles.host_path(volume_idx, &dir_rel) {
        Ok(p) => p,
        Err(status) => {
            w.write_u32(status);
            w.write_wcc_data(&WccData::default());
            return Ok(w.into_vec());
        }
    };
    let target_rel = if dir_rel.as_os_str().is_empty() {
        PathBuf::from(&args.name)
    } else {
        dir_rel.join(&args.name)
    };
    let target_path = dir_path.join(&args.name);

    // If absent on disk, check virtual macOS junk store first.
    match std::fs::symlink_metadata(&target_path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            if state.handles.virtualize_macos_junk()
                && is_macos_junk_name(&args.name)
                && state.handles.remove_junk(dir_id, &args.name).is_some()
            {
                let dir_after = stat_target(state, dir_id, &dir_target, cred).ok();
                w.write_u32(nfs_stat::NFS3_OK);
                w.write_wcc_data(&WccData {
                    before: dir_before,
                    after: dir_after,
                });
                return Ok(w.into_vec());
            }
            w.write_u32(nfs_stat::NFS3ERR_NOENT);
            w.write_wcc_data(&WccData {
                before: dir_before,
                after: dir_before_fattr,
            });
            return Ok(w.into_vec());
        }
        Err(err) => {
            w.write_u32(io_err_to_nfs3(&err));
            w.write_wcc_data(&WccData {
                before: dir_before,
                after: dir_before_fattr,
            });
            return Ok(w.into_vec());
        }
        Ok(meta) => {
            if meta.file_type().is_dir() {
                w.write_u32(nfs_stat::NFS3ERR_ISDIR);
                w.write_wcc_data(&WccData {
                    before: dir_before,
                    after: dir_before_fattr,
                });
                return Ok(w.into_vec());
            }
        }
    }

    // Explicitly close any cached OS file handle BEFORE deleting (prevents Windows os error 32).
    if let Some(target_id) = state.handles.find_physical_id(volume_idx, &target_rel) {
        state.open_files.evict_fileid(target_id);
    }

    match std::fs::remove_file(&target_path) {
        Ok(()) => {
            state.handles.remove_physical(volume_idx, &target_rel);
            state.handles.remove_exclusive_verf(dir_id, &args.name);
            let dir_after = stat_target(state, dir_id, &dir_target, cred).ok();
            w.write_u32(nfs_stat::NFS3_OK);
            w.write_wcc_data(&WccData {
                before: dir_before,
                after: dir_after,
            });
        }
        Err(err) => {
            let dir_after = stat_target(state, dir_id, &dir_target, cred).ok();
            w.write_u32(io_err_to_nfs3(&err));
            w.write_wcc_data(&WccData {
                before: dir_before,
                after: dir_after,
            });
        }
    }

    Ok(w.into_vec())
}

fn handle_rmdir(
    state: &NfsExportState,
    cred: CallerCred,
    r: &mut XdrReader<'_>,
) -> std::result::Result<Vec<u8>, XdrError> {
    let args = r.read_diropargs3()?;
    let mut w = XdrWriter::with_capacity(128);

    let (dir_id, dir_target) = match state.handles.resolve_fh(&args.dir) {
        Ok(res) => res,
        Err(status) => {
            w.write_u32(status);
            w.write_wcc_data(&WccData::default());
            return Ok(w.into_vec());
        }
    };
    let dir_before_fattr = stat_target(state, dir_id, &dir_target, cred).ok();
    let dir_before = dir_before_fattr.map(WccAttr::from);

    if let Err(status) = validate_component_name(&args.name) {
        w.write_u32(status);
        w.write_wcc_data(&WccData {
            before: dir_before,
            after: dir_before_fattr,
        });
        return Ok(w.into_vec());
    }

    let (volume_idx, dir_rel) = match &dir_target {
        HandleTarget::VirtualMultiRoot => {
            w.write_u32(nfs_stat::NFS3ERR_ROFS);
            w.write_wcc_data(&WccData {
                before: dir_before,
                after: dir_before_fattr,
            });
            return Ok(w.into_vec());
        }
        HandleTarget::VirtualJunk { .. } => {
            w.write_u32(nfs_stat::NFS3ERR_NOTDIR);
            w.write_wcc_data(&WccData {
                before: dir_before,
                after: dir_before_fattr,
            });
            return Ok(w.into_vec());
        }
        HandleTarget::Physical {
            volume_idx,
            rel_path,
        } => (*volume_idx, rel_path.clone()),
    };

    let dir_path = match state.handles.host_path(volume_idx, &dir_rel) {
        Ok(p) => p,
        Err(status) => {
            w.write_u32(status);
            w.write_wcc_data(&WccData::default());
            return Ok(w.into_vec());
        }
    };
    let target_rel = if dir_rel.as_os_str().is_empty() {
        PathBuf::from(&args.name)
    } else {
        dir_rel.join(&args.name)
    };
    let target_path = dir_path.join(&args.name);

    // Close all cached file handles under the directory before removing it.
    let ids = state.handles.physical_ids_under(volume_idx, &target_rel);
    state.open_files.evict_fileids(&ids);

    match std::fs::remove_dir(&target_path) {
        Ok(()) => {
            state.handles.remove_physical(volume_idx, &target_rel);
            let dir_after = stat_target(state, dir_id, &dir_target, cred).ok();
            w.write_u32(nfs_stat::NFS3_OK);
            w.write_wcc_data(&WccData {
                before: dir_before,
                after: dir_after,
            });
        }
        Err(err) => {
            let dir_after = stat_target(state, dir_id, &dir_target, cred).ok();
            w.write_u32(io_err_to_nfs3(&err));
            w.write_wcc_data(&WccData {
                before: dir_before,
                after: dir_after,
            });
        }
    }

    Ok(w.into_vec())
}

fn handle_rename(
    state: &NfsExportState,
    cred: CallerCred,
    r: &mut XdrReader<'_>,
) -> std::result::Result<Vec<u8>, XdrError> {
    let from = r.read_diropargs3()?;
    let to = r.read_diropargs3()?;

    let mut w = XdrWriter::with_capacity(256);
    let (from_dir_id, from_dir_target) = match state.handles.resolve_fh(&from.dir) {
        Ok(res) => res,
        Err(status) => {
            w.write_u32(status);
            w.write_wcc_data(&WccData::default());
            w.write_wcc_data(&WccData::default());
            return Ok(w.into_vec());
        }
    };
    let (to_dir_id, to_dir_target) = match state.handles.resolve_fh(&to.dir) {
        Ok(res) => res,
        Err(status) => {
            let f_attr = stat_target(state, from_dir_id, &from_dir_target, cred).ok();
            w.write_u32(status);
            w.write_wcc_data(&WccData {
                before: f_attr.map(WccAttr::from),
                after: f_attr,
            });
            w.write_wcc_data(&WccData::default());
            return Ok(w.into_vec());
        }
    };

    let from_before_fattr = stat_target(state, from_dir_id, &from_dir_target, cred).ok();
    let to_before_fattr = stat_target(state, to_dir_id, &to_dir_target, cred).ok();
    let from_before = from_before_fattr.map(WccAttr::from);
    let to_before = to_before_fattr.map(WccAttr::from);

    if let Err(status) =
        validate_component_name(&from.name).and_then(|()| validate_component_name(&to.name))
    {
        w.write_u32(status);
        w.write_wcc_data(&WccData {
            before: from_before,
            after: from_before_fattr,
        });
        w.write_wcc_data(&WccData {
            before: to_before,
            after: to_before_fattr,
        });
        return Ok(w.into_vec());
    }

    let (
        HandleTarget::Physical {
            volume_idx: from_vol,
            rel_path: from_dir_rel,
        },
        HandleTarget::Physical {
            volume_idx: to_vol,
            rel_path: to_dir_rel,
        },
    ) = (&from_dir_target, &to_dir_target)
    else {
        let status = if matches!(from_dir_target, HandleTarget::VirtualMultiRoot)
            || matches!(to_dir_target, HandleTarget::VirtualMultiRoot)
        {
            nfs_stat::NFS3ERR_ROFS
        } else {
            nfs_stat::NFS3ERR_NOTDIR
        };
        w.write_u32(status);
        w.write_wcc_data(&WccData {
            before: from_before,
            after: from_before_fattr,
        });
        w.write_wcc_data(&WccData {
            before: to_before,
            after: to_before_fattr,
        });
        return Ok(w.into_vec());
    };

    let (from_vol, to_vol) = (*from_vol, *to_vol);
    let (Ok(from_dir_path), Ok(to_dir_path)) = (
        state.handles.host_path(from_vol, from_dir_rel),
        state.handles.host_path(to_vol, to_dir_rel),
    ) else {
        w.write_u32(nfs_stat::NFS3ERR_STALE);
        w.write_wcc_data(&WccData::default());
        w.write_wcc_data(&WccData::default());
        return Ok(w.into_vec());
    };

    let from_rel = if from_dir_rel.as_os_str().is_empty() {
        PathBuf::from(&from.name)
    } else {
        from_dir_rel.join(&from.name)
    };
    let to_rel = if to_dir_rel.as_os_str().is_empty() {
        PathBuf::from(&to.name)
    } else {
        to_dir_rel.join(&to.name)
    };
    let from_path = from_dir_path.join(&from.name);
    let to_path = to_dir_path.join(&to.name);

    // Handle RAM-virtualized macOS junk source if absent on physical disk.
    if std::fs::symlink_metadata(&from_path).is_err()
        && state.handles.virtualize_macos_junk()
        && is_macos_junk_name(&from.name)
    {
        if let Some((_, junk_file)) = state.handles.lookup_junk(from_dir_id, &from.name) {
            let status = if is_macos_junk_name(&to.name)
                && std::fs::symlink_metadata(&to_path).is_err()
            {
                state
                    .handles
                    .rename_junk(from_dir_id, &from.name, to_dir_id, to.name.clone())
                    .err()
                    .unwrap_or(nfs_stat::NFS3_OK)
            } else {
                // Materialize virtual junk file onto disk if renamed to a real filename,
                // strictly refusing directories and escaping/dangling symlinks.
                let dst_check: std::result::Result<bool, u32> =
                    match std::fs::symlink_metadata(&to_path) {
                        Ok(meta) => {
                            if meta.file_type().is_dir() {
                                Err(nfs_stat::NFS3ERR_ISDIR)
                            } else {
                                state
                                    .handles
                                    .verify_existing_within_volume(to_vol, &to_path)
                                    .map(|_| meta.file_type().is_symlink())
                            }
                        }
                        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
                        Err(err) => Err(io_err_to_nfs3(&err)),
                    };

                match dst_check {
                    Err(status) => status,
                    Ok(dst_is_inroot_symlink) => {
                        if let Some(dst_id) = state.handles.find_physical_id(to_vol, &to_rel) {
                            state.open_files.evict_fileid(dst_id);
                        }
                        // Replace in-root symlink inode rather than writing through its target.
                        if dst_is_inroot_symlink {
                            if let Err(err) = std::fs::remove_file(&to_path) {
                                let from_after =
                                    stat_target(state, from_dir_id, &from_dir_target, cred).ok();
                                let to_after =
                                    stat_target(state, to_dir_id, &to_dir_target, cred).ok();
                                w.write_u32(io_err_to_nfs3(&err));
                                w.write_wcc_data(&WccData {
                                    before: from_before,
                                    after: from_after,
                                });
                                w.write_wcc_data(&WccData {
                                    before: to_before,
                                    after: to_after,
                                });
                                return Ok(w.into_vec());
                            }
                        }
                        match std::fs::write(&to_path, &junk_file.data) {
                            Ok(()) => {
                                state.handles.remove_junk(from_dir_id, &from.name);
                                let _ = state.handles.get_or_insert_physical(to_vol, to_rel);
                                nfs_stat::NFS3_OK
                            }
                            Err(err) => io_err_to_nfs3(&err),
                        }
                    }
                }
            };
            let from_after = stat_target(state, from_dir_id, &from_dir_target, cred).ok();
            let to_after = stat_target(state, to_dir_id, &to_dir_target, cred).ok();
            w.write_u32(status);
            w.write_wcc_data(&WccData {
                before: from_before,
                after: from_after,
            });
            w.write_wcc_data(&WccData {
                before: to_before,
                after: to_after,
            });
            return Ok(w.into_vec());
        }
    }

    if let Err(status) = state
        .handles
        .verify_existing_within_volume(from_vol, &from_path)
    {
        w.write_u32(status);
        w.write_wcc_data(&WccData {
            before: from_before,
            after: from_before_fattr,
        });
        w.write_wcc_data(&WccData {
            before: to_before,
            after: to_before_fattr,
        });
        return Ok(w.into_vec());
    }

    // Evict cached OS handles for BOTH source (and subtree) and destination BEFORE renaming!
    let mut ids_to_evict = state.handles.physical_ids_under(from_vol, &from_rel);
    ids_to_evict.extend(state.handles.physical_ids_under(to_vol, &to_rel));
    state.open_files.evict_fileids(&ids_to_evict);

    let rename_res = rename_with_windows_replace(&from_path, &to_path);

    match rename_res {
        Ok(()) => {
            state
                .handles
                .rename_physical(from_vol, &from_rel, to_vol, &to_rel);
            state.handles.remove_exclusive_verf(from_dir_id, &from.name);
            state.handles.remove_exclusive_verf(to_dir_id, &to.name);
            let from_after = stat_target(state, from_dir_id, &from_dir_target, cred).ok();
            let to_after = stat_target(state, to_dir_id, &to_dir_target, cred).ok();
            w.write_u32(nfs_stat::NFS3_OK);
            w.write_wcc_data(&WccData {
                before: from_before,
                after: from_after,
            });
            w.write_wcc_data(&WccData {
                before: to_before,
                after: to_after,
            });
        }
        Err(err) => {
            let from_after = stat_target(state, from_dir_id, &from_dir_target, cred).ok();
            let to_after = stat_target(state, to_dir_id, &to_dir_target, cred).ok();
            w.write_u32(io_err_to_nfs3(&err));
            w.write_wcc_data(&WccData {
                before: from_before,
                after: from_after,
            });
            w.write_wcc_data(&WccData {
                before: to_before,
                after: to_after,
            });
        }
    }

    Ok(w.into_vec())
}

fn rename_with_windows_replace(from_path: &Path, to_path: &Path) -> io::Result<()> {
    #[cfg(not(windows))]
    {
        std::fs::rename(from_path, to_path)
    }

    #[cfg(windows)]
    {
        match std::fs::rename(from_path, to_path) {
            Ok(()) => Ok(()),
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::AlreadyExists | io::ErrorKind::PermissionDenied
                ) && from_path != to_path =>
            {
                if let Ok(meta) = std::fs::symlink_metadata(to_path) {
                    if meta.is_file() {
                        std::fs::remove_file(to_path)?;
                        return std::fs::rename(from_path, to_path);
                    }
                }
                Err(err)
            }
            Err(err) => Err(err),
        }
    }
}

struct DirListEntry {
    fileid: u64,
    name: String,
    attr: Option<Fattr3>,
    fh: Option<[u8; NFS3_FHSIZE]>,
}

fn collect_dir_entries(
    state: &NfsExportState,
    dir_id: u64,
    dir_target: &HandleTarget,
    cred: CallerCred,
    include_plus: bool,
) -> std::result::Result<Vec<DirListEntry>, u32> {
    let mut entries = Vec::new();

    // Index 0: "."
    let dot_attr = if include_plus {
        stat_target(state, dir_id, dir_target, cred).ok()
    } else {
        None
    };
    entries.push(DirListEntry {
        fileid: dir_id,
        name: ".".to_string(),
        attr: dot_attr,
        fh: include_plus.then(|| state.handles.encode_fh(dir_id)),
    });

    // Index 1: ".."
    let parent_id = state.handles.parent_fileid(dir_id, dir_target);
    let parent_fh = state.handles.encode_fh(parent_id);
    let parent_attr = if include_plus {
        state
            .handles
            .resolve_fh(&parent_fh)
            .ok()
            .and_then(|(pid, pt)| stat_target(state, pid, &pt, cred).ok())
    } else {
        None
    };
    entries.push(DirListEntry {
        fileid: parent_id,
        name: "..".to_string(),
        attr: parent_attr,
        fh: include_plus.then_some(parent_fh),
    });

    let mut children: Vec<DirListEntry> = Vec::new();

    match dir_target {
        HandleTarget::VirtualMultiRoot => {
            for (idx, vol) in state.handles.topology().all_volumes().iter().enumerate() {
                let id = state.handles.get_or_insert_physical(idx, PathBuf::new());
                let attr = if include_plus {
                    std::fs::symlink_metadata(&vol.canonical_root)
                        .ok()
                        .map(|m| metadata_to_fattr3(&m, id, state.handles.fsid(), cred))
                } else {
                    None
                };
                children.push(DirListEntry {
                    fileid: id,
                    name: vol.segment.clone(),
                    attr,
                    fh: include_plus.then(|| state.handles.encode_fh(id)),
                });
            }
        }
        HandleTarget::VirtualJunk { .. } => return Err(nfs_stat::NFS3ERR_NOTDIR),
        HandleTarget::Physical {
            volume_idx,
            rel_path,
        } => {
            let dir_path = state.handles.host_path(*volume_idx, rel_path)?;
            let read_dir = std::fs::read_dir(&dir_path).map_err(|e| io_err_to_nfs3(&e))?;
            let mut real_names = std::collections::HashSet::new();

            for item in read_dir {
                let Ok(entry) = item else { continue };
                let Some(name_str) = entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                if validate_component_name(&name_str).is_err() {
                    continue;
                }
                let entry_path = entry.path();
                let Ok(meta) = std::fs::symlink_metadata(&entry_path) else {
                    continue;
                };
                // Omit escaping or dangling symlinks from directory listings.
                if meta.file_type().is_symlink()
                    && state
                        .handles
                        .verify_existing_within_volume(*volume_idx, &entry_path)
                        .is_err()
                {
                    continue;
                }

                real_names.insert(name_str.clone());
                let child_rel = if rel_path.as_os_str().is_empty() {
                    PathBuf::from(&name_str)
                } else {
                    rel_path.join(&name_str)
                };
                let child_id = state.handles.get_or_insert_physical(*volume_idx, child_rel);
                let attr = include_plus
                    .then(|| metadata_to_fattr3(&meta, child_id, state.handles.fsid(), cred));
                children.push(DirListEntry {
                    fileid: child_id,
                    name: name_str,
                    attr,
                    fh: include_plus.then(|| state.handles.encode_fh(child_id)),
                });
            }

            if state.handles.virtualize_macos_junk() {
                for (name, junk_id, junk_file) in state.handles.list_junk_children(dir_id) {
                    if real_names.contains(&name) {
                        continue;
                    }
                    let attr =
                        include_plus.then(|| junk_file.to_fattr3(cred, state.handles.fsid()));
                    children.push(DirListEntry {
                        fileid: junk_id,
                        name,
                        attr,
                        fh: include_plus.then(|| state.handles.encode_fh(junk_id)),
                    });
                }
            }
        }
    }

    children.sort_by(|a, b| a.name.cmp(&b.name));
    entries.extend(children);
    Ok(entries)
}

fn handle_readdir(
    state: &NfsExportState,
    cred: CallerCred,
    r: &mut XdrReader<'_>,
) -> std::result::Result<Vec<u8>, XdrError> {
    let fh_raw = r.read_opaque(64)?;
    let cookie = r.read_u64()?;
    let _cookieverf = r.read_fixed_opaque::<NFS3_COOKIEVERFSIZE>()?;
    let count = r.read_u32()?;

    let (dir_id, dir_target) = match state.handles.resolve_fh(&fh_raw) {
        Ok(res) => res,
        Err(status) => {
            let mut w = XdrWriter::with_capacity(16);
            w.write_u32(status);
            w.write_post_op_attr(None);
            return Ok(w.into_vec());
        }
    };
    let dir_attr = stat_target(state, dir_id, &dir_target, cred).ok();
    let entries = match collect_dir_entries(state, dir_id, &dir_target, cred, false) {
        Ok(list) => list,
        Err(status) => {
            let mut w = XdrWriter::with_capacity(96);
            w.write_u32(status);
            w.write_post_op_attr(dir_attr.as_ref());
            return Ok(w.into_vec());
        }
    };

    let start_idx = usize::try_from(cookie).unwrap_or(entries.len());
    let dir_attr_bytes = if dir_attr.is_some() { 88 } else { 4 };
    // status(4) + dir_attr + cookieverf(8) + trailing value_follows(4) + eof(4).
    let base_bytes = 20 + dir_attr_bytes;
    let max_bytes = count as usize;

    let mut chosen = Vec::new();
    let mut used = base_bytes;
    let mut next_idx = start_idx.min(entries.len());

    while next_idx < entries.len() {
        let entry = &entries[next_idx];
        // value_follows(4) + fileid(8) + name_len(4) + padded_name + cookie(8).
        let entry_bytes = 24 + xdr_padded_len(entry.name.len());
        if used + entry_bytes > max_bytes {
            break;
        }
        used += entry_bytes;
        chosen.push((next_idx, entry));
        next_idx += 1;
    }

    if chosen.is_empty() && start_idx < entries.len() {
        let mut w = XdrWriter::with_capacity(96);
        w.write_u32(nfs_stat::NFS3ERR_TOOSMALL);
        w.write_post_op_attr(dir_attr.as_ref());
        return Ok(w.into_vec());
    }

    let eof = next_idx >= entries.len();
    let mut w = XdrWriter::with_capacity(used);
    w.write_u32(nfs_stat::NFS3_OK);
    w.write_post_op_attr(dir_attr.as_ref());
    w.write_fixed_opaque(&state.cookieverf());
    for (idx, entry) in chosen {
        w.write_bool(true);
        w.write_u64(entry.fileid);
        w.write_string(&entry.name);
        w.write_u64((idx as u64) + 1);
    }
    w.write_bool(false);
    w.write_bool(eof);
    debug_assert!(w.len() <= max_bytes || entries.len() <= start_idx);
    Ok(w.into_vec())
}

fn handle_readdirplus(
    state: &NfsExportState,
    cred: CallerCred,
    r: &mut XdrReader<'_>,
) -> std::result::Result<Vec<u8>, XdrError> {
    let fh_raw = r.read_opaque(64)?;
    let cookie = r.read_u64()?;
    let _cookieverf = r.read_fixed_opaque::<NFS3_COOKIEVERFSIZE>()?;
    let dircount = r.read_u32()?;
    let maxcount = r.read_u32()?;

    let (dir_id, dir_target) = match state.handles.resolve_fh(&fh_raw) {
        Ok(res) => res,
        Err(status) => {
            let mut w = XdrWriter::with_capacity(16);
            w.write_u32(status);
            w.write_post_op_attr(None);
            return Ok(w.into_vec());
        }
    };
    let dir_attr = stat_target(state, dir_id, &dir_target, cred).ok();
    let entries = match collect_dir_entries(state, dir_id, &dir_target, cred, true) {
        Ok(list) => list,
        Err(status) => {
            let mut w = XdrWriter::with_capacity(96);
            w.write_u32(status);
            w.write_post_op_attr(dir_attr.as_ref());
            return Ok(w.into_vec());
        }
    };

    let start_idx = usize::try_from(cookie).unwrap_or(entries.len());
    let dir_attr_bytes = if dir_attr.is_some() { 88 } else { 4 };
    let base_bytes = 20 + dir_attr_bytes;
    let max_bytes = maxcount as usize;
    let dir_budget = dircount as usize;

    let mut chosen = Vec::new();
    let mut used_max = base_bytes;
    let mut used_dir = 0usize;
    let mut next_idx = start_idx.min(entries.len());

    while next_idx < entries.len() {
        let entry = &entries[next_idx];
        let name_padded = xdr_padded_len(entry.name.len());
        let attr_bytes = if entry.attr.is_some() { 88 } else { 4 };
        let fh_bytes = if entry.fh.is_some() {
            4 + 4 + NFS3_FHSIZE
        } else {
            4
        };
        let entry_max = 24 + name_padded + attr_bytes + fh_bytes;
        let entry_dir = 20 + name_padded;

        if used_max + entry_max > max_bytes {
            break;
        }
        if !chosen.is_empty() && dir_budget > 0 && used_dir + entry_dir > dir_budget {
            break;
        }
        used_max += entry_max;
        used_dir += entry_dir;
        chosen.push((next_idx, entry));
        next_idx += 1;
    }

    if chosen.is_empty() && start_idx < entries.len() {
        let mut w = XdrWriter::with_capacity(96);
        w.write_u32(nfs_stat::NFS3ERR_TOOSMALL);
        w.write_post_op_attr(dir_attr.as_ref());
        return Ok(w.into_vec());
    }

    let eof = next_idx >= entries.len();
    let mut w = XdrWriter::with_capacity(used_max);
    w.write_u32(nfs_stat::NFS3_OK);
    w.write_post_op_attr(dir_attr.as_ref());
    w.write_fixed_opaque(&state.cookieverf());
    for (idx, entry) in chosen {
        w.write_bool(true);
        w.write_u64(entry.fileid);
        w.write_string(&entry.name);
        w.write_u64((idx as u64) + 1);
        w.write_post_op_attr(entry.attr.as_ref());
        w.write_post_op_fh3(entry.fh.as_ref());
    }
    w.write_bool(false);
    w.write_bool(eof);
    debug_assert!(w.len() <= max_bytes || entries.len() <= start_idx);
    Ok(w.into_vec())
}

fn handle_fsstat(
    state: &NfsExportState,
    cred: CallerCred,
    r: &mut XdrReader<'_>,
) -> std::result::Result<Vec<u8>, XdrError> {
    let fh_raw = r.read_opaque(64)?;
    let mut w = XdrWriter::with_capacity(160);

    let (fileid, target) = match state.handles.resolve_fh(&fh_raw) {
        Ok(res) => res,
        Err(status) => {
            w.write_u32(status);
            w.write_post_op_attr(None);
            return Ok(w.into_vec());
        }
    };
    let attr = stat_target(state, fileid, &target, cred).ok();

    let (tbytes, fbytes, abytes, tfiles, ffiles, afiles) = match &target {
        HandleTarget::Physical { volume_idx, .. } => state
            .handles
            .topology()
            .volume(*volume_idx)
            .and_then(|v| query_path_space(&v.canonical_root))
            .unwrap_or(FALLBACK_FSSTAT),
        HandleTarget::VirtualMultiRoot | HandleTarget::VirtualJunk { .. } => {
            let mut sum = (0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
            let mut any = false;
            for vol in state.handles.topology().all_volumes() {
                if let Some(s) = query_path_space(&vol.canonical_root) {
                    any = true;
                    sum.0 = sum.0.saturating_add(s.0);
                    sum.1 = sum.1.saturating_add(s.1);
                    sum.2 = sum.2.saturating_add(s.2);
                    sum.3 = sum.3.saturating_add(s.3);
                    sum.4 = sum.4.saturating_add(s.4);
                    sum.5 = sum.5.saturating_add(s.5);
                }
            }
            if any {
                sum
            } else {
                FALLBACK_FSSTAT
            }
        }
    };

    w.write_u32(nfs_stat::NFS3_OK);
    w.write_post_op_attr(attr.as_ref());
    w.write_u64(tbytes);
    w.write_u64(fbytes);
    w.write_u64(abytes);
    w.write_u64(tfiles);
    w.write_u64(ffiles);
    w.write_u64(afiles);
    w.write_u32(0); // invarsec
    Ok(w.into_vec())
}

fn handle_fsinfo(
    state: &NfsExportState,
    cred: CallerCred,
    r: &mut XdrReader<'_>,
) -> std::result::Result<Vec<u8>, XdrError> {
    let fh_raw = r.read_opaque(64)?;
    let mut w = XdrWriter::with_capacity(144);

    let (fileid, target) = match state.handles.resolve_fh(&fh_raw) {
        Ok(res) => res,
        Err(status) => {
            w.write_u32(status);
            w.write_post_op_attr(None);
            return Ok(w.into_vec());
        }
    };
    let attr = stat_target(state, fileid, &target, cred).ok();

    w.write_u32(nfs_stat::NFS3_OK);
    w.write_post_op_attr(attr.as_ref());
    w.write_u32(MAX_IO_BYTES); // rtmax
    w.write_u32(MAX_IO_BYTES); // rtpref
    w.write_u32(4096); // rtmult
    w.write_u32(MAX_IO_BYTES); // wtmax
    w.write_u32(MAX_IO_BYTES); // wtpref
    w.write_u32(4096); // wtmult
    w.write_u32(PREFERRED_READDIR_BYTES); // dtpref
    w.write_u64(u64::MAX); // maxfilesize
    w.write_nfstime3(NfsTime3 {
        seconds: 0,
        nseconds: 1_000,
    });
    w.write_u32(fsinfo_props::FSF3_HOMOGENEOUS | fsinfo_props::FSF3_CANSETTIME);
    Ok(w.into_vec())
}

fn handle_pathconf(
    state: &NfsExportState,
    cred: CallerCred,
    r: &mut XdrReader<'_>,
) -> std::result::Result<Vec<u8>, XdrError> {
    let fh_raw = r.read_opaque(64)?;
    let mut w = XdrWriter::with_capacity(128);

    let (fileid, target) = match state.handles.resolve_fh(&fh_raw) {
        Ok(res) => res,
        Err(status) => {
            w.write_u32(status);
            w.write_post_op_attr(None);
            return Ok(w.into_vec());
        }
    };
    let attr = stat_target(state, fileid, &target, cred).ok();

    w.write_u32(nfs_stat::NFS3_OK);
    w.write_post_op_attr(attr.as_ref());
    w.write_u32(1); // linkmax
    w.write_u32(255); // name_max
    w.write_bool(true); // no_trunc
    w.write_bool(true); // chown_restricted
    w.write_bool(cfg!(windows)); // case_insensitive
    w.write_bool(true); // case_preserving
    Ok(w.into_vec())
}

fn handle_commit(
    state: &NfsExportState,
    cred: CallerCred,
    r: &mut XdrReader<'_>,
) -> std::result::Result<Vec<u8>, XdrError> {
    let fh_raw = r.read_opaque(64)?;
    let _offset = r.read_u64()?;
    let _count = r.read_u32()?;

    let mut w = XdrWriter::with_capacity(144);
    let (fileid, target) = match state.handles.resolve_fh(&fh_raw) {
        Ok(res) => res,
        Err(status) => {
            w.write_u32(status);
            w.write_wcc_data(&WccData::default());
            return Ok(w.into_vec());
        }
    };
    let before_fattr = stat_target(state, fileid, &target, cred).ok();
    let before_wcc = before_fattr.map(WccAttr::from);

    if matches!(target, HandleTarget::Physical { .. }) {
        if let Some(arc) = state.open_files.get_existing(fileid, true) {
            let guard = arc.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(file) = guard.as_ref() {
                if let Err(err) = file.sync_all() {
                    let after = stat_target(state, fileid, &target, cred).ok();
                    w.write_u32(io_err_to_nfs3(&err));
                    w.write_wcc_data(&WccData {
                        before: before_wcc,
                        after,
                    });
                    return Ok(w.into_vec());
                }
            }
        }
    }

    let after = stat_target(state, fileid, &target, cred).ok();
    w.write_u32(nfs_stat::NFS3_OK);
    w.write_wcc_data(&WccData {
        before: before_wcc,
        after,
    });
    w.write_fixed_opaque(&state.writeverf);
    Ok(w.into_vec())
}

// ---------------------------------------------------------------------------
// Cross-platform filesystem capacity query (FSSTAT)
// ---------------------------------------------------------------------------

const FALLBACK_FSSTAT: (u64, u64, u64, u64, u64, u64) = (
    16 * 1024 * 1024 * 1024,
    8 * 1024 * 1024 * 1024,
    8 * 1024 * 1024 * 1024,
    1_000_000,
    500_000,
    500_000,
);

#[cfg(unix)]
fn query_path_space(path: &Path) -> Option<(u64, u64, u64, u64, u64, u64)> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut st) };
    if rc != 0 {
        return None;
    }
    #[allow(clippy::unnecessary_cast)]
    let frsize = if st.f_frsize > 0 {
        st.f_frsize as u64
    } else {
        st.f_bsize as u64
    };
    #[allow(clippy::unnecessary_cast)]
    let tbytes = (st.f_blocks as u64).saturating_mul(frsize);
    #[allow(clippy::unnecessary_cast)]
    let fbytes = (st.f_bfree as u64).saturating_mul(frsize);
    #[allow(clippy::unnecessary_cast)]
    let abytes = (st.f_bavail as u64).saturating_mul(frsize);
    #[allow(clippy::unnecessary_cast)]
    let tfiles = st.f_files as u64;
    #[allow(clippy::unnecessary_cast)]
    let ffiles = st.f_ffree as u64;
    #[allow(clippy::unnecessary_cast)]
    let afiles = st.f_favail as u64;
    Some((tbytes, fbytes, abytes, tfiles, ffiles, afiles))
}

#[cfg(windows)]
fn query_path_space(path: &Path) -> Option<(u64, u64, u64, u64, u64, u64)> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetDiskFreeSpaceExW(
            lp_directory_name: *const u16,
            lp_free_bytes_available_to_caller: *mut u64,
            lp_total_number_of_bytes: *mut u64,
            lp_total_number_of_free_bytes: *mut u64,
        ) -> i32;
    }

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut avail: u64 = 0;
    let mut total: u64 = 0;
    let mut free: u64 = 0;
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut avail, &mut total, &mut free) };
    if ok == 0 {
        return None;
    }
    Some((total, free, avail, 1_000_000, 500_000, 500_000))
}

#[cfg(not(any(unix, windows)))]
fn query_path_space(_path: &Path) -> Option<(u64, u64, u64, u64, u64, u64)> {
    None
}

// ---------------------------------------------------------------------------
// Comprehensive Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nfs::handle_table::{
        is_windows_reserved_name, MAX_VIRTUAL_JUNK_ENTRIES, MAX_VIRTUAL_JUNK_TOTAL_BYTES,
    };
    use crate::nfs::xdr::{write_rpc_record, MAX_RPC_RECORD_BYTES, MSG_TYPE_CALL, MSG_TYPE_REPLY};
    use crate::webdav::WebDavVolume;
    use std::sync::atomic::{AtomicU64, Ordering};
    use tokio::io::DuplexStream;

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDirGuard(PathBuf);

    impl TempDirGuard {
        fn new(prefix: &str) -> Self {
            let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "tailcable-nfs-test-{prefix}-{}-{id}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn build_rpc_call(
        xid: u32,
        prog: u32,
        vers: u32,
        proc_num: u32,
        uid_gid: Option<(u32, u32)>,
        args: &[u8],
    ) -> Vec<u8> {
        let mut w = XdrWriter::with_capacity(64 + args.len());
        w.write_u32(xid);
        w.write_u32(MSG_TYPE_CALL);
        w.write_u32(RPC_VERSION);
        w.write_u32(prog);
        w.write_u32(vers);
        w.write_u32(proc_num);
        match uid_gid {
            Some((uid, gid)) => {
                let mut cred = XdrWriter::new();
                cred.write_u32(0); // stamp
                cred.write_string("mac-client");
                cred.write_u32(uid);
                cred.write_u32(gid);
                cred.write_u32(0); // auxiliary gids
                w.write_u32(AUTH_UNIX);
                w.write_opaque(&cred.into_vec());
            }
            None => {
                w.write_u32(AUTH_NONE);
                w.write_u32(0);
            }
        }
        w.write_u32(AUTH_NONE);
        w.write_u32(0);
        w.write_raw(args);
        w.into_vec()
    }

    async fn rpc_call(
        stream: &mut DuplexStream,
        xid: u32,
        prog: u32,
        vers: u32,
        proc_num: u32,
        uid_gid: Option<(u32, u32)>,
        args: &[u8],
    ) -> Vec<u8> {
        let req = build_rpc_call(xid, prog, vers, proc_num, uid_gid, args);
        write_rpc_record(stream, &req).await.unwrap();
        let rep = read_rpc_record(stream).await.unwrap().unwrap();
        let mut r = XdrReader::new(&rep);
        assert_eq!(r.read_u32().unwrap(), xid);
        assert_eq!(r.read_u32().unwrap(), MSG_TYPE_REPLY);
        assert_eq!(r.read_u32().unwrap(), 0); // MSG_ACCEPTED
        let _verf_flavor = r.read_u32().unwrap();
        let _verf = r.read_opaque(400).unwrap();
        assert_eq!(r.read_u32().unwrap(), ACCEPT_SUCCESS);
        let rest_len = r.remaining();
        rep[rep.len() - rest_len..].to_vec()
    }

    fn read_fattr3(r: &mut XdrReader<'_>) -> Fattr3 {
        Fattr3 {
            ftype: r.read_u32().unwrap(),
            mode: r.read_u32().unwrap(),
            nlink: r.read_u32().unwrap(),
            uid: r.read_u32().unwrap(),
            gid: r.read_u32().unwrap(),
            size: r.read_u64().unwrap(),
            used: r.read_u64().unwrap(),
            rdev1: r.read_u32().unwrap(),
            rdev2: r.read_u32().unwrap(),
            fsid: r.read_u64().unwrap(),
            fileid: r.read_u64().unwrap(),
            atime: r.read_nfstime3().unwrap(),
            mtime: r.read_nfstime3().unwrap(),
            ctime: r.read_nfstime3().unwrap(),
        }
    }

    fn skip_post_op_attr(r: &mut XdrReader<'_>) -> Option<Fattr3> {
        if r.read_bool().unwrap() {
            Some(read_fattr3(r))
        } else {
            None
        }
    }

    fn skip_wcc_data(r: &mut XdrReader<'_>) -> Option<Fattr3> {
        if r.read_bool().unwrap() {
            let _ = r.read_u64().unwrap();
            let _ = r.read_nfstime3().unwrap();
            let _ = r.read_nfstime3().unwrap();
        }
        skip_post_op_attr(r)
    }

    fn write_empty_sattr3(w: &mut XdrWriter, size: Option<u64>) {
        w.write_bool(false); // mode
        w.write_bool(false); // uid
        w.write_bool(false); // gid
        match size {
            Some(sz) => {
                w.write_bool(true);
                w.write_u64(sz);
            }
            None => w.write_bool(false),
        }
        w.write_u32(0); // atime DONT_CHANGE
        w.write_u32(0); // mtime DONT_CHANGE
    }

    #[tokio::test]
    async fn xdr_multi_fragment_record_marking_and_dos_cap() {
        let (mut tx, mut rx) = tokio::io::duplex(4096);
        // Write a 2-fragment ONC-RPC record (bit 31 clear on first, set on second).
        let part1 = b"hello-";
        let part2 = b"nfsv3!";
        tx.write_all(&(part1.len() as u32).to_be_bytes())
            .await
            .unwrap();
        tx.write_all(part1).await.unwrap();
        tx.write_all(&(0x8000_0000u32 | (part2.len() as u32)).to_be_bytes())
            .await
            .unwrap();
        tx.write_all(part2).await.unwrap();
        tx.flush().await.unwrap();

        let assembled = read_rpc_record(&mut rx).await.unwrap().unwrap();
        assert_eq!(assembled, b"hello-nfsv3!");

        // Oversized record exceeding MAX_RPC_RECORD_BYTES is rejected before allocation.
        let oversized_hdr = 0x8000_0000u32 | ((MAX_RPC_RECORD_BYTES as u32) + 4);
        tx.write_all(&oversized_hdr.to_be_bytes()).await.unwrap();
        tx.flush().await.unwrap();
        let err = read_rpc_record(&mut rx).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);

        // Windows reserved device name detector check.
        assert!(is_windows_reserved_name("CON"));
        assert!(is_windows_reserved_name("nul.txt"));
        assert!(is_windows_reserved_name("com9"));
        assert!(!is_windows_reserved_name("config.toml"));
    }

    #[tokio::test]
    async fn mountv3_and_nfsv3_full_rw_crud_seek_rename_pagination_and_fsinfo() {
        let tmp = TempDirGuard::new("crud");
        let export = WebDavExportRoot::SingleVolume {
            name: "Drive E".to_string(),
            path: tmp.path().to_path_buf(),
        };
        let state = Arc::new(NfsExportState::new(export, NfsServerConfig::default()).unwrap());
        let cancel = CancellationToken::new();
        let (mut client, server) = tokio::io::duplex(256 * 1024);

        let srv_state = Arc::clone(&state);
        let srv_cancel = cancel.clone();
        let srv = tokio::spawn(async move {
            serve_nfs_stream(srv_state, server, srv_cancel)
                .await
                .unwrap();
        });

        let cred = Some((502, 20));

        // 1. MOUNTv3 NULL, EXPORT, MNT ("/Drive_E")
        let _ = rpc_call(
            &mut client,
            1,
            PROG_MOUNT,
            MOUNT_V3,
            mount_proc::NULL,
            cred,
            &[],
        )
        .await;
        let exp = rpc_call(
            &mut client,
            2,
            PROG_MOUNT,
            MOUNT_V3,
            mount_proc::EXPORT,
            cred,
            &[],
        )
        .await;
        let mut er = XdrReader::new(&exp);
        assert!(er.read_bool().unwrap());
        assert_eq!(er.read_string(64).unwrap(), "/");

        let mut mnt_args = XdrWriter::new();
        mnt_args.write_string("/Drive_E");
        let mnt_rep = rpc_call(
            &mut client,
            3,
            PROG_MOUNT,
            MOUNT_V3,
            mount_proc::MNT,
            cred,
            &mnt_args.into_vec(),
        )
        .await;
        let mut mr = XdrReader::new(&mnt_rep);
        assert_eq!(mr.read_u32().unwrap(), mount_stat::MNT3_OK);
        let root_fh = mr.read_opaque(64).unwrap();
        assert_eq!(root_fh.len(), NFS3_FHSIZE);
        let n_flavors = mr.read_u32().unwrap();
        assert_eq!(n_flavors, 2);
        assert_eq!(mr.read_u32().unwrap(), AUTH_NONE);
        assert_eq!(mr.read_u32().unwrap(), AUTH_UNIX);

        // 2. GETATTR on root verifies AUTH_UNIX uid/gid stamping (502, 20) & POSIX 0o755.
        let mut ga = XdrWriter::new();
        ga.write_opaque(&root_fh);
        let ga_rep = rpc_call(
            &mut client,
            4,
            PROG_NFS,
            NFS_V3,
            nfs_proc::GETATTR,
            cred,
            &ga.into_vec(),
        )
        .await;
        let mut gr = XdrReader::new(&ga_rep);
        assert_eq!(gr.read_u32().unwrap(), nfs_stat::NFS3_OK);
        let root_attr = read_fattr3(&mut gr);
        assert_eq!(root_attr.ftype, ftype3::NF3DIR);
        assert_eq!(root_attr.mode, 0o755);
        assert_eq!(root_attr.uid, 502);
        assert_eq!(root_attr.gid, 20);
        assert_eq!(root_attr.fileid, ROOT_FILEID);

        // 3. FSSTAT, FSINFO, PATHCONF
        let mut fh_only = XdrWriter::new();
        fh_only.write_opaque(&root_fh);
        let fh_only_bytes = fh_only.into_vec();

        let fsstat_rep = rpc_call(
            &mut client,
            5,
            PROG_NFS,
            NFS_V3,
            nfs_proc::FSSTAT,
            cred,
            &fh_only_bytes,
        )
        .await;
        let mut sr = XdrReader::new(&fsstat_rep);
        assert_eq!(sr.read_u32().unwrap(), nfs_stat::NFS3_OK);
        let _ = skip_post_op_attr(&mut sr);
        let tbytes = sr.read_u64().unwrap();
        assert!(tbytes > 0);

        let fsinfo_rep = rpc_call(
            &mut client,
            6,
            PROG_NFS,
            NFS_V3,
            nfs_proc::FSINFO,
            cred,
            &fh_only_bytes,
        )
        .await;
        let mut ir = XdrReader::new(&fsinfo_rep);
        assert_eq!(ir.read_u32().unwrap(), nfs_stat::NFS3_OK);
        let _ = skip_post_op_attr(&mut ir);
        assert_eq!(ir.read_u32().unwrap(), 131_072); // rtmax
        assert_eq!(ir.read_u32().unwrap(), 131_072); // rtpref
        assert_eq!(ir.read_u32().unwrap(), 4096); // rtmult
        assert_eq!(ir.read_u32().unwrap(), 131_072); // wtmax
        assert_eq!(ir.read_u32().unwrap(), 131_072); // wtpref
        assert_eq!(ir.read_u32().unwrap(), 4096); // wtmult
        assert_eq!(ir.read_u32().unwrap(), 32_768); // dtpref
        assert_eq!(ir.read_u64().unwrap(), u64::MAX); // maxfilesize

        let pathconf_rep = rpc_call(
            &mut client,
            7,
            PROG_NFS,
            NFS_V3,
            nfs_proc::PATHCONF,
            cred,
            &fh_only_bytes,
        )
        .await;
        let mut pr = XdrReader::new(&pathconf_rep);
        assert_eq!(pr.read_u32().unwrap(), nfs_stat::NFS3_OK);
        let _ = skip_post_op_attr(&mut pr);
        assert_eq!(pr.read_u32().unwrap(), 1); // linkmax
        assert_eq!(pr.read_u32().unwrap(), 255); // name_max
        assert!(pr.read_bool().unwrap()); // no_trunc
        assert!(pr.read_bool().unwrap()); // chown_restricted
        assert_eq!(pr.read_bool().unwrap(), cfg!(windows)); // case_insensitive
        assert!(pr.read_bool().unwrap()); // case_preserving

        // 4. CREATE: UNCHECKED, GUARDED (EEXIST), EXCLUSIVE (idempotent retry + mismatch EEXIST)
        let mut cr_u = XdrWriter::new();
        cr_u.write_opaque(&root_fh);
        cr_u.write_string("数据.bin");
        cr_u.write_u32(create_mode::UNCHECKED);
        write_empty_sattr3(&mut cr_u, None);
        let cr_u_rep = rpc_call(
            &mut client,
            8,
            PROG_NFS,
            NFS_V3,
            nfs_proc::CREATE,
            cred,
            &cr_u.into_vec(),
        )
        .await;
        let mut r1 = XdrReader::new(&cr_u_rep);
        assert_eq!(r1.read_u32().unwrap(), nfs_stat::NFS3_OK);
        assert!(r1.read_bool().unwrap());
        let file_fh = r1.read_opaque(64).unwrap();

        // GUARDED on existing -> NFS3ERR_EXIST
        let mut cr_g = XdrWriter::new();
        cr_g.write_opaque(&root_fh);
        cr_g.write_string("数据.bin");
        cr_g.write_u32(create_mode::GUARDED);
        write_empty_sattr3(&mut cr_g, None);
        let cr_g_rep = rpc_call(
            &mut client,
            9,
            PROG_NFS,
            NFS_V3,
            nfs_proc::CREATE,
            cred,
            &cr_g.into_vec(),
        )
        .await;
        assert_eq!(
            XdrReader::new(&cr_g_rep).read_u32().unwrap(),
            nfs_stat::NFS3ERR_EXIST
        );

        // EXCLUSIVE create -> OK, retry same verf -> OK, retry different verf -> EXIST
        let verf1 = [1u8, 2, 3, 4, 5, 6, 7, 8];
        let verf2 = [9u8, 9, 9, 9, 9, 9, 9, 9];
        for (xid, verf, expected) in [
            (10, verf1, nfs_stat::NFS3_OK),
            (11, verf1, nfs_stat::NFS3_OK),
            (12, verf2, nfs_stat::NFS3ERR_EXIST),
        ] {
            let mut cr_e = XdrWriter::new();
            cr_e.write_opaque(&root_fh);
            cr_e.write_string("exclusive.dat");
            cr_e.write_u32(create_mode::EXCLUSIVE);
            cr_e.write_fixed_opaque(&verf);
            let rep = rpc_call(
                &mut client,
                xid,
                PROG_NFS,
                NFS_V3,
                nfs_proc::CREATE,
                cred,
                &cr_e.into_vec(),
            )
            .await;
            assert_eq!(XdrReader::new(&rep).read_u32().unwrap(), expected);
        }

        // 5. Random-offset WRITE (UNSTABLE) + COMMIT + random-offset READ
        let mut wr1 = XdrWriter::new();
        wr1.write_opaque(&file_fh);
        wr1.write_u64(64);
        wr1.write_u32(10);
        wr1.write_u32(stable_how::UNSTABLE);
        wr1.write_opaque(b"0123456789");
        let wr1_rep = rpc_call(
            &mut client,
            13,
            PROG_NFS,
            NFS_V3,
            nfs_proc::WRITE,
            cred,
            &wr1.into_vec(),
        )
        .await;
        let mut wrr = XdrReader::new(&wr1_rep);
        assert_eq!(wrr.read_u32().unwrap(), nfs_stat::NFS3_OK);
        let _ = skip_wcc_data(&mut wrr);
        assert_eq!(wrr.read_u32().unwrap(), 10);
        assert_eq!(wrr.read_u32().unwrap(), stable_how::UNSTABLE);
        let writeverf1 = wrr.read_fixed_opaque::<8>().unwrap();

        let mut cm = XdrWriter::new();
        cm.write_opaque(&file_fh);
        cm.write_u64(0);
        cm.write_u32(0);
        let cm_rep = rpc_call(
            &mut client,
            14,
            PROG_NFS,
            NFS_V3,
            nfs_proc::COMMIT,
            cred,
            &cm.into_vec(),
        )
        .await;
        let mut cmr = XdrReader::new(&cm_rep);
        assert_eq!(cmr.read_u32().unwrap(), nfs_stat::NFS3_OK);
        let _ = skip_wcc_data(&mut cmr);
        assert_eq!(cmr.read_fixed_opaque::<8>().unwrap(), writeverf1);

        let mut rd = XdrWriter::new();
        rd.write_opaque(&file_fh);
        rd.write_u64(60);
        rd.write_u32(32);
        let rd_rep = rpc_call(
            &mut client,
            15,
            PROG_NFS,
            NFS_V3,
            nfs_proc::READ,
            cred,
            &rd.into_vec(),
        )
        .await;
        let mut rdr = XdrReader::new(&rd_rep);
        assert_eq!(rdr.read_u32().unwrap(), nfs_stat::NFS3_OK);
        let _ = skip_post_op_attr(&mut rdr);
        assert_eq!(rdr.read_u32().unwrap(), 14);
        assert!(rdr.read_bool().unwrap()); // eof
        assert_eq!(rdr.read_opaque(64).unwrap(), b"\x00\x00\x00\x000123456789");

        // 6. SETATTR truncate to 68 bytes & verify via READ
        let mut sa = XdrWriter::new();
        sa.write_opaque(&file_fh);
        write_empty_sattr3(&mut sa, Some(68));
        sa.write_bool(false); // no guard
        let sa_rep = rpc_call(
            &mut client,
            16,
            PROG_NFS,
            NFS_V3,
            nfs_proc::SETATTR,
            cred,
            &sa.into_vec(),
        )
        .await;
        let mut sar = XdrReader::new(&sa_rep);
        assert_eq!(sar.read_u32().unwrap(), nfs_stat::NFS3_OK);
        let post_sa = skip_wcc_data(&mut sar).unwrap();
        assert_eq!(post_sa.size, 68);

        // 7. MKDIR + RENAME file into subdir + verify old open `file_fh` STILL works across RENAME!
        let mut mk = XdrWriter::new();
        mk.write_opaque(&root_fh);
        mk.write_string("sub");
        write_empty_sattr3(&mut mk, None);
        let mk_rep = rpc_call(
            &mut client,
            17,
            PROG_NFS,
            NFS_V3,
            nfs_proc::MKDIR,
            cred,
            &mk.into_vec(),
        )
        .await;
        let mut mkr = XdrReader::new(&mk_rep);
        assert_eq!(mkr.read_u32().unwrap(), nfs_stat::NFS3_OK);
        assert!(mkr.read_bool().unwrap());
        let sub_fh = mkr.read_opaque(64).unwrap();

        let mut rn = XdrWriter::new();
        rn.write_opaque(&root_fh);
        rn.write_string("数据.bin");
        rn.write_opaque(&sub_fh);
        rn.write_string("moved.bin");
        let rn_rep = rpc_call(
            &mut client,
            18,
            PROG_NFS,
            NFS_V3,
            nfs_proc::RENAME,
            cred,
            &rn.into_vec(),
        )
        .await;
        assert_eq!(
            XdrReader::new(&rn_rep).read_u32().unwrap(),
            nfs_stat::NFS3_OK
        );

        // Old `file_fh` MUST remain valid after RENAME!
        let mut rd2 = XdrWriter::new();
        rd2.write_opaque(&file_fh);
        rd2.write_u64(64);
        rd2.write_u32(4);
        let rd2_rep = rpc_call(
            &mut client,
            19,
            PROG_NFS,
            NFS_V3,
            nfs_proc::READ,
            cred,
            &rd2.into_vec(),
        )
        .await;
        let mut rd2r = XdrReader::new(&rd2_rep);
        assert_eq!(rd2r.read_u32().unwrap(), nfs_stat::NFS3_OK);
        let _ = skip_post_op_attr(&mut rd2r);
        assert_eq!(rd2r.read_u32().unwrap(), 4);
        assert!(rd2r.read_bool().unwrap());
        assert_eq!(rd2r.read_opaque(16).unwrap(), b"0123");

        // 8. READDIRPLUS pagination with tight maxcount (must NEVER overflow maxcount!)
        for i in 0..8 {
            std::fs::write(tmp.path().join(format!("item_{i:02}.txt")), b"x").unwrap();
        }
        let mut cookie = 0u64;
        let mut cookieverf = [0u8; 8];
        let mut all_names = Vec::new();
        let tight_maxcount = 360u32;
        let mut pages = 0usize;
        loop {
            let mut rdp = XdrWriter::new();
            rdp.write_opaque(&root_fh);
            rdp.write_u64(cookie);
            rdp.write_fixed_opaque(&cookieverf);
            rdp.write_u32(256); // dircount
            rdp.write_u32(tight_maxcount); // maxcount
            let rep = rpc_call(
                &mut client,
                100 + pages as u32,
                PROG_NFS,
                NFS_V3,
                nfs_proc::READDIRPLUS,
                cred,
                &rdp.into_vec(),
            )
            .await;
            assert!(
                rep.len() <= tight_maxcount as usize,
                "READDIRPLUS reply {} exceeded maxcount {}",
                rep.len(),
                tight_maxcount
            );
            let mut rr = XdrReader::new(&rep);
            assert_eq!(rr.read_u32().unwrap(), nfs_stat::NFS3_OK);
            let _ = skip_post_op_attr(&mut rr);
            cookieverf = rr.read_fixed_opaque::<8>().unwrap();
            let mut page_count = 0usize;
            while rr.read_bool().unwrap() {
                let _fid = rr.read_u64().unwrap();
                let name = rr.read_string(255).unwrap();
                cookie = rr.read_u64().unwrap();
                let _ = skip_post_op_attr(&mut rr);
                if rr.read_bool().unwrap() {
                    let _ = rr.read_opaque(64).unwrap();
                }
                all_names.push(name);
                page_count += 1;
            }
            assert!(page_count >= 1);
            pages += 1;
            if rr.read_bool().unwrap() {
                break;
            }
        }
        assert!(pages >= 4, "expected multi-page READDIRPLUS, got {pages}");
        assert_eq!(all_names[0], ".");
        assert_eq!(all_names[1], "..");
        assert!(all_names.contains(&"item_00.txt".to_string()));
        assert!(all_names.contains(&"item_07.txt".to_string()));
        assert!(all_names.contains(&"sub".to_string()));

        // Tiny maxcount (< 108B header) returns NFS3ERR_TOOSMALL.
        let mut tiny = XdrWriter::new();
        tiny.write_opaque(&root_fh);
        tiny.write_u64(0);
        tiny.write_fixed_opaque(&[0u8; 8]);
        tiny.write_u32(64);
        tiny.write_u32(64);
        let tiny_rep = rpc_call(
            &mut client,
            200,
            PROG_NFS,
            NFS_V3,
            nfs_proc::READDIRPLUS,
            cred,
            &tiny.into_vec(),
        )
        .await;
        assert_eq!(
            XdrReader::new(&tiny_rep).read_u32().unwrap(),
            nfs_stat::NFS3ERR_TOOSMALL
        );

        // 9. Stale generation handle returns NFS3ERR_STALE.
        let mut stale_fh = root_fh.clone();
        stale_fh[0] ^= 0xff;
        let mut stale_req = XdrWriter::new();
        stale_req.write_opaque(&stale_fh);
        let stale_rep = rpc_call(
            &mut client,
            201,
            PROG_NFS,
            NFS_V3,
            nfs_proc::GETATTR,
            cred,
            &stale_req.into_vec(),
        )
        .await;
        assert_eq!(
            XdrReader::new(&stale_rep).read_u32().unwrap(),
            nfs_stat::NFS3ERR_STALE
        );

        // 10. REMOVE & RMDIR
        let mut rm = XdrWriter::new();
        rm.write_opaque(&sub_fh);
        rm.write_string("moved.bin");
        let rm_rep = rpc_call(
            &mut client,
            202,
            PROG_NFS,
            NFS_V3,
            nfs_proc::REMOVE,
            cred,
            &rm.into_vec(),
        )
        .await;
        assert_eq!(
            XdrReader::new(&rm_rep).read_u32().unwrap(),
            nfs_stat::NFS3_OK
        );

        let mut rmd = XdrWriter::new();
        rmd.write_opaque(&root_fh);
        rmd.write_string("sub");
        let rmd_rep = rpc_call(
            &mut client,
            203,
            PROG_NFS,
            NFS_V3,
            nfs_proc::RMDIR,
            cred,
            &rmd.into_vec(),
        )
        .await;
        assert_eq!(
            XdrReader::new(&rmd_rep).read_u32().unwrap(),
            nfs_stat::NFS3_OK
        );

        state.clear_open_handles();
        cancel.cancel();
        srv.await.unwrap();
    }

    #[tokio::test]
    async fn nfsv3_virtualizes_macos_junk_in_ram_and_keeps_physical_disk_clean() {
        let tmp = TempDirGuard::new("junk");
        std::fs::write(tmp.path().join("photo.jpg"), b"real-image").unwrap();
        let export = WebDavExportRoot::SingleVolume {
            name: "USB".to_string(),
            path: tmp.path().to_path_buf(),
        };
        let state = Arc::new(
            NfsExportState::new(
                export,
                NfsServerConfig {
                    virtualize_macos_junk: true,
                },
            )
            .unwrap(),
        );
        let cancel = CancellationToken::new();
        let (mut client, server) = tokio::io::duplex(64 * 1024);

        let srv_state = Arc::clone(&state);
        let srv_cancel = cancel.clone();
        let srv = tokio::spawn(async move {
            serve_nfs_stream(srv_state, server, srv_cancel)
                .await
                .unwrap();
        });

        let root_fh = state.handles.root_fh().to_vec();
        let cred = Some((501, 20));

        // Create `.DS_Store` and `._photo.jpg` via NFSv3 CREATE + WRITE + READ + LOOKUP + READDIR.
        for (idx, junk_name) in [".DS_Store", "._photo.jpg"].into_iter().enumerate() {
            let mut cr = XdrWriter::new();
            cr.write_opaque(&root_fh);
            cr.write_string(junk_name);
            cr.write_u32(create_mode::GUARDED);
            write_empty_sattr3(&mut cr, None);
            let rep = rpc_call(
                &mut client,
                10 + idx as u32,
                PROG_NFS,
                NFS_V3,
                nfs_proc::CREATE,
                cred,
                &cr.into_vec(),
            )
            .await;
            let mut r = XdrReader::new(&rep);
            assert_eq!(r.read_u32().unwrap(), nfs_stat::NFS3_OK);
            assert!(r.read_bool().unwrap());
            let fh = r.read_opaque(64).unwrap();

            let payload = format!("appledouble-{junk_name}");
            let mut wr = XdrWriter::new();
            wr.write_opaque(&fh);
            wr.write_u64(0);
            wr.write_u32(payload.len() as u32);
            wr.write_u32(stable_how::FILE_SYNC);
            wr.write_opaque(payload.as_bytes());
            let wr_rep = rpc_call(
                &mut client,
                20 + idx as u32,
                PROG_NFS,
                NFS_V3,
                nfs_proc::WRITE,
                cred,
                &wr.into_vec(),
            )
            .await;
            assert_eq!(
                XdrReader::new(&wr_rep).read_u32().unwrap(),
                nfs_stat::NFS3_OK
            );

            // READ back from RAM store.
            let mut rd = XdrWriter::new();
            rd.write_opaque(&fh);
            rd.write_u64(0);
            rd.write_u32(64);
            let rd_rep = rpc_call(
                &mut client,
                30 + idx as u32,
                PROG_NFS,
                NFS_V3,
                nfs_proc::READ,
                cred,
                &rd.into_vec(),
            )
            .await;
            let mut rdr = XdrReader::new(&rd_rep);
            assert_eq!(rdr.read_u32().unwrap(), nfs_stat::NFS3_OK);
            let _ = skip_post_op_attr(&mut rdr);
            let n = rdr.read_u32().unwrap();
            assert_eq!(n as usize, payload.len());
            assert!(rdr.read_bool().unwrap());
            assert_eq!(rdr.read_opaque(64).unwrap(), payload.as_bytes());
        }

        // Physical directory MUST NOT contain `.DS_Store` or `._photo.jpg`!
        assert!(!tmp.path().join(".DS_Store").exists());
        assert!(!tmp.path().join("._photo.jpg").exists());

        // READDIR MUST surface both virtual junk files alongside real `photo.jpg`.
        let mut rdr_req = XdrWriter::new();
        rdr_req.write_opaque(&root_fh);
        rdr_req.write_u64(0);
        rdr_req.write_fixed_opaque(&[0u8; 8]);
        rdr_req.write_u32(4096);
        let rdr_rep = rpc_call(
            &mut client,
            40,
            PROG_NFS,
            NFS_V3,
            nfs_proc::READDIR,
            cred,
            &rdr_req.into_vec(),
        )
        .await;
        let mut rr = XdrReader::new(&rdr_rep);
        assert_eq!(rr.read_u32().unwrap(), nfs_stat::NFS3_OK);
        let _ = skip_post_op_attr(&mut rr);
        let _ = rr.read_fixed_opaque::<8>().unwrap();
        let mut listed = Vec::new();
        while rr.read_bool().unwrap() {
            let _ = rr.read_u64().unwrap();
            listed.push(rr.read_string(255).unwrap());
            let _ = rr.read_u64().unwrap();
        }
        assert!(listed.contains(&".DS_Store".to_string()));
        assert!(listed.contains(&"._photo.jpg".to_string()));
        assert!(listed.contains(&"photo.jpg".to_string()));

        // REMOVE deletes virtual junk cleanly.
        let mut rm = XdrWriter::new();
        rm.write_opaque(&root_fh);
        rm.write_string("._photo.jpg");
        let rm_rep = rpc_call(
            &mut client,
            41,
            PROG_NFS,
            NFS_V3,
            nfs_proc::REMOVE,
            cred,
            &rm.into_vec(),
        )
        .await;
        assert_eq!(
            XdrReader::new(&rm_rep).read_u32().unwrap(),
            nfs_stat::NFS3_OK
        );
        let (count, bytes) = state.handles.junk_stats();
        assert_eq!(count, 1);
        assert!(bytes <= MAX_VIRTUAL_JUNK_TOTAL_BYTES);
        assert!(count <= MAX_VIRTUAL_JUNK_ENTRIES);

        cancel.cancel();
        srv.await.unwrap();
    }

    #[tokio::test]
    async fn nfsv3_sandbox_blocks_traversal_symlink_escape_and_multivolume_root_writes() {
        let tmp = TempDirGuard::new("sandbox");
        let vol_a = tmp.path().join("vol_a");
        let vol_b = tmp.path().join("vol_b");
        let outside = tmp.path().join("outside_secret.txt");
        std::fs::create_dir_all(&vol_a).unwrap();
        std::fs::create_dir_all(&vol_b).unwrap();
        std::fs::write(&outside, b"top-secret").unwrap();
        std::fs::write(vol_a.join("inside.txt"), b"ok").unwrap();

        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, vol_a.join("escape_link")).unwrap();

        let export = WebDavExportRoot::MultiVolume {
            label: "DualDisk".to_string(),
            volumes: vec![
                WebDavVolume {
                    volume_name: "PartA".to_string(),
                    mount_path: vol_a.clone(),
                },
                WebDavVolume {
                    volume_name: "PartB".to_string(),
                    mount_path: vol_b.clone(),
                },
            ],
        };
        let state = Arc::new(NfsExportState::new(export, NfsServerConfig::default()).unwrap());
        let cancel = CancellationToken::new();
        let (mut client, server) = tokio::io::duplex(64 * 1024);

        let srv_state = Arc::clone(&state);
        let srv_cancel = cancel.clone();
        let srv = tokio::spawn(async move {
            serve_nfs_stream(srv_state, server, srv_cancel)
                .await
                .unwrap();
        });

        let root_fh = state.handles.root_fh().to_vec();
        let cred = Some((501, 20));

        // 1. Multi-volume virtual root `/` rejects CREATE with NFS3ERR_ROFS.
        let mut cr = XdrWriter::new();
        cr.write_opaque(&root_fh);
        cr.write_string("illegal.txt");
        cr.write_u32(create_mode::UNCHECKED);
        write_empty_sattr3(&mut cr, None);
        let rep = rpc_call(
            &mut client,
            1,
            PROG_NFS,
            NFS_V3,
            nfs_proc::CREATE,
            cred,
            &cr.into_vec(),
        )
        .await;
        assert_eq!(
            XdrReader::new(&rep).read_u32().unwrap(),
            nfs_stat::NFS3ERR_ROFS
        );

        // 2. LOOKUP "PartA" succeeds; traversal names with `/` or `\` are rejected with EINVAL.
        let mut lk = XdrWriter::new();
        lk.write_opaque(&root_fh);
        lk.write_string("PartA");
        let lk_rep = rpc_call(
            &mut client,
            2,
            PROG_NFS,
            NFS_V3,
            nfs_proc::LOOKUP,
            cred,
            &lk.into_vec(),
        )
        .await;
        let mut lkr = XdrReader::new(&lk_rep);
        assert_eq!(lkr.read_u32().unwrap(), nfs_stat::NFS3_OK);
        let part_a_fh = lkr.read_opaque(64).unwrap();

        for (idx, bad_name) in ["../outside_secret.txt", "a/b", "a\\b", "bad\0name"]
            .into_iter()
            .enumerate()
        {
            let mut bad = XdrWriter::new();
            bad.write_opaque(&part_a_fh);
            bad.write_string(bad_name);
            let bad_rep = rpc_call(
                &mut client,
                10 + idx as u32,
                PROG_NFS,
                NFS_V3,
                nfs_proc::LOOKUP,
                cred,
                &bad.into_vec(),
            )
            .await;
            assert_eq!(
                XdrReader::new(&bad_rep).read_u32().unwrap(),
                nfs_stat::NFS3ERR_INVAL
            );
        }

        // 3. Escaping symlink is rejected on LOOKUP (NFS3ERR_ACCES) AND omitted from READDIR!
        #[cfg(unix)]
        {
            let mut esc = XdrWriter::new();
            esc.write_opaque(&part_a_fh);
            esc.write_string("escape_link");
            let esc_rep = rpc_call(
                &mut client,
                20,
                PROG_NFS,
                NFS_V3,
                nfs_proc::LOOKUP,
                cred,
                &esc.into_vec(),
            )
            .await;
            assert_eq!(
                XdrReader::new(&esc_rep).read_u32().unwrap(),
                nfs_stat::NFS3ERR_ACCES
            );

            let mut rd = XdrWriter::new();
            rd.write_opaque(&part_a_fh);
            rd.write_u64(0);
            rd.write_fixed_opaque(&[0u8; 8]);
            rd.write_u32(4096);
            let rd_rep = rpc_call(
                &mut client,
                21,
                PROG_NFS,
                NFS_V3,
                nfs_proc::READDIR,
                cred,
                &rd.into_vec(),
            )
            .await;
            let mut rr = XdrReader::new(&rd_rep);
            assert_eq!(rr.read_u32().unwrap(), nfs_stat::NFS3_OK);
            let _ = skip_post_op_attr(&mut rr);
            let _ = rr.read_fixed_opaque::<8>().unwrap();
            let mut names = Vec::new();
            while rr.read_bool().unwrap() {
                let _ = rr.read_u64().unwrap();
                names.push(rr.read_string(255).unwrap());
                let _ = rr.read_u64().unwrap();
            }
            assert!(names.contains(&"inside.txt".to_string()));
            assert!(!names.contains(&"escape_link".to_string()));

            // 4. Renaming a virtual macOS junk file onto an escaping symlink MUST fail with
            //    NFS3ERR_ACCES and leave the outside file completely untouched!
            let mut cr_j = XdrWriter::new();
            cr_j.write_opaque(&part_a_fh);
            cr_j.write_string("._evil");
            cr_j.write_u32(create_mode::GUARDED);
            write_empty_sattr3(&mut cr_j, None);
            let cr_j_rep = rpc_call(
                &mut client,
                22,
                PROG_NFS,
                NFS_V3,
                nfs_proc::CREATE,
                cred,
                &cr_j.into_vec(),
            )
            .await;
            let mut cjr = XdrReader::new(&cr_j_rep);
            assert_eq!(cjr.read_u32().unwrap(), nfs_stat::NFS3_OK);
            assert!(cjr.read_bool().unwrap());
            let junk_fh = cjr.read_opaque(64).unwrap();

            let mut wr_j = XdrWriter::new();
            wr_j.write_opaque(&junk_fh);
            wr_j.write_u64(0);
            wr_j.write_u32(17);
            wr_j.write_u32(stable_how::FILE_SYNC);
            wr_j.write_opaque(b"overwrite-attempt");
            let wr_j_rep = rpc_call(
                &mut client,
                23,
                PROG_NFS,
                NFS_V3,
                nfs_proc::WRITE,
                cred,
                &wr_j.into_vec(),
            )
            .await;
            assert_eq!(
                XdrReader::new(&wr_j_rep).read_u32().unwrap(),
                nfs_stat::NFS3_OK
            );

            let mut rn_esc = XdrWriter::new();
            rn_esc.write_opaque(&part_a_fh);
            rn_esc.write_string("._evil");
            rn_esc.write_opaque(&part_a_fh);
            rn_esc.write_string("escape_link");
            let rn_esc_rep = rpc_call(
                &mut client,
                24,
                PROG_NFS,
                NFS_V3,
                nfs_proc::RENAME,
                cred,
                &rn_esc.into_vec(),
            )
            .await;
            assert_eq!(
                XdrReader::new(&rn_esc_rep).read_u32().unwrap(),
                nfs_stat::NFS3ERR_ACCES
            );
            assert_eq!(std::fs::read(&outside).unwrap(), b"top-secret");

            // Renaming virtual junk onto a real directory fails with NFS3ERR_ISDIR.
            std::fs::create_dir_all(vol_a.join("dir_target")).unwrap();
            let mut rn_dir = XdrWriter::new();
            rn_dir.write_opaque(&part_a_fh);
            rn_dir.write_string("._evil");
            rn_dir.write_opaque(&part_a_fh);
            rn_dir.write_string("dir_target");
            let rn_dir_rep = rpc_call(
                &mut client,
                25,
                PROG_NFS,
                NFS_V3,
                nfs_proc::RENAME,
                cred,
                &rn_dir.into_vec(),
            )
            .await;
            assert_eq!(
                XdrReader::new(&rn_dir_rep).read_u32().unwrap(),
                nfs_stat::NFS3ERR_ISDIR
            );
        }

        cancel.cancel();
        srv.await.unwrap();
    }

    #[tokio::test]
    async fn nfsv3_pipelined_concurrent_writes_reads_guard_and_inroot_readlink() {
        let tmp = TempDirGuard::new("pipeline");
        let export = WebDavExportRoot::SingleVolume {
            name: "FastUSB".to_string(),
            path: tmp.path().to_path_buf(),
        };
        let state = Arc::new(NfsExportState::new(export, NfsServerConfig::default()).unwrap());
        let cancel = CancellationToken::new();
        let (mut client, server) = tokio::io::duplex(2 * 1024 * 1024);

        let srv_state = Arc::clone(&state);
        let srv_cancel = cancel.clone();
        let srv = tokio::spawn(async move {
            serve_nfs_stream(srv_state, server, srv_cancel)
                .await
                .unwrap();
        });

        let root_fh = state.handles.root_fh().to_vec();
        let cred = Some((501, 20));

        // Create target file.
        let mut cr = XdrWriter::new();
        cr.write_opaque(&root_fh);
        cr.write_string("pipelined.bin");
        cr.write_u32(create_mode::GUARDED);
        write_empty_sattr3(&mut cr, None);
        let cr_rep = rpc_call(
            &mut client,
            1,
            PROG_NFS,
            NFS_V3,
            nfs_proc::CREATE,
            cred,
            &cr.into_vec(),
        )
        .await;
        let mut r = XdrReader::new(&cr_rep);
        assert_eq!(r.read_u32().unwrap(), nfs_stat::NFS3_OK);
        assert!(r.read_bool().unwrap());
        let file_fh = r.read_opaque(64).unwrap();

        // Pipeline 16 concurrent 16 KiB writes at distinct offsets WITHOUT waiting for replies!
        const CHUNKS: usize = 16;
        const CHUNK_LEN: usize = 16 * 1024;
        for i in 0..CHUNKS {
            let chunk = vec![(i as u8).wrapping_mul(17).wrapping_add(3); CHUNK_LEN];
            let mut wr = XdrWriter::with_capacity(64 + CHUNK_LEN);
            wr.write_opaque(&file_fh);
            wr.write_u64((i * CHUNK_LEN) as u64);
            wr.write_u32(CHUNK_LEN as u32);
            wr.write_u32(stable_how::UNSTABLE);
            wr.write_opaque(&chunk);
            let req = build_rpc_call(
                100 + i as u32,
                PROG_NFS,
                NFS_V3,
                nfs_proc::WRITE,
                cred,
                &wr.into_vec(),
            );
            write_rpc_record_unflushed(&mut client, &req).await.unwrap();
        }
        client.flush().await.unwrap();

        // Collect all 16 replies (may arrive out of order due to concurrent spawn_blocking).
        let mut seen_xids = std::collections::HashSet::new();
        for _ in 0..CHUNKS {
            let rep = read_rpc_record(&mut client).await.unwrap().unwrap();
            let mut rr = XdrReader::new(&rep);
            let xid = rr.read_u32().unwrap();
            assert_eq!(rr.read_u32().unwrap(), MSG_TYPE_REPLY);
            assert_eq!(rr.read_u32().unwrap(), 0);
            let _ = rr.read_u32().unwrap();
            let _ = rr.read_opaque(400).unwrap();
            assert_eq!(rr.read_u32().unwrap(), ACCEPT_SUCCESS);
            assert_eq!(rr.read_u32().unwrap(), nfs_stat::NFS3_OK);
            let _ = skip_wcc_data(&mut rr);
            assert_eq!(rr.read_u32().unwrap(), CHUNK_LEN as u32);
            assert!(seen_xids.insert(xid));
        }
        assert_eq!(seen_xids.len(), CHUNKS);

        // Verify exact physical bytes on disk match all 16 chunks.
        let disk_bytes = std::fs::read(tmp.path().join("pipelined.bin")).unwrap();
        assert_eq!(disk_bytes.len(), CHUNKS * CHUNK_LEN);
        for i in 0..CHUNKS {
            let expected = (i as u8).wrapping_mul(17).wrapping_add(3);
            assert!(disk_bytes[i * CHUNK_LEN..(i + 1) * CHUNK_LEN]
                .iter()
                .all(|&b| b == expected));
        }

        // SETATTR guard with wrong ctime returns NFS3ERR_NOT_SYNC.
        let mut sa = XdrWriter::new();
        sa.write_opaque(&file_fh);
        write_empty_sattr3(&mut sa, Some(10));
        sa.write_bool(true); // check guard
        sa.write_nfstime3(NfsTime3 {
            seconds: 1,
            nseconds: 2,
        });
        let sa_rep = rpc_call(
            &mut client,
            200,
            PROG_NFS,
            NFS_V3,
            nfs_proc::SETATTR,
            cred,
            &sa.into_vec(),
        )
        .await;
        assert_eq!(
            XdrReader::new(&sa_rep).read_u32().unwrap(),
            nfs_stat::NFS3ERR_NOT_SYNC
        );

        // In-root symlink works with LOOKUP + READLINK.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("pipelined.bin", tmp.path().join("inroot_link")).unwrap();
            let mut lk = XdrWriter::new();
            lk.write_opaque(&root_fh);
            lk.write_string("inroot_link");
            let lk_rep = rpc_call(
                &mut client,
                201,
                PROG_NFS,
                NFS_V3,
                nfs_proc::LOOKUP,
                cred,
                &lk.into_vec(),
            )
            .await;
            let mut lkr = XdrReader::new(&lk_rep);
            assert_eq!(lkr.read_u32().unwrap(), nfs_stat::NFS3_OK);
            let link_fh = lkr.read_opaque(64).unwrap();

            let mut rl = XdrWriter::new();
            rl.write_opaque(&link_fh);
            let rl_rep = rpc_call(
                &mut client,
                202,
                PROG_NFS,
                NFS_V3,
                nfs_proc::READLINK,
                cred,
                &rl.into_vec(),
            )
            .await;
            let mut rlr = XdrReader::new(&rl_rep);
            assert_eq!(rlr.read_u32().unwrap(), nfs_stat::NFS3_OK);
            let _ = skip_post_op_attr(&mut rlr);
            assert_eq!(rlr.read_string(255).unwrap(), "pipelined.bin");
        }

        cancel.cancel();
        srv.await.unwrap();
    }
}
