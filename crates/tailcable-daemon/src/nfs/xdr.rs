//! Zero-dependency RFC 4506 XDR codec and RFC 5531 ONC-RPC v2 TCP Record Marking.
//!
//! Covers all wire primitives required by MOUNTv3 (`prog = 100005, vers = 3`) and
//! NFSv3 (`prog = 100003, vers = 3`, RFC 1813).

use std::io;
use std::time::{SystemTime, UNIX_EPOCH};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Maximum reassembled ONC-RPC TCP record size (2 MiB) to bound memory against malformed/DoS frames.
pub const MAX_RPC_RECORD_BYTES: usize = 2 * 1024 * 1024;
/// Maximum `AUTH_*` credential/verifier body size per RFC 5531.
pub const MAX_AUTH_BODY_BYTES: usize = 400;

/// ONC-RPC protocol version 2 (RFC 5531).
pub const RPC_VERSION: u32 = 2;
pub const MSG_TYPE_CALL: u32 = 0;
pub const MSG_TYPE_REPLY: u32 = 1;

pub const REPLY_STAT_MSG_ACCEPTED: u32 = 0;
pub const REPLY_STAT_MSG_DENIED: u32 = 1;

pub const ACCEPT_SUCCESS: u32 = 0;
pub const ACCEPT_PROG_UNAVAIL: u32 = 1;
pub const ACCEPT_PROG_MISMATCH: u32 = 2;
pub const ACCEPT_PROC_UNAVAIL: u32 = 3;
pub const ACCEPT_GARBAGE_ARGS: u32 = 4;
#[allow(dead_code)]
pub const ACCEPT_SYSTEM_ERR: u32 = 5;

pub const DENY_RPC_MISMATCH: u32 = 0;

pub const AUTH_NONE: u32 = 0;
pub const AUTH_UNIX: u32 = 1;

/// Default fallback `(uid, gid)` when `AUTH_NONE` or malformed `AUTH_UNIX` is sent.
pub const DEFAULT_FALLBACK_UID: u32 = 501;
pub const DEFAULT_FALLBACK_GID: u32 = 20;

/// ONC-RPC program numbers and versions.
pub const PROG_NFS: u32 = 100_003;
pub const NFS_V3: u32 = 3;
pub const PROG_MOUNT: u32 = 100_005;
pub const MOUNT_V3: u32 = 3;

/// Fixed byte sizes defined by RFC 1813 and our 16-byte handle encoding.
pub const NFS3_FHSIZE: usize = 16;
pub const NFS3_COOKIEVERFSIZE: usize = 8;
pub const NFS3_CREATEVERFSIZE: usize = 8;
pub const NFS3_WRITEVERFSIZE: usize = 8;

/// MOUNTv3 procedure numbers.
pub mod mount_proc {
    pub const NULL: u32 = 0;
    pub const MNT: u32 = 1;
    pub const DUMP: u32 = 2;
    pub const UMNT: u32 = 3;
    pub const UMNTALL: u32 = 4;
    pub const EXPORT: u32 = 5;
}

/// MOUNTv3 status codes (`mountstat3`).
pub mod mount_stat {
    pub const MNT3_OK: u32 = 0;
    pub const MNT3ERR_ACCES: u32 = 13;
}

/// NFSv3 procedure numbers (RFC 1813).
pub mod nfs_proc {
    pub const NULL: u32 = 0;
    pub const GETATTR: u32 = 1;
    pub const SETATTR: u32 = 2;
    pub const LOOKUP: u32 = 3;
    pub const ACCESS: u32 = 4;
    pub const READLINK: u32 = 5;
    pub const READ: u32 = 6;
    pub const WRITE: u32 = 7;
    pub const CREATE: u32 = 8;
    pub const MKDIR: u32 = 9;
    pub const SYMLINK: u32 = 10;
    pub const MKNOD: u32 = 11;
    pub const REMOVE: u32 = 12;
    pub const RMDIR: u32 = 13;
    pub const RENAME: u32 = 14;
    pub const LINK: u32 = 15;
    pub const READDIR: u32 = 16;
    pub const READDIRPLUS: u32 = 17;
    pub const FSSTAT: u32 = 18;
    pub const FSINFO: u32 = 19;
    pub const PATHCONF: u32 = 20;
    pub const COMMIT: u32 = 21;
}

