//! NFSv3 file-handle table, strict sandbox path resolver, and bounded in-memory
//! macOS junk (`.DS_Store` / `._*`) virtualizer.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex as StdMutex;

use crate::nfs::xdr::{
    ftype3, nfs_stat, CallerCred, Fattr3, NfsTime3, Sattr3, SetTime3, NFS3_FHSIZE,
};
use crate::webdav::WebDavExportRoot;
use crate::{DaemonError, Result};

/// Reserved `fileid` for the export root `/`.
pub const ROOT_FILEID: u64 = 1;
/// Hard upper bound on cached physical/virtual file handles per export.
pub const MAX_HANDLES: usize = 65_536;
/// Maximum number of virtualized in-memory `.DS_Store` / `._*` files per export.
pub const MAX_VIRTUAL_JUNK_ENTRIES: usize = 256;
/// Maximum aggregate RAM consumed by virtualized macOS junk files per export (2 MiB).
pub const MAX_VIRTUAL_JUNK_TOTAL_BYTES: usize = 2 * 1024 * 1024;
/// Maximum number of cached `CREATE(EXCLUSIVE)` verifiers for idempotent retry matching.
const MAX_EXCLUSIVE_VERFS: usize = 1_024;

/// Returns `true` when `name` is a macOS Finder metadata file eligible for RAM virtualization.
#[inline]
pub fn is_macos_junk_name(name: &str) -> bool {
    name == ".DS_Store" || name.starts_with("._")
}

/// Validates a single NFSv3 filename component (`LOOKUP`, `CREATE`, `MKDIR`, `REMOVE`, `RMDIR`, `RENAME`).
///
/// Rejects empty strings, names > 255 bytes, NUL bytes, path separators (`/` and `\`),
/// `.` / `..`, and on Windows NTFS Alternate Data Streams (`:`) and DOS reserved device names.
pub fn validate_component_name(name: &str) -> std::result::Result<(), u32> {
    if name.is_empty() || name == "." || name == ".." {
        return Err(nfs_stat::NFS3ERR_INVAL);
    }
    if name.len() > 255 {
        return Err(nfs_stat::NFS3ERR_NAMETOOLONG);
    }
    if name.bytes().any(|b| b == 0 || b == b'/' || b == b'\\') {
        return Err(nfs_stat::NFS3ERR_INVAL);
    }
    #[cfg(windows)]
    {
        if name.contains(':') {
            return Err(nfs_stat::NFS3ERR_INVAL);
        }
        if is_windows_reserved_name(name) {
            return Err(nfs_stat::NFS3ERR_INVAL);
        }
    }
    Ok(())
}