/// NFSv3 status codes (`nfsstat3`, RFC 1813).
#[allow(dead_code)]
pub mod nfs_stat {
    pub const NFS3_OK: u32 = 0;
    pub const NFS3ERR_PERM: u32 = 1;
    pub const NFS3ERR_NOENT: u32 = 2;
    pub const NFS3ERR_IO: u32 = 5;
    pub const NFS3ERR_NXIO: u32 = 6;
    pub const NFS3ERR_ACCES: u32 = 13;
    pub const NFS3ERR_EXIST: u32 = 17;
    pub const NFS3ERR_XDEV: u32 = 18;
    pub const NFS3ERR_NODEV: u32 = 19;
    pub const NFS3ERR_NOTDIR: u32 = 20;
    pub const NFS3ERR_ISDIR: u32 = 21;
    pub const NFS3ERR_INVAL: u32 = 22;
    pub const NFS3ERR_FBIG: u32 = 27;
    pub const NFS3ERR_NOSPC: u32 = 28;
    pub const NFS3ERR_ROFS: u32 = 30;
    pub const NFS3ERR_MLINK: u32 = 31;
    pub const NFS3ERR_NAMETOOLONG: u32 = 63;
    pub const NFS3ERR_NOTEMPTY: u32 = 66;
    pub const NFS3ERR_DQUOT: u32 = 69;
    pub const NFS3ERR_STALE: u32 = 70;
    pub const NFS3ERR_BADHANDLE: u32 = 10_001;
    pub const NFS3ERR_NOT_SYNC: u32 = 10_002;
    pub const NFS3ERR_BAD_COOKIE: u32 = 10_003;
    pub const NFS3ERR_NOTSUPP: u32 = 10_004;
    pub const NFS3ERR_TOOSMALL: u32 = 10_005;
    pub const NFS3ERR_SERVERFAULT: u32 = 10_006;
    pub const NFS3ERR_BADTYPE: u32 = 10_007;
    pub const NFS3ERR_JUKEBOX: u32 = 10_008;
}

/// NFSv3 file types (`ftype3`).
pub mod ftype3 {
    pub const NF3REG: u32 = 1;
    pub const NF3DIR: u32 = 2;
    pub const NF3LNK: u32 = 5;
}

/// NFSv3 `ACCESS` bitmask flags.
pub mod access3 {
    pub const READ: u32 = 0x0001;
    pub const LOOKUP: u32 = 0x0002;
    pub const MODIFY: u32 = 0x0004;
    pub const EXTEND: u32 = 0x0008;
    pub const DELETE: u32 = 0x0010;
    pub const EXECUTE: u32 = 0x0020;
}

/// NFSv3 `WRITE` stability levels (`stable_how`).
pub mod stable_how {
    pub const UNSTABLE: u32 = 0;
    pub const DATA_SYNC: u32 = 1;
    pub const FILE_SYNC: u32 = 2;
}

/// NFSv3 `CREATE` modes (`createmode3`).
pub mod create_mode {
    pub const UNCHECKED: u32 = 0;
    pub const GUARDED: u32 = 1;
    pub const EXCLUSIVE: u32 = 2;
}

/// NFSv3 `FSINFO` property flags.
pub mod fsinfo_props {
    pub const FSF3_HOMOGENEOUS: u32 = 0x0008;
    pub const FSF3_CANSETTIME: u32 = 0x0010;
}

/// Errors produced when decoding malformed XDR payloads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum XdrError {
    UnexpectedEof,
    InvalidUtf8,
    LengthExceeded,
    InvalidEnum(u32),
}

/// Caller identity extracted from ONC-RPC `AUTH_UNIX` credentials (or fallback `(501, 20)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallerCred {
    pub uid: u32,
    pub gid: u32,
}