/// Checks Windows reserved DOS device filenames (`CON`, `PRN`, `AUX`, `NUL`, `COM1..9`, `LPT1..9`)
/// ignoring ASCII case and any trailing extension (e.g. `CON.txt`).
#[cfg(any(windows, test))]
pub(crate) fn is_windows_reserved_name(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or(name)
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Canonicalized backing volume for an NFS export.
#[derive(Debug, Clone)]
pub struct NfsVolume {
    pub segment: String,
    pub canonical_root: PathBuf,
}

/// Normalized export topology (single volume at `/` or virtual read-only multi-volume `/`).
#[derive(Debug, Clone)]
pub enum NfsExportTopology {
    Single {
        display_name: String,
        volume: NfsVolume,
    },
    Multi {
        display_name: String,
        volumes: Vec<NfsVolume>,
    },
}

impl NfsExportTopology {
    pub fn from_webdav_root(root: &WebDavExportRoot) -> Result<Self> {
        match root {
            WebDavExportRoot::SingleVolume { name, path } => {
                let canonical_root = std::fs::canonicalize(path)?;
                if !canonical_root.is_dir() {
                    return Err(DaemonError::InvalidConfig(format!(
                        "NFS export root '{}' is not a directory",
                        canonical_root.display()
                    )));
                }
                Ok(Self::Single {
                    display_name: name.clone(),
                    volume: NfsVolume {
                        segment: sanitize_virtual_segment(name),
                        canonical_root,
                    },
                })
            }
            WebDavExportRoot::MultiVolume { label, volumes } => {
                let mut seen: HashMap<String, usize> = HashMap::new();
                let mut out = Vec::with_capacity(volumes.len());
                for vol in volumes {
                    let canonical_root = std::fs::canonicalize(&vol.mount_path)?;
                    if !canonical_root.is_dir() {
                        continue;
                    }
                    let base = sanitize_virtual_segment(&vol.volume_name);
                    let count = seen.entry(base.clone()).or_insert(0);
                    *count += 1;
                    let segment = if *count == 1 {
                        base
                    } else {
                        format!("{base}-{}", *count)
                    };
                    out.push(NfsVolume {
                        segment,
                        canonical_root,
                    });
                }
                if out.is_empty() {
                    return Err(DaemonError::InvalidConfig(
                        "multi-volume NFS export has no accessible directories".to_string(),
                    ));
                }
                Ok(Self::Multi {
                    display_name: label.clone(),
                    volumes: out,
                })
            }
        }
    }

    pub fn display_name(&self) -> &str {
        match self {
            Self::Single { display_name, .. } | Self::Multi { display_name, .. } => display_name,
        }
    }

    pub fn volume(&self, idx: usize) -> Option<&NfsVolume> {
        match self {
            Self::Single { volume, .. } => (idx == 0).then_some(volume),
            Self::Multi { volumes, .. } => volumes.get(idx),
        }
    }

    pub fn all_volumes(&self) -> Vec<&NfsVolume> {
        match self {
            Self::Single { volume, .. } => vec![volume],
            Self::Multi { volumes, .. } => volumes.iter().collect(),
        }
    }

    pub fn is_multi(&self) -> bool {
        matches!(self, Self::Multi { .. })
    }
}

fn sanitize_virtual_segment(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| match c {
            '/' | '\\' | '\0' | ':' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "Volume".to_string()
    } else {
        cleaned
    }
}

/// Resolved target behind a 16-byte `nfs_fh3`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandleTarget {
    /// Virtual read-only root `/` for `MultiVolume` exports.
    VirtualMultiRoot,
    /// Real file/directory/symlink inside `volumes[volume_idx].canonical_root.join(rel_path)`.
    Physical {
        volume_idx: usize,
        rel_path: PathBuf,
    },
    /// RAM-virtualized macOS `.DS_Store` or `._*` file under `parent_fileid`.
    VirtualJunk { parent_fileid: u64, name: String },
}

#[derive(Debug, Clone)]
struct HandleEntry {
    target: HandleTarget,
    pinned: bool,
    last_used: u64,
}

/// One in-memory virtualized macOS metadata file (`.DS_Store` / `._*`).
#[derive(Debug, Clone)]
pub struct VirtualJunkFile {
    pub fileid: u64,
    pub parent_fileid: u64,
    pub name: String,
    pub data: Vec<u8>,
    pub mode: u32,
    pub atime: NfsTime3,
    pub mtime: NfsTime3,
    pub ctime: NfsTime3,
    pub last_used: u64,
}

impl VirtualJunkFile {
    pub fn to_fattr3(&self, cred: CallerCred, fsid: u64) -> Fattr3 {
        let size = self.data.len() as u64;
        let used = if size == 0 {
            0
        } else {
            size.div_ceil(4096) * 4096
        };
        Fattr3 {
            ftype: ftype3::NF3REG,
            mode: self.mode & 0o777,
            nlink: 1,
            uid: cred.uid,
            gid: cred.gid,
            size,
            used,
            rdev1: 0,
            rdev2: 0,
            fsid,
            fileid: self.fileid,
            atime: self.atime,
            mtime: self.mtime,
            ctime: self.ctime,
        }
    }
}

struct HandleTableInner {
    next_fileid: u64,
    clock: u64,
    id_to_entry: HashMap<u64, HandleEntry>,
    path_to_id: HashMap<(usize, PathBuf), u64>,
    junk_to_id: HashMap<(u64, String), u64>,
    junk_files: HashMap<u64, VirtualJunkFile>,
    junk_total_bytes: usize,
    exclusive_verfs: HashMap<(u64, String), ([u8; 8], u64)>,
}

/// Thread-safe NFSv3 handle table + bounded in-memory macOS junk store.
pub struct HandleTable {
    session_gen: u64,
    fsid: u64,
    topology: NfsExportTopology,
    virtualize_macos_junk: bool,
    inner: StdMutex<HandleTableInner>,
}

impl HandleTable {
    pub fn new(session_gen: u64, topology: NfsExportTopology, virtualize_macos_junk: bool) -> Self {
        let mut id_to_entry = HashMap::new();
        let mut path_to_id = HashMap::new();
        let mut next_fileid = ROOT_FILEID + 1;

        match &topology {
            NfsExportTopology::Single { .. } => {
                id_to_entry.insert(
                    ROOT_FILEID,
                    HandleEntry {
                        target: HandleTarget::Physical {
                            volume_idx: 0,
                            rel_path: PathBuf::new(),
                        },
                        pinned: true,
                        last_used: 0,
                    },
                );
                path_to_id.insert((0, PathBuf::new()), ROOT_FILEID);
            }
            NfsExportTopology::Multi { volumes, .. } => {
                id_to_entry.insert(
                    ROOT_FILEID,
                    HandleEntry {
                        target: HandleTarget::VirtualMultiRoot,
                        pinned: true,
                        last_used: 0,
                    },
                );
                for idx in 0..volumes.len() {
                    let id = next_fileid;
                    next_fileid += 1;
                    id_to_entry.insert(
                        id,
                        HandleEntry {
                            target: HandleTarget::Physical {
                                volume_idx: idx,
                                rel_path: PathBuf::new(),
                            },
                            pinned: true,
                            last_used: 0,
                        },
                    );
                    path_to_id.insert((idx, PathBuf::new()), id);
                }
            }
        }

        Self {
            session_gen,
            fsid: session_gen | 1,
            topology,
            virtualize_macos_junk,
            inner: StdMutex::new(HandleTableInner {
                next_fileid,
                clock: 1,
                id_to_entry,
                path_to_id,
                junk_to_id: HashMap::new(),
                junk_files: HashMap::new(),
                junk_total_bytes: 0,
                exclusive_verfs: HashMap::new(),
            }),
        }
    }

    pub fn session_gen(&self) -> u64 {
        self.session_gen
    }

    pub fn fsid(&self) -> u64 {
        self.fsid
    }

    pub fn topology(&self) -> &NfsExportTopology {
        &self.topology
    }

    pub fn virtualize_macos_junk(&self) -> bool {
        self.virtualize_macos_junk
    }

    /// Encode a 16-byte `nfs_fh3` = `[session_gen_be, fileid_be]`.
    pub fn encode_fh(&self, fileid: u64) -> [u8; NFS3_FHSIZE] {
        let mut fh = [0u8; NFS3_FHSIZE];
        fh[0..8].copy_from_slice(&self.session_gen.to_be_bytes());
        fh[8..16].copy_from_slice(&fileid.to_be_bytes());
        fh
    }

    /// Root handle (`fileid = 1`).
    pub fn root_fh(&self) -> [u8; NFS3_FHSIZE] {
        self.encode_fh(ROOT_FILEID)
    }

    /// Decode and validate a client-supplied `nfs_fh3`, returning `(fileid, HandleTarget)`.
    pub fn resolve_fh(&self, raw: &[u8]) -> std::result::Result<(u64, HandleTarget), u32> {
        if raw.len() != NFS3_FHSIZE {
            return Err(nfs_stat::NFS3ERR_BADHANDLE);
        }
        let gen = u64::from_be_bytes(raw[0..8].try_into().unwrap());
        if gen != self.session_gen {
            return Err(nfs_stat::NFS3ERR_STALE);
        }
        let fileid = u64::from_be_bytes(raw[8..16].try_into().unwrap());

        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.clock = guard.clock.wrapping_add(1);
        let now = guard.clock;
        let entry = guard
            .id_to_entry
            .get_mut(&fileid)
            .ok_or(nfs_stat::NFS3ERR_STALE)?;
        entry.last_used = now;
        Ok((fileid, entry.target.clone()))
    }

    /// Convert a physical `(volume_idx, rel_path)` into its host filesystem path.
    pub fn host_path(
        &self,
        volume_idx: usize,
        rel_path: &Path,
    ) -> std::result::Result<PathBuf, u32> {
        let vol = self
            .topology
            .volume(volume_idx)
            .ok_or(nfs_stat::NFS3ERR_STALE)?;
        if rel_path.as_os_str().is_empty() {
            Ok(vol.canonical_root.clone())
        } else {
            Ok(vol.canonical_root.join(rel_path))
        }
    }