impl Default for CallerCred {
    fn default() -> Self {
        Self {
            uid: DEFAULT_FALLBACK_UID,
            gid: DEFAULT_FALLBACK_GID,
        }
    }
}

/// Parsed ONC-RPC v2 CALL message header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RpcCallHeader {
    pub xid: u32,
    pub rpcvers: u32,
    pub prog: u32,
    pub vers: u32,
    pub proc_num: u32,
    pub cred: CallerCred,
}

/// RFC 1813 `nfstime3`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NfsTime3 {
    pub seconds: u32,
    pub nseconds: u32,
}

impl NfsTime3 {
    pub fn from_system_time(st: SystemTime) -> Self {
        match st.duration_since(UNIX_EPOCH) {
            Ok(d) => Self {
                seconds: u32::try_from(d.as_secs()).unwrap_or(u32::MAX),
                nseconds: d.subsec_nanos().min(999_999_999),
            },
            Err(_) => Self::default(),
        }
    }

    pub fn to_system_time(self) -> SystemTime {
        UNIX_EPOCH
            + std::time::Duration::new(u64::from(self.seconds), self.nseconds.min(999_999_999))
    }

    pub fn now() -> Self {
        Self::from_system_time(SystemTime::now())
    }
}

/// RFC 1813 `fattr3` (84 wire bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fattr3 {
    pub ftype: u32,
    pub mode: u32,
    pub nlink: u32,
    pub uid: u32,
    pub gid: u32,
    pub size: u64,
    pub used: u64,
    pub rdev1: u32,
    pub rdev2: u32,
    pub fsid: u64,
    pub fileid: u64,
    pub atime: NfsTime3,
    pub mtime: NfsTime3,
    pub ctime: NfsTime3,
}

/// RFC 1813 `wcc_attr` (24 wire bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WccAttr {
    pub size: u64,
    pub mtime: NfsTime3,
    pub ctime: NfsTime3,
}

impl From<Fattr3> for WccAttr {
    fn from(f: Fattr3) -> Self {
        Self {
            size: f.size,
            mtime: f.mtime,
            ctime: f.ctime,
        }
    }
}

/// RFC 1813 `wcc_data`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WccData {
    pub before: Option<WccAttr>,
    pub after: Option<Fattr3>,
}

/// RFC 1813 `set_atime` / `set_mtime`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SetTime3 {
    #[default]
    DontChange,
    SetToServerTime,
    SetToClientTime(NfsTime3),
}

/// RFC 1813 `sattr3`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Sattr3 {
    pub mode: Option<u32>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    pub size: Option<u64>,
    pub atime: SetTime3,
    pub mtime: SetTime3,
}

/// RFC 1813 `diropargs3`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirOpArgs3 {
    pub dir: Vec<u8>,
    pub name: String,
}

/// Compute XDR 4-byte padded length for `len` bytes.
#[inline]
pub const fn xdr_padded_len(len: usize) -> usize {
    (len + 3) & !3
}

/// Zero-copy slice-based RFC 4506 XDR reader.
pub struct XdrReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> XdrReader<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    pub fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }

    pub fn read_u32(&mut self) -> Result<u32, XdrError> {
        if self.remaining() < 4 {
            return Err(XdrError::UnexpectedEof);
        }
        let val = u32::from_be_bytes([
            self.buf[self.pos],
            self.buf[self.pos + 1],
            self.buf[self.pos + 2],
            self.buf[self.pos + 3],
        ]);
        self.pos += 4;
        Ok(val)
    }

    pub fn read_u64(&mut self) -> Result<u64, XdrError> {
        if self.remaining() < 8 {
            return Err(XdrError::UnexpectedEof);
        }
        let val = u64::from_be_bytes([
            self.buf[self.pos],
            self.buf[self.pos + 1],
            self.buf[self.pos + 2],
            self.buf[self.pos + 3],
            self.buf[self.pos + 4],
            self.buf[self.pos + 5],
            self.buf[self.pos + 6],
            self.buf[self.pos + 7],
        ]);
        self.pos += 8;
        Ok(val)
    }

    pub fn read_bool(&mut self) -> Result<bool, XdrError> {
        match self.read_u32()? {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(XdrError::InvalidEnum(other)),
        }
    }

    pub fn read_fixed_opaque<const N: usize>(&mut self) -> Result<[u8; N], XdrError> {
        let padded = xdr_padded_len(N);
        if self.remaining() < padded {
            return Err(XdrError::UnexpectedEof);
        }
        let mut out = [0u8; N];
        out.copy_from_slice(&self.buf[self.pos..self.pos + N]);
        self.pos += padded;
        Ok(out)
    }

    pub fn read_opaque_slice(&mut self, max_len: usize) -> Result<&'a [u8], XdrError> {
        let len = self.read_u32()? as usize;
        if len > max_len {
            return Err(XdrError::LengthExceeded);
        }
        let padded = xdr_padded_len(len);
        if self.remaining() < padded {
            return Err(XdrError::UnexpectedEof);
        }
        let slice = &self.buf[self.pos..self.pos + len];
        self.pos += padded;
        Ok(slice)
    }

    pub fn read_opaque(&mut self, max_len: usize) -> Result<Vec<u8>, XdrError> {
        Ok(self.read_opaque_slice(max_len)?.to_vec())
    }

    pub fn read_string(&mut self, max_len: usize) -> Result<String, XdrError> {
        let bytes = self.read_opaque_slice(max_len)?;
        std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|_| XdrError::InvalidUtf8)
    }

    pub fn read_nfstime3(&mut self) -> Result<NfsTime3, XdrError> {
        let seconds = self.read_u32()?;
        let nseconds = self.read_u32()?;
        Ok(NfsTime3 { seconds, nseconds })
    }

    pub fn read_set_time3(&mut self) -> Result<SetTime3, XdrError> {
        match self.read_u32()? {
            0 => Ok(SetTime3::DontChange),
            1 => Ok(SetTime3::SetToServerTime),
            2 => Ok(SetTime3::SetToClientTime(self.read_nfstime3()?)),
            other => Err(XdrError::InvalidEnum(other)),
        }
    }

    pub fn read_sattr3(&mut self) -> Result<Sattr3, XdrError> {
        let mode = if self.read_bool()? {
            Some(self.read_u32()?)
        } else {
            None
        };
        let uid = if self.read_bool()? {
            Some(self.read_u32()?)
        } else {
            None
        };
        let gid = if self.read_bool()? {
            Some(self.read_u32()?)
        } else {
            None
        };
        let size = if self.read_bool()? {
            Some(self.read_u64()?)
        } else {
            None
        };
        let atime = self.read_set_time3()?;
        let mtime = self.read_set_time3()?;
        Ok(Sattr3 {
            mode,
            uid,
            gid,
            size,
            atime,
            mtime,
        })
    }

    pub fn read_diropargs3(&mut self) -> Result<DirOpArgs3, XdrError> {
        let dir = self.read_opaque(64)?;
        let name = self.read_string(4096)?;
        Ok(DirOpArgs3 { dir, name })
    }

    /// Parse ONC-RPC v2 CALL header and extract `AUTH_UNIX` `(uid, gid)` when present.
    pub fn read_rpc_call_header(&mut self) -> Result<RpcCallHeader, XdrError> {
        let xid = self.read_u32()?;
        let msg_type = self.read_u32()?;
        if msg_type != MSG_TYPE_CALL {
            return Err(XdrError::InvalidEnum(msg_type));
        }
        let rpcvers = self.read_u32()?;
        let prog = self.read_u32()?;
        let vers = self.read_u32()?;
        let proc_num = self.read_u32()?;

        let cred_flavor = self.read_u32()?;
        let cred_body = self.read_opaque_slice(MAX_AUTH_BODY_BYTES)?;
        let cred = if cred_flavor == AUTH_UNIX {
            parse_auth_unix(cred_body).unwrap_or_default()
        } else {
            CallerCred::default()
        };

        // Verifier (ignored for AUTH_NONE / AUTH_UNIX).
        let _verf_flavor = self.read_u32()?;
        let _verf_body = self.read_opaque_slice(MAX_AUTH_BODY_BYTES)?;

        Ok(RpcCallHeader {
            xid,
            rpcvers,
            prog,
            vers,
            proc_num,
            cred,
        })
    }
}