    /// Verify that an existing host path stays strictly inside `volumes[volume_idx].canonical_root`.
    /// Escaping or dangling symlinks are rejected with `NFS3ERR_ACCES`.
    pub fn verify_existing_within_volume(
        &self,
        volume_idx: usize,
        path: &Path,
    ) -> std::result::Result<PathBuf, u32> {
        let vol = self
            .topology
            .volume(volume_idx)
            .ok_or(nfs_stat::NFS3ERR_STALE)?;
        let canon = std::fs::canonicalize(path).map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                // If symlink_metadata exists (dangling symlink), treat as sandbox escape / ACCES.
                if std::fs::symlink_metadata(path).is_ok() {
                    nfs_stat::NFS3ERR_ACCES
                } else {
                    nfs_stat::NFS3ERR_NOENT
                }
            } else {
                nfs_stat::NFS3ERR_ACCES
            }
        })?;
        if !canon.starts_with(&vol.canonical_root) {
            return Err(nfs_stat::NFS3ERR_ACCES);
        }
        Ok(canon)
    }

    /// Look up or allocate a `fileid` for a physical `(volume_idx, rel_path)`.
    pub fn get_or_insert_physical(&self, volume_idx: usize, rel_path: PathBuf) -> u64 {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.clock = guard.clock.wrapping_add(1);
        let now = guard.clock;

        if let Some(&id) = guard.path_to_id.get(&(volume_idx, rel_path.clone())) {
            if let Some(entry) = guard.id_to_entry.get_mut(&id) {
                entry.last_used = now;
            }
            return id;
        }

        evict_handles_if_needed(&mut guard);

        let id = guard.next_fileid;
        guard.next_fileid += 1;
        guard.path_to_id.insert((volume_idx, rel_path.clone()), id);
        guard.id_to_entry.insert(
            id,
            HandleEntry {
                target: HandleTarget::Physical {
                    volume_idx,
                    rel_path,
                },
                pinned: false,
                last_used: now,
            },
        );
        id
    }

    /// Look up existing `fileid` for a physical path without allocating.
    pub fn find_physical_id(&self, volume_idx: usize, rel_path: &Path) -> Option<u64> {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .path_to_id
            .get(&(volume_idx, rel_path.to_path_buf()))
            .copied()
    }

    /// Return all cached physical `fileid`s at or under `(volume_idx, prefix)`.
    pub fn physical_ids_under(&self, volume_idx: usize, prefix: &Path) -> Vec<u64> {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .path_to_id
            .iter()
            .filter(|((v, p), _)| *v == volume_idx && (*p == prefix || p.starts_with(prefix)))
            .map(|(_, &id)| id)
            .collect()
    }

    /// Resolve parent `fileid` for `..` lookup.
    pub fn parent_fileid(&self, fileid: u64, target: &HandleTarget) -> u64 {
        match target {
            HandleTarget::VirtualMultiRoot => ROOT_FILEID,
            HandleTarget::Physical {
                volume_idx,
                rel_path,
            } => {
                if rel_path.as_os_str().is_empty() {
                    ROOT_FILEID
                } else {
                    let parent_rel = rel_path.parent().map(Path::to_path_buf).unwrap_or_default();
                    self.get_or_insert_physical(*volume_idx, parent_rel)
                }
            }
            HandleTarget::VirtualJunk { parent_fileid, .. } => {
                let _ = fileid;
                *parent_fileid
            }
        }
    }

    /// Remove a physical handle (and any virtual junk attached to it if it was a dir).
    pub fn remove_physical(&self, volume_idx: usize, rel_path: &Path) -> Option<u64> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let id = guard
            .path_to_id
            .remove(&(volume_idx, rel_path.to_path_buf()))?;
        guard.id_to_entry.remove(&id);
        remove_junk_children_locked(&mut guard, id);
        Some(id)
    }

    /// Rewrite cached handle paths after a physical `RENAME` from `(src_vol, src_rel)` to
    /// `(dst_vol, dst_rel)`, preserving `fileid`s of the renamed entry and all its descendants.
    pub fn rename_physical(&self, src_vol: usize, src_rel: &Path, dst_vol: usize, dst_rel: &Path) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        // If a distinct target handle already existed at dst, drop it first.
        if (src_vol, src_rel) != (dst_vol, dst_rel) {
            if let Some(old_dst_id) = guard.path_to_id.remove(&(dst_vol, dst_rel.to_path_buf())) {
                guard.id_to_entry.remove(&old_dst_id);
                remove_junk_children_locked(&mut guard, old_dst_id);
            }
        }

        let affected: Vec<(PathBuf, u64)> = guard
            .path_to_id
            .iter()
            .filter(|((v, p), _)| *v == src_vol && (p == src_rel || p.starts_with(src_rel)))
            .map(|((_, p), &id)| (p.clone(), id))
            .collect();

        for (old_rel, id) in affected {
            guard.path_to_id.remove(&(src_vol, old_rel.clone()));
            let new_rel = if old_rel == src_rel {
                dst_rel.to_path_buf()
            } else if let Ok(suffix) = old_rel.strip_prefix(src_rel) {
                dst_rel.join(suffix)
            } else {
                continue;
            };
            guard.path_to_id.insert((dst_vol, new_rel.clone()), id);
            if let Some(entry) = guard.id_to_entry.get_mut(&id) {
                entry.target = HandleTarget::Physical {
                    volume_idx: dst_vol,
                    rel_path: new_rel,
                };
            }
        }
    }

    /// Record or verify an 8-byte `CREATE(EXCLUSIVE)` verifier for idempotency.
    pub fn record_exclusive_verf(&self, dir_fileid: u64, name: &str, verf: [u8; 8]) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.clock = guard.clock.wrapping_add(1);
        let now = guard.clock;
        if guard.exclusive_verfs.len() >= MAX_EXCLUSIVE_VERFS {
            if let Some(oldest_key) = guard
                .exclusive_verfs
                .iter()
                .min_by_key(|(_, (_, ts))| *ts)
                .map(|(k, _)| k.clone())
            {
                guard.exclusive_verfs.remove(&oldest_key);
            }
        }
        guard
            .exclusive_verfs
            .insert((dir_fileid, name.to_string()), (verf, now));
    }

    pub fn matches_exclusive_verf(&self, dir_fileid: u64, name: &str, verf: [u8; 8]) -> bool {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .exclusive_verfs
            .get(&(dir_fileid, name.to_string()))
            .is_some_and(|(stored, _)| *stored == verf)
    }

    pub fn remove_exclusive_verf(&self, dir_fileid: u64, name: &str) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .exclusive_verfs
            .remove(&(dir_fileid, name.to_string()));
    }

    // --- Virtual macOS junk store operations ---

    pub fn lookup_junk(&self, parent_fileid: u64, name: &str) -> Option<(u64, VirtualJunkFile)> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.clock = guard.clock.wrapping_add(1);
        let now = guard.clock;
        let id = *guard.junk_to_id.get(&(parent_fileid, name.to_string()))?;
        if let Some(entry) = guard.id_to_entry.get_mut(&id) {
            entry.last_used = now;
        }
        let file = guard.junk_files.get_mut(&id)?;
        file.last_used = now;
        Some((id, file.clone()))
    }

    pub fn get_junk_by_id(&self, fileid: u64) -> Option<VirtualJunkFile> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.clock = guard.clock.wrapping_add(1);
        let now = guard.clock;
        let file = guard.junk_files.get_mut(&fileid)?;
        file.last_used = now;
        Some(file.clone())
    }

    pub fn list_junk_children(&self, parent_fileid: u64) -> Vec<(String, u64, VirtualJunkFile)> {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .junk_files
            .values()
            .filter(|f| f.parent_fileid == parent_fileid)
            .map(|f| (f.name.clone(), f.fileid, f.clone()))
            .collect()
    }

    /// Create or update an in-memory virtual macOS junk file, enforcing both entry-count and
    /// total-byte RAM caps via LRU eviction.
    pub fn create_junk(
        &self,
        parent_fileid: u64,
        name: String,
        sattr: Option<Sattr3>,
        exclusive_verf: Option<[u8; 8]>,
        guarded: bool,
    ) -> std::result::Result<(u64, VirtualJunkFile), u32> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.clock = guard.clock.wrapping_add(1);
        let now_tick = guard.clock;
        let now_time = NfsTime3::now();

        if let Some(&existing_id) = guard.junk_to_id.get(&(parent_fileid, name.clone())) {
            if let Some(verf) = exclusive_verf {
                if guard
                    .exclusive_verfs
                    .get(&(parent_fileid, name.clone()))
                    .is_some_and(|(stored, _)| *stored == verf)
                {
                    if let Some(file) = guard.junk_files.get_mut(&existing_id) {
                        file.last_used = now_tick;
                        return Ok((existing_id, file.clone()));
                    }
                }
                return Err(nfs_stat::NFS3ERR_EXIST);
            }
            if guarded {
                return Err(nfs_stat::NFS3ERR_EXIST);
            }
            // UNCHECKED: reuse existing virtual file and apply sattr if given.
            if let Some(attr) = sattr {
                apply_sattr_to_junk_locked(&mut guard, existing_id, attr, now_tick)?;
            }
            let file = guard
                .junk_files
                .get(&existing_id)
                .cloned()
                .ok_or(nfs_stat::NFS3ERR_STALE)?;
            return Ok((existing_id, file));
        }

        evict_junk_if_needed(&mut guard, 0, None);
        evict_handles_if_needed(&mut guard);

        let id = guard.next_fileid;
        guard.next_fileid += 1;
        let mut file = VirtualJunkFile {
            fileid: id,
            parent_fileid,
            name: name.clone(),
            data: Vec::new(),
            mode: 0o644,
            atime: now_time,
            mtime: now_time,
            ctime: now_time,
            last_used: now_tick,
        };
        if let Some(attr) = sattr {
            if let Some(m) = attr.mode {
                file.mode = m & 0o777;
            }
            if let Some(sz) = attr.size {
                let sz_usize = usize::try_from(sz).map_err(|_| nfs_stat::NFS3ERR_NOSPC)?;
                if sz_usize > MAX_VIRTUAL_JUNK_TOTAL_BYTES {
                    return Err(nfs_stat::NFS3ERR_NOSPC);
                }
                evict_junk_if_needed(&mut guard, sz_usize, None);
                file.data.resize(sz_usize, 0);
                guard.junk_total_bytes += sz_usize;
            }
            apply_times_to_junk(&mut file, attr.atime, attr.mtime, now_time);
        }

        guard.id_to_entry.insert(
            id,
            HandleEntry {
                target: HandleTarget::VirtualJunk {
                    parent_fileid,
                    name: name.clone(),
                },
                pinned: false,
                last_used: now_tick,
            },
        );
        guard.junk_to_id.insert((parent_fileid, name.clone()), id);
        guard.junk_files.insert(id, file.clone());
        if let Some(verf) = exclusive_verf {
            guard
                .exclusive_verfs
                .insert((parent_fileid, name), (verf, now_tick));
        }
        Ok((id, file))
    }

    pub fn setattr_junk(
        &self,
        fileid: u64,
        sattr: Sattr3,
    ) -> std::result::Result<(VirtualJunkFile, VirtualJunkFile), u32> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.clock = guard.clock.wrapping_add(1);
        let now_tick = guard.clock;
        let before = guard
            .junk_files
            .get(&fileid)
            .cloned()
            .ok_or(nfs_stat::NFS3ERR_STALE)?;
        apply_sattr_to_junk_locked(&mut guard, fileid, sattr, now_tick)?;
        let after = guard
            .junk_files
            .get(&fileid)
            .cloned()
            .ok_or(nfs_stat::NFS3ERR_STALE)?;
        Ok((before, after))
    }

    pub fn write_junk(
        &self,
        fileid: u64,
        offset: u64,
        data: &[u8],
    ) -> std::result::Result<(VirtualJunkFile, VirtualJunkFile), u32> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.clock = guard.clock.wrapping_add(1);
        let now_tick = guard.clock;
        let now_time = NfsTime3::now();

        let before = guard
            .junk_files
            .get(&fileid)
            .cloned()
            .ok_or(nfs_stat::NFS3ERR_STALE)?;
        let end_u64 = offset
            .checked_add(data.len() as u64)
            .ok_or(nfs_stat::NFS3ERR_FBIG)?;
        let end = usize::try_from(end_u64).map_err(|_| nfs_stat::NFS3ERR_FBIG)?;
        let start = usize::try_from(offset).map_err(|_| nfs_stat::NFS3ERR_FBIG)?;
        if end > MAX_VIRTUAL_JUNK_TOTAL_BYTES {
            return Err(nfs_stat::NFS3ERR_NOSPC);
        }

        let growth = end.saturating_sub(before.data.len());
        if growth > 0 {
            evict_junk_if_needed(&mut guard, growth, Some(fileid));
            if guard.junk_total_bytes + growth > MAX_VIRTUAL_JUNK_TOTAL_BYTES {
                return Err(nfs_stat::NFS3ERR_NOSPC);
            }
        }

        let file = guard
            .junk_files
            .get_mut(&fileid)
            .ok_or(nfs_stat::NFS3ERR_STALE)?;
        if end > file.data.len() {
            file.data.resize(end, 0);
        }
        file.data[start..end].copy_from_slice(data);
        file.mtime = now_time;
        file.ctime = now_time;
        file.last_used = now_tick;
        let after = file.clone();
        guard.junk_total_bytes += growth;
        Ok((before, after))
    }

    pub fn remove_junk(&self, parent_fileid: u64, name: &str) -> Option<VirtualJunkFile> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let id = guard
            .junk_to_id
            .remove(&(parent_fileid, name.to_string()))?;
        guard.id_to_entry.remove(&id);
        guard
            .exclusive_verfs
            .remove(&(parent_fileid, name.to_string()));
        if let Some(removed) = guard.junk_files.remove(&id) {
            guard.junk_total_bytes = guard.junk_total_bytes.saturating_sub(removed.data.len());
            return Some(removed);
        }
        None
    }

    /// Move an in-memory junk entry to another `(dst_parent_fileid, dst_name)` preserving `fileid`.
    pub fn rename_junk(
        &self,
        src_parent: u64,
        src_name: &str,
        dst_parent: u64,
        dst_name: String,
    ) -> std::result::Result<(), u32> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.clock = guard.clock.wrapping_add(1);
        let now_tick = guard.clock;
        let now_time = NfsTime3::now();

        let src_id = guard
            .junk_to_id
            .remove(&(src_parent, src_name.to_string()))
            .ok_or(nfs_stat::NFS3ERR_NOENT)?;

        // Overwrite any existing virtual junk target at dst.
        if let Some(dst_id) = guard.junk_to_id.remove(&(dst_parent, dst_name.clone())) {
            if dst_id != src_id {
                guard.id_to_entry.remove(&dst_id);
                if let Some(old) = guard.junk_files.remove(&dst_id) {
                    guard.junk_total_bytes = guard.junk_total_bytes.saturating_sub(old.data.len());
                }
            }
        }

        guard
            .junk_to_id
            .insert((dst_parent, dst_name.clone()), src_id);
        if let Some(entry) = guard.id_to_entry.get_mut(&src_id) {
            entry.target = HandleTarget::VirtualJunk {
                parent_fileid: dst_parent,
                name: dst_name.clone(),
            };
            entry.last_used = now_tick;
        }
        if let Some(file) = guard.junk_files.get_mut(&src_id) {
            file.parent_fileid = dst_parent;
            file.name = dst_name;
            file.ctime = now_time;
            file.last_used = now_tick;
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn junk_stats(&self) -> (usize, usize) {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        (guard.junk_files.len(), guard.junk_total_bytes)
    }
}