/// Extract `(uid, gid)` from an RFC 5531 `AUTH_UNIX` (`authsys_parms`) credential body.
pub fn parse_auth_unix(body: &[u8]) -> Option<CallerCred> {
    let mut r = XdrReader::new(body);
    let _stamp = r.read_u32().ok()?;
    let _machinename = r.read_opaque_slice(255).ok()?;
    let uid = r.read_u32().ok()?;
    let gid = r.read_u32().ok()?;
    Some(CallerCred { uid, gid })
}

/// Growing RFC 4506 XDR encoder.
#[derive(Debug, Default)]
pub struct XdrWriter {
    buf: Vec<u8>,
}

impl XdrWriter {
    pub fn new() -> Self {
        Self { buf: Vec::new() }
    }

    pub fn with_capacity(cap: usize) -> Self {
        Self {
            buf: Vec::with_capacity(cap),
        }
    }

    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    pub fn into_vec(self) -> Vec<u8> {
        self.buf
    }

    pub fn write_u32(&mut self, val: u32) {
        self.buf.extend_from_slice(&val.to_be_bytes());
    }

    pub fn write_u64(&mut self, val: u64) {
        self.buf.extend_from_slice(&val.to_be_bytes());
    }

    pub fn write_bool(&mut self, val: bool) {
        self.write_u32(u32::from(val));
    }

    pub fn write_fixed_opaque(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
        let pad = xdr_padded_len(bytes.len()) - bytes.len();
        if pad > 0 {
            self.buf.extend_from_slice(&[0u8; 3][..pad]);
        }
    }

    pub fn write_opaque(&mut self, bytes: &[u8]) {
        self.write_u32(bytes.len() as u32);
        self.write_fixed_opaque(bytes);
    }

    pub fn write_string(&mut self, s: &str) {
        self.write_opaque(s.as_bytes());
    }

    pub fn write_nfstime3(&mut self, t: NfsTime3) {
        self.write_u32(t.seconds);
        self.write_u32(t.nseconds);
    }

    pub fn write_fattr3(&mut self, a: &Fattr3) {
        self.write_u32(a.ftype);
        self.write_u32(a.mode);
        self.write_u32(a.nlink);
        self.write_u32(a.uid);
        self.write_u32(a.gid);
        self.write_u64(a.size);
        self.write_u64(a.used);
        self.write_u32(a.rdev1);
        self.write_u32(a.rdev2);
        self.write_u64(a.fsid);
        self.write_u64(a.fileid);
        self.write_nfstime3(a.atime);
        self.write_nfstime3(a.mtime);
        self.write_nfstime3(a.ctime);
    }

    pub fn write_post_op_attr(&mut self, attr: Option<&Fattr3>) {
        match attr {
            Some(a) => {
                self.write_bool(true);
                self.write_fattr3(a);
            }
            None => self.write_bool(false),
        }
    }

    pub fn write_pre_op_attr(&mut self, attr: Option<&WccAttr>) {
        match attr {
            Some(a) => {
                self.write_bool(true);
                self.write_u64(a.size);
                self.write_nfstime3(a.mtime);
                self.write_nfstime3(a.ctime);
            }
            None => self.write_bool(false),
        }
    }

    pub fn write_wcc_data(&mut self, wcc: &WccData) {
        self.write_pre_op_attr(wcc.before.as_ref());
        self.write_post_op_attr(wcc.after.as_ref());
    }

    pub fn write_post_op_fh3(&mut self, fh: Option<&[u8; NFS3_FHSIZE]>) {
        match fh {
            Some(handle) => {
                self.write_bool(true);
                self.write_opaque(handle);
            }
            None => self.write_bool(false),
        }
    }

    pub fn write_raw(&mut self, raw: &[u8]) {
        self.buf.extend_from_slice(raw);
    }
}