fn apply_times_to_junk(
    file: &mut VirtualJunkFile,
    atime: SetTime3,
    mtime: SetTime3,
    now: NfsTime3,
) {
    match atime {
        SetTime3::DontChange => {}
        SetTime3::SetToServerTime => file.atime = now,
        SetTime3::SetToClientTime(t) => file.atime = t,
    }
    match mtime {
        SetTime3::DontChange => {}
        SetTime3::SetToServerTime => file.mtime = now,
        SetTime3::SetToClientTime(t) => file.mtime = t,
    }
    file.ctime = now;
}

fn apply_sattr_to_junk_locked(
    guard: &mut HandleTableInner,
    fileid: u64,
    sattr: Sattr3,
    now_tick: u64,
) -> std::result::Result<(), u32> {
    let now_time = NfsTime3::now();
    if let Some(new_size) = sattr.size {
        let new_len = usize::try_from(new_size).map_err(|_| nfs_stat::NFS3ERR_NOSPC)?;
        if new_len > MAX_VIRTUAL_JUNK_TOTAL_BYTES {
            return Err(nfs_stat::NFS3ERR_NOSPC);
        }
        let cur_len = guard
            .junk_files
            .get(&fileid)
            .ok_or(nfs_stat::NFS3ERR_STALE)?
            .data
            .len();
        if new_len > cur_len {
            let growth = new_len - cur_len;
            evict_junk_if_needed(guard, growth, Some(fileid));
            if guard.junk_total_bytes + growth > MAX_VIRTUAL_JUNK_TOTAL_BYTES {
                return Err(nfs_stat::NFS3ERR_NOSPC);
            }
            guard.junk_total_bytes += growth;
        } else {
            guard.junk_total_bytes = guard.junk_total_bytes.saturating_sub(cur_len - new_len);
        }
        let file = guard
            .junk_files
            .get_mut(&fileid)
            .ok_or(nfs_stat::NFS3ERR_STALE)?;
        file.data.resize(new_len, 0);
    }

    let file = guard
        .junk_files
        .get_mut(&fileid)
        .ok_or(nfs_stat::NFS3ERR_STALE)?;
    if let Some(mode) = sattr.mode {
        file.mode = mode & 0o777;
    }
    apply_times_to_junk(file, sattr.atime, sattr.mtime, now_time);
    file.last_used = now_tick;
    Ok(())
}