/// Encode an ONC-RPC v2 `MSG_ACCEPTED` reply envelope wrapping `body`.
pub fn encode_rpc_accepted_reply(xid: u32, accept_stat: u32, body: &[u8]) -> Vec<u8> {
    let mut w = XdrWriter::with_capacity(24 + body.len());
    w.write_u32(xid);
    w.write_u32(MSG_TYPE_REPLY);
    w.write_u32(REPLY_STAT_MSG_ACCEPTED);
    // Verifier: AUTH_NONE (0), length 0.
    w.write_u32(AUTH_NONE);
    w.write_u32(0);
    w.write_u32(accept_stat);
    w.write_raw(body);
    w.into_vec()
}

/// Encode an ONC-RPC v2 `ACCEPT_PROG_MISMATCH` reply.
pub fn encode_rpc_prog_mismatch(xid: u32, low: u32, high: u32) -> Vec<u8> {
    let mut body = XdrWriter::with_capacity(8);
    body.write_u32(low);
    body.write_u32(high);
    encode_rpc_accepted_reply(xid, ACCEPT_PROG_MISMATCH, &body.into_vec())
}

/// Encode an ONC-RPC v2 `MSG_DENIED / RPC_MISMATCH (2, 2)` reply.
pub fn encode_rpc_version_mismatch(xid: u32) -> Vec<u8> {
    let mut w = XdrWriter::with_capacity(24);
    w.write_u32(xid);
    w.write_u32(MSG_TYPE_REPLY);
    w.write_u32(REPLY_STAT_MSG_DENIED);
    w.write_u32(DENY_RPC_MISMATCH);
    w.write_u32(RPC_VERSION);
    w.write_u32(RPC_VERSION);
    w.into_vec()
}

/// Read one complete RFC 5531 TCP Record-Marked RPC message, reassembling multiple fragments
/// and enforcing `MAX_RPC_RECORD_BYTES` before allocation.
///
/// Returns `Ok(None)` on clean EOF at a record boundary.
pub async fn read_rpc_record<R: AsyncRead + Unpin>(reader: &mut R) -> io::Result<Option<Vec<u8>>> {
    let mut record = Vec::new();
    let mut first_fragment = true;

    loop {
        let mut hdr = [0u8; 4];
        match reader.read_exact(&mut hdr).await {
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::UnexpectedEof && first_fragment => {
                return Ok(None);
            }
            Err(err) => return Err(err),
        }
        first_fragment = false;

        let word = u32::from_be_bytes(hdr);
        let is_last = (word & 0x8000_0000) != 0;
        let frag_len = (word & 0x7fff_ffff) as usize;

        let new_len = record.len().checked_add(frag_len).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "RPC record length overflow")
        })?;
        if new_len > MAX_RPC_RECORD_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("ONC-RPC record size {new_len} exceeds safety cap {MAX_RPC_RECORD_BYTES}"),
            ));
        }

        let start = record.len();
        record.resize(new_len, 0);
        if frag_len > 0 {
            reader.read_exact(&mut record[start..new_len]).await?;
        }

        if is_last {
            return Ok(Some(record));
        }
    }
}

/// Write a single RFC 5531 TCP Record-Marked RPC message fragment (without flushing, so callers
/// can coalesce multiple queued replies before flushing).
pub async fn write_rpc_record_unflushed<W: AsyncWrite + Unpin>(
    writer: &mut W,
    payload: &[u8],
) -> io::Result<()> {
    if payload.len() > MAX_RPC_RECORD_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("RPC reply size {} exceeds max record size", payload.len()),
        ));
    }
    let header = 0x8000_0000u32 | (payload.len() as u32);
    writer.write_all(&header.to_be_bytes()).await?;
    writer.write_all(payload).await?;
    Ok(())
}

/// Write and flush a single RFC 5531 TCP Record-Marked RPC message.
#[cfg(test)]
pub async fn write_rpc_record<W: AsyncWrite + Unpin>(
    writer: &mut W,
    payload: &[u8],
) -> io::Result<()> {
    write_rpc_record_unflushed(writer, payload).await?;
    writer.flush().await
}