fn remove_junk_children_locked(guard: &mut HandleTableInner, parent_fileid: u64) {
    let ids: Vec<(u64, String)> = guard
        .junk_files
        .values()
        .filter(|f| f.parent_fileid == parent_fileid)
        .map(|f| (f.fileid, f.name.clone()))
        .collect();
    for (id, name) in ids {
        guard.junk_to_id.remove(&(parent_fileid, name));
        guard.id_to_entry.remove(&id);
        if let Some(removed) = guard.junk_files.remove(&id) {
            guard.junk_total_bytes = guard.junk_total_bytes.saturating_sub(removed.data.len());
        }
    }
}

fn evict_junk_if_needed(
    guard: &mut HandleTableInner,
    incoming_bytes: usize,
    protect_fileid: Option<u64>,
) {
    while (guard.junk_files.len() >= MAX_VIRTUAL_JUNK_ENTRIES && incoming_bytes == 0)
        || (guard.junk_total_bytes + incoming_bytes > MAX_VIRTUAL_JUNK_TOTAL_BYTES)
    {
        let oldest = guard
            .junk_files
            .values()
            .filter(|f| Some(f.fileid) != protect_fileid)
            .min_by_key(|f| f.last_used)
            .map(|f| (f.fileid, f.parent_fileid, f.name.clone()));
        let Some((id, parent_id, name)) = oldest else {
            break;
        };
        guard.junk_to_id.remove(&(parent_id, name));
        guard.id_to_entry.remove(&id);
        if let Some(removed) = guard.junk_files.remove(&id) {
            guard.junk_total_bytes = guard.junk_total_bytes.saturating_sub(removed.data.len());
        }
    }
}

fn evict_handles_if_needed(guard: &mut HandleTableInner) {
    if guard.id_to_entry.len() < MAX_HANDLES {
        return;
    }
    // Evict the oldest 10% of non-pinned physical handles.
    let mut candidates: Vec<(u64, u64)> = guard
        .id_to_entry
        .iter()
        .filter(|(_, e)| !e.pinned && matches!(e.target, HandleTarget::Physical { .. }))
        .map(|(&id, e)| (e.last_used, id))
        .collect();
    candidates.sort_unstable_by_key(|(ts, _)| *ts);
    let to_evict = (MAX_HANDLES / 10).max(1);
    let junk_parents: HashSet<u64> = guard.junk_files.values().map(|f| f.parent_fileid).collect();
    let mut evicted = 0usize;
    for (_, id) in candidates {
        if evicted >= to_evict {
            break;
        }
        if junk_parents.contains(&id) {
            continue;
        }
        if let Some(entry) = guard.id_to_entry.remove(&id) {
            if let HandleTarget::Physical {
                volume_idx,
                rel_path,
            } = entry.target
            {
                guard.path_to_id.remove(&(volume_idx, rel_path));
            }
            evicted += 1;
        }
    }
}
