//! Pure-Rust RFC 4918 Class 1 + Class 2 streaming WebDAV server over arbitrary async streams.
//!
//! Designed specifically for TailCable's macOS USB Mass Storage File-Level Fast-Path so that
//! macOS `webdavfs` (`mount_webdav`) mounts remote USB drives **read-write** natively in Finder
//! and Windows WebClient / Linux `gio` clients can browse, stream, upload, rename, and delete
//! files without raw USB block passthrough or external HTTP/WebDAV crate dependencies.
//!
//! Security invariants enforced on every request and `Destination:` header:
//! - Percent-decoding rejects invalid UTF-8, NUL bytes, embedded path separators, and `..` traversal.
//! - Target and parent paths are canonicalized and verified to stay strictly within the exported
//!   volume root(s); symlinks escaping outside the export root are rejected and hidden from listings.
//! - Deleting or moving/replacing the root `/` or any virtual multi-volume partition root is forbidden.

use std::collections::HashMap;
use std::io::SeekFrom;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWrite,
    AsyncWriteExt, BufReader,
};
use tokio_util::sync::CancellationToken;
use tracing::{debug, trace};

use crate::{DaemonError, Result};

/// Streaming chunk size for `GET` and `PUT` file I/O (64 KiB — supports multi-GB files with O(1) RAM).
const STREAM_CHUNK_BYTES: usize = 64 * 1024;
/// Maximum HTTP header block size (64 KiB).
const MAX_HEADER_BYTES: usize = 64 * 1024;
/// Maximum number of HTTP headers per request.
const MAX_HEADER_COUNT: usize = 128;
/// Maximum XML metadata body buffered for `PROPFIND` / `PROPPATCH` / `LOCK` (256 KiB).
const MAX_XML_BODY_BYTES: usize = 256 * 1024;
/// Default WebDAV lock timeout (30 minutes).
const DEFAULT_LOCK_TTL: Duration = Duration::from_secs(1_800);
/// Maximum number of active in-memory lock tokens retained per exported root.
const MAX_LOCKS: usize = 2_048;

/// Single mounted volume partition inside a [`WebDavExportRoot::MultiVolume`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebDavVolume {
    pub volume_name: String,
    pub mount_path: PathBuf,
}

/// Exported filesystem root served by [`serve_webdav_stream`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebDavExportRoot {
    /// A single mounted USB volume exported directly at `/`.
    SingleVolume { name: String, path: PathBuf },
    /// Multiple mounted partitions exported under a virtual read-only `/` root (`/<vol>/...`).
    MultiVolume {
        label: String,
        volumes: Vec<WebDavVolume>,
    },
}

impl WebDavExportRoot {
    /// Human-readable display name for this export root.
    pub fn display_name(&self) -> &str {
        match self {
            Self::SingleVolume { name, .. } => name,
            Self::MultiVolume { label, .. } => label,
        }
    }
}

impl From<tailcable_sys::StorageExportRoot> for WebDavExportRoot {
    fn from(root: tailcable_sys::StorageExportRoot) -> Self {
        match root {
            tailcable_sys::StorageExportRoot::SingleVolume { name, path } => {
                Self::SingleVolume { name, path }
            }
            tailcable_sys::StorageExportRoot::MultiVolume { label, volumes } => Self::MultiVolume {
                label,
                volumes: volumes
                    .into_iter()
                    .map(|v| WebDavVolume {
                        volume_name: v.volume_name,
                        mount_path: v.mount_path,
                    })
                    .collect(),
            },
        }
    }
}

#[derive(Debug, Clone)]
struct CanonicalVolume {
    segment: String,
    canonical_root: PathBuf,
}

#[derive(Debug, Clone)]
enum CanonicalExportRoot {
    Single {
        name: String,
        canonical_root: PathBuf,
    },
    Multi {
        label: String,
        volumes: Vec<CanonicalVolume>,
    },
}

impl CanonicalExportRoot {
    fn from_export_root(root: &WebDavExportRoot) -> Result<Self> {
        match root {
            WebDavExportRoot::SingleVolume { name, path } => {
                let canonical_root = std::fs::canonicalize(path)?;
                if !canonical_root.is_dir() {
                    return Err(DaemonError::InvalidConfig(format!(
                        "WebDAV export root '{}' is not a directory",
                        canonical_root.display()
                    )));
                }
                Ok(Self::Single {
                    name: name.clone(),
                    canonical_root,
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
                    out.push(CanonicalVolume {
                        segment,
                        canonical_root,
                    });
                }
                if out.is_empty() {
                    return Err(DaemonError::InvalidConfig(
                        "multi-volume WebDAV export has no accessible directories".to_string(),
                    ));
                }
                Ok(Self::Multi {
                    label: label.clone(),
                    volumes: out,
                })
            }
        }
    }
}

#[derive(Debug, Clone)]
struct LockEntry {
    token: String,
    path_key: String,
    owner: String,
    expires_at: Instant,
}

/// Shared in-memory RFC 4918 Class 2 lock table scoped per exported USB storage slot
/// so parallel HTTP/1.1 connections from macOS `webdavfs` share lock state cleanly.
#[derive(Debug, Default)]
pub struct WebDavLockTable {
    locks: StdMutex<HashMap<String, LockEntry>>,
}

impl WebDavLockTable {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn acquire(
        &self,
        path_key: &str,
        owner: String,
        preferred_token: Option<&str>,
    ) -> (String, String) {
        let mut guard = self
            .locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = Instant::now();
        guard.retain(|_, e| e.expires_at > now);

        if let Some(tok) = preferred_token {
            if let Some(existing) = guard.get_mut(tok) {
                if existing.path_key == path_key {
                    existing.expires_at = now + DEFAULT_LOCK_TTL;
                    return (existing.token.clone(), existing.owner.clone());
                }
            }
        }

        if guard.len() >= MAX_LOCKS {
            guard.clear();
        }
        let token = generate_opaque_lock_token();
        guard.insert(
            token.clone(),
            LockEntry {
                token: token.clone(),
                path_key: path_key.to_string(),
                owner: owner.clone(),
                expires_at: now + DEFAULT_LOCK_TTL,
            },
        );
        (token, owner)
    }

    fn unlock(&self, token: &str) -> bool {
        let mut guard = self
            .locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.remove(token).is_some()
    }

    #[cfg(test)]
    fn active_count(&self) -> usize {
        let mut guard = self
            .locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = Instant::now();
        guard.retain(|_, e| e.expires_at > now);
        guard.len()
    }
}

/// Serves HTTP/1.1 Keep-Alive RFC 4918 WebDAV requests over `stream` for `export_root`.
pub async fn serve_webdav_stream<S>(
    export_root: WebDavExportRoot,
    locks: Arc<WebDavLockTable>,
    stream: S,
    cancel: CancellationToken,
) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let root = CanonicalExportRoot::from_export_root(&export_root)?;
    let (read_half, mut write_half) = tokio::io::split(stream);
    let mut reader = BufReader::with_capacity(STREAM_CHUNK_BYTES, read_half);

    loop {
        let req = tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            res = read_http_request_head(&mut reader) => match res {
                Ok(Some(req)) => req,
                Ok(None) => break, // clean client EOF between keep-alive requests
                Err(HttpParseError::BadRequest(msg)) => {
                    let _ = send_simple_response(&mut write_half, 400, "Bad Request", false, &msg).await;
                    break;
                }
                Err(HttpParseError::HeaderTooLarge) => {
                    let _ = send_simple_response(&mut write_half, 431, "Request Header Fields Too Large", false, "").await;
                    break;
                }
                Err(HttpParseError::Io(err)) => {
                    debug!(error = %err, "WebDAV stream read ended");
                    break;
                }
            }
        };

        let keep_alive = req.keep_alive && !cancel.is_cancelled();
        trace!(method = %req.method, target = %req.target, keep_alive, "WebDAV request");

        let continue_conn = handle_webdav_request(
            &root,
            &locks,
            &req,
            &mut reader,
            &mut write_half,
            keep_alive,
        )
        .await?;

        if !continue_conn || !keep_alive || cancel.is_cancelled() {
            break;
        }
    }

    let _ = write_half.shutdown().await;
    Ok(())
}

// ============================================================================
// HTTP/1.1 Request Head & Body Parsing
// ============================================================================

#[derive(Debug)]
struct HttpRequestHead {
    method: String,
    target: String,
    headers: HashMap<String, String>,
    keep_alive: bool,
    chunked: bool,
    content_length: Option<u64>,
}

impl HttpRequestHead {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }
}

enum HttpParseError {
    BadRequest(String),
    HeaderTooLarge,
    Io(std::io::Error),
}

async fn read_http_request_head<R: AsyncBufRead + Unpin>(
    reader: &mut R,
) -> std::result::Result<Option<HttpRequestHead>, HttpParseError> {
    let mut request_line = String::new();
    let mut total_bytes = 0usize;

    loop {
        request_line.clear();
        let n = reader
            .read_line(&mut request_line)
            .await
            .map_err(HttpParseError::Io)?;
        if n == 0 {
            return Ok(None);
        }
        total_bytes += n;
        if total_bytes > MAX_HEADER_BYTES {
            return Err(HttpParseError::HeaderTooLarge);
        }
        // RFC 9112: ignore leading empty CRLF lines between keep-alive requests.
        if request_line == "\r\n" || request_line == "\n" {
            continue;
        }
        break;
    }

    let trimmed = request_line.trim_end_matches(['\r', '\n']);
    let mut parts = trimmed.split_whitespace();
    let Some(method) = parts.next() else {
        return Err(HttpParseError::BadRequest("missing HTTP method".into()));
    };
    let Some(target) = parts.next() else {
        return Err(HttpParseError::BadRequest("missing request target".into()));
    };
    let Some(version) = parts.next() else {
        return Err(HttpParseError::BadRequest("missing HTTP version".into()));
    };
    if !version.starts_with("HTTP/1.") {
        return Err(HttpParseError::BadRequest(format!(
            "unsupported HTTP version '{version}'"
        )));
    }

    let mut headers: HashMap<String, String> = HashMap::new();
    let mut header_count = 0usize;
    let mut line = String::new();

    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .await
            .map_err(HttpParseError::Io)?;
        if n == 0 {
            return Err(HttpParseError::BadRequest(
                "unexpected EOF inside HTTP headers".into(),
            ));
        }
        total_bytes += n;
        if total_bytes > MAX_HEADER_BYTES {
            return Err(HttpParseError::HeaderTooLarge);
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        header_count += 1;
        if header_count > MAX_HEADER_COUNT {
            return Err(HttpParseError::HeaderTooLarge);
        }
        let Some((name, val)) = trimmed.split_once(':') else {
            return Err(HttpParseError::BadRequest(format!(
                "malformed HTTP header '{trimmed}'"
            )));
        };
        let key = name.trim().to_ascii_lowercase();
        let value = val.trim().to_string();
        headers
            .entry(key)
            .and_modify(|existing| {
                existing.push_str(", ");
                existing.push_str(&value);
            })
            .or_insert(value);
    }

    let conn_hdr = headers
        .get("connection")
        .map(|v| v.to_ascii_lowercase())
        .unwrap_or_default();
    let keep_alive = if version == "HTTP/1.1" {
        !conn_hdr.split(',').any(|t| t.trim() == "close")
    } else {
        conn_hdr.split(',').any(|t| t.trim() == "keep-alive")
    };

    let chunked = headers
        .get("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));

    let content_length = match headers.get("content-length") {
        Some(raw) => {
            let parsed = raw.trim().parse::<u64>().map_err(|_| {
                HttpParseError::BadRequest(format!("invalid Content-Length '{raw}'"))
            })?;
            Some(parsed)
        }
        None => None,
    };

    Ok(Some(HttpRequestHead {
        method: method.to_ascii_uppercase(),
        target: target.to_string(),
        headers,
        keep_alive,
        chunked,
        content_length,
    }))
}

enum ChunkSink<'a> {
    BoundedVec {
        buf: &'a mut Vec<u8>,
        max_capture: usize,
    },
    File(&'a mut tokio::fs::File),
}

async fn drain_request_body<R: AsyncBufRead + Unpin>(
    req: &HttpRequestHead,
    reader: &mut R,
    max_capture: usize,
) -> std::result::Result<Vec<u8>, std::io::Error> {
    let mut captured = Vec::new();
    if req.chunked {
        stream_chunked_body(
            reader,
            ChunkSink::BoundedVec {
                buf: &mut captured,
                max_capture,
            },
        )
        .await?;
    } else if let Some(mut remaining) = req.content_length {
        let mut buf = vec![0u8; STREAM_CHUNK_BYTES.min(remaining as usize).max(1)];
        while remaining > 0 {
            let to_read = (remaining as usize).min(buf.len());
            let n = reader.read(&mut buf[..to_read]).await?;
            if n == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "EOF while reading request body",
                ));
            }
            if captured.len() < max_capture {
                let take = (max_capture - captured.len()).min(n);
                captured.extend_from_slice(&buf[..take]);
            }
            remaining -= n as u64;
        }
    }
    Ok(captured)
}

async fn stream_chunked_body<R>(
    reader: &mut R,
    mut sink: ChunkSink<'_>,
) -> std::result::Result<(), std::io::Error>
where
    R: AsyncBufRead + Unpin,
{
    let mut line = String::new();
    let mut buf = vec![0u8; STREAM_CHUNK_BYTES];

    loop {
        line.clear();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "EOF reading chunk size",
            ));
        }
        let size_str = line
            .trim_end_matches(['\r', '\n'])
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let chunk_len = usize::from_str_radix(size_str, 16).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("invalid chunk size '{size_str}'"),
            )
        })?;

        if chunk_len == 0 {
            // Drain optional trailer headers until blank CRLF line.
            loop {
                line.clear();
                let tn = reader.read_line(&mut line).await?;
                if tn == 0 || line == "\r\n" || line == "\n" {
                    break;
                }
            }
            return Ok(());
        }

        let mut remaining = chunk_len;
        while remaining > 0 {
            let to_read = remaining.min(buf.len());
            reader.read_exact(&mut buf[..to_read]).await?;
            match &mut sink {
                ChunkSink::BoundedVec {
                    buf: captured,
                    max_capture,
                } => {
                    if captured.len() < *max_capture {
                        let take = (*max_capture - captured.len()).min(to_read);
                        captured.extend_from_slice(&buf[..take]);
                    }
                }
                ChunkSink::File(file) => {
                    file.write_all(&buf[..to_read]).await?;
                }
            }
            remaining -= to_read;
        }

        // Consume trailing CRLF after chunk payload.
        let mut crlf = [0u8; 2];
        reader.read_exact(&mut crlf).await?;
        if &crlf != b"\r\n" {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "missing CRLF after chunk payload",
            ));
        }
    }
}

// ============================================================================
// Secure Path Resolution (Traversal & Symlink Escape Prevention)
// ============================================================================

#[derive(Debug, Clone)]
enum ResolvedDavTarget {
    /// Virtual read-only `/` root listing mounted partitions in [`WebDavExportRoot::MultiVolume`].
    VirtualRoot,
    /// Concrete filesystem target strictly inside `canonical_root`.
    FsPath {
        canonical_root: PathBuf,
        fs_path: PathBuf,
        /// Exact decoded segments from WebDAV root (used to build canonical `%XX`-encoded hrefs).
        segments: Vec<String>,
        /// True when targeting the export root `/` or a multi-volume partition root `/<vol>`.
        is_protected_root: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PathResolveError {
    BadRequest,
    Forbidden,
    NotFound,
    Conflict,
}

fn parse_request_path_segments(
    raw_target: &str,
) -> std::result::Result<Vec<String>, PathResolveError> {
    let without_query = raw_target.split('?').next().unwrap_or(raw_target);
    let path_only = if let Some(rest) = without_query
        .strip_prefix("http://")
        .or_else(|| without_query.strip_prefix("https://"))
    {
        match rest.find('/') {
            Some(idx) => &rest[idx..],
            None => "/",
        }
    } else {
        without_query
    };

    if !path_only.starts_with('/') {
        return Err(PathResolveError::BadRequest);
    }

    let mut segments = Vec::new();
    for raw_seg in path_only.split('/') {
        if raw_seg.is_empty() {
            continue;
        }
        let decoded = percent_decode_utf8(raw_seg).ok_or(PathResolveError::BadRequest)?;
        if decoded.contains('\0') || decoded.contains('/') || decoded.contains('\\') {
            return Err(PathResolveError::Forbidden);
        }
        if decoded == ".." || decoded == "." {
            return Err(PathResolveError::Forbidden);
        }
        #[cfg(windows)]
        if decoded.contains(':') {
            // Reject Windows drive-letter prefixes (e.g. `C:`, `C:foo`) and NTFS Alternate
            // Data Streams (`file.txt:$DATA`) before joining onto `\\?\E:\`.
            return Err(PathResolveError::Forbidden);
        }
        let mut comps = Path::new(&decoded).components();
        if !matches!(
            (comps.next(), comps.next()),
            (Some(std::path::Component::Normal(_)), None)
        ) {
            return Err(PathResolveError::Forbidden);
        }
        segments.push(decoded);
    }
    Ok(segments)
}

async fn resolve_dav_target(
    root: &CanonicalExportRoot,
    raw_target: &str,
    must_exist: bool,
) -> std::result::Result<ResolvedDavTarget, PathResolveError> {
    let segments = parse_request_path_segments(raw_target)?;

    match root {
        CanonicalExportRoot::Single { canonical_root, .. } => {
            if segments.is_empty() {
                return Ok(ResolvedDavTarget::FsPath {
                    canonical_root: canonical_root.clone(),
                    fs_path: canonical_root.clone(),
                    segments,
                    is_protected_root: true,
                });
            }
            let fs_path =
                resolve_within_canonical_root(canonical_root, &segments, must_exist).await?;
            Ok(ResolvedDavTarget::FsPath {
                canonical_root: canonical_root.clone(),
                fs_path,
                segments,
                is_protected_root: false,
            })
        }
        CanonicalExportRoot::Multi { volumes, .. } => {
            if segments.is_empty() {
                return Ok(ResolvedDavTarget::VirtualRoot);
            }
            let vol_seg = &segments[0];
            let Some(vol) = volumes.iter().find(|v| v.segment == *vol_seg) else {
                return Err(PathResolveError::NotFound);
            };
            let sub_segments = &segments[1..];
            if sub_segments.is_empty() {
                return Ok(ResolvedDavTarget::FsPath {
                    canonical_root: vol.canonical_root.clone(),
                    fs_path: vol.canonical_root.clone(),
                    segments,
                    is_protected_root: true,
                });
            }
            let fs_path =
                resolve_within_canonical_root(&vol.canonical_root, sub_segments, must_exist)
                    .await?;
            Ok(ResolvedDavTarget::FsPath {
                canonical_root: vol.canonical_root.clone(),
                fs_path,
                segments,
                is_protected_root: false,
            })
        }
    }
}

async fn resolve_within_canonical_root(
    canonical_root: &Path,
    rel_segments: &[String],
    must_exist: bool,
) -> std::result::Result<PathBuf, PathResolveError> {
    let mut candidate = canonical_root.to_path_buf();
    for seg in rel_segments {
        candidate.push(seg);
    }

    match tokio::fs::symlink_metadata(&candidate).await {
        Ok(meta) => {
            // Existing file, directory, or symlink: canonicalize and enforce root containment.
            match tokio::fs::canonicalize(&candidate).await {
                Ok(canon) if canon.starts_with(canonical_root) => Ok(canon),
                Ok(_) => Err(PathResolveError::Forbidden),
                Err(_) if meta.file_type().is_symlink() => Err(PathResolveError::Forbidden),
                Err(_) => Err(PathResolveError::NotFound),
            }
        }
        Err(_) if must_exist => Err(PathResolveError::NotFound),
        Err(_) => {
            // Target does not exist yet (e.g. PUT / MKCOL / MOVE / COPY destination):
            // parent directory MUST exist and canonicalize inside `canonical_root`.
            let Some(parent) = candidate.parent() else {
                return Err(PathResolveError::Conflict);
            };
            let canon_parent = tokio::fs::canonicalize(parent)
                .await
                .map_err(|_| PathResolveError::Conflict)?;
            if !canon_parent.starts_with(canonical_root) {
                return Err(PathResolveError::Forbidden);
            }
            let Some(leaf) = candidate.file_name() else {
                return Err(PathResolveError::BadRequest);
            };
            Ok(canon_parent.join(leaf))
        }
    }
}

fn format_dav_href(segments: &[String], is_collection: bool) -> String {
    if segments.is_empty() {
        return "/".to_string();
    }
    let mut out = String::new();
    for seg in segments {
        out.push('/');
        out.push_str(&percent_encode_path_segment(seg));
    }
    if is_collection {
        out.push('/');
    }
    out
}

// ============================================================================
// WebDAV Method Dispatch
// ============================================================================

async fn handle_webdav_request<R, W>(
    root: &CanonicalExportRoot,
    locks: &Arc<WebDavLockTable>,
    req: &HttpRequestHead,
    reader: &mut R,
    writer: &mut W,
    keep_alive: bool,
) -> Result<bool>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    match req.method.as_str() {
        "OPTIONS" => {
            let _ = drain_request_body(req, reader, 0).await;
            let resp = format!(
                "HTTP/1.1 200 OK\r\n\
                 DAV: 1, 2\r\n\
                 MS-Author-Via: DAV\r\n\
                 Allow: OPTIONS, GET, HEAD, PUT, DELETE, PROPFIND, PROPPATCH, MKCOL, COPY, MOVE, LOCK, UNLOCK\r\n\
                 Content-Length: 0\r\n\
                 Connection: {}\r\n\r\n",
                conn_header_val(keep_alive)
            );
            writer.write_all(resp.as_bytes()).await?;
            writer.flush().await?;
            Ok(true)
        }
        "PROPFIND" => {
            let _ = drain_request_body(req, reader, MAX_XML_BODY_BYTES).await;
            handle_propfind(root, req, writer, keep_alive).await?;
            Ok(true)
        }
        "PROPPATCH" => {
            let _ = drain_request_body(req, reader, MAX_XML_BODY_BYTES).await;
            handle_proppatch(root, req, writer, keep_alive).await?;
            Ok(true)
        }
        "LOCK" => {
            let body = drain_request_body(req, reader, MAX_XML_BODY_BYTES).await?;
            handle_lock(root, locks, req, &body, writer, keep_alive).await?;
            Ok(true)
        }
        "UNLOCK" => {
            let _ = drain_request_body(req, reader, 0).await;
            handle_unlock(locks, req, writer, keep_alive).await?;
            Ok(true)
        }
        "GET" | "HEAD" => {
            let _ = drain_request_body(req, reader, 0).await;
            handle_get_or_head(root, req, writer, keep_alive, req.method == "HEAD").await?;
            Ok(true)
        }
        "PUT" => handle_put(root, req, reader, writer, keep_alive).await,
        "MKCOL" => {
            let body = drain_request_body(req, reader, 64).await?;
            handle_mkcol(root, req, !body.is_empty(), writer, keep_alive).await?;
            Ok(true)
        }
        "DELETE" => {
            let _ = drain_request_body(req, reader, 0).await;
            handle_delete(root, req, writer, keep_alive).await?;
            Ok(true)
        }
        "MOVE" => {
            let _ = drain_request_body(req, reader, 0).await;
            handle_move_or_copy(root, req, writer, keep_alive, true).await?;
            Ok(true)
        }
        "COPY" => {
            let _ = drain_request_body(req, reader, 0).await;
            handle_move_or_copy(root, req, writer, keep_alive, false).await?;
            Ok(true)
        }
        _ => {
            let _ = drain_request_body(req, reader, 0).await;
            send_simple_response(writer, 405, "Method Not Allowed", keep_alive, "").await?;
            Ok(true)
        }
    }
}

async fn handle_propfind<W: AsyncWrite + Unpin>(
    root: &CanonicalExportRoot,
    req: &HttpRequestHead,
    writer: &mut W,
    keep_alive: bool,
) -> Result<()> {
    let depth = match req.header("depth").map(|d| d.trim().to_ascii_lowercase()) {
        Some(ref d) if d == "0" => 0u8,
        _ => 1u8, // clamp Depth: 1 or Depth: infinity to 1 for bounded response size
    };

    let target = match resolve_dav_target(root, &req.target, true).await {
        Ok(t) => t,
        Err(err) => {
            send_path_error(writer, err, keep_alive).await?;
            return Ok(());
        }
    };

    let mut xml = String::with_capacity(2048);
    xml.push_str(r#"<?xml version="1.0" encoding="utf-8"?>"#);
    xml.push_str(r#"<D:multistatus xmlns:D="DAV:">"#);

    match target {
        ResolvedDavTarget::VirtualRoot => {
            let (label, volumes) = match root {
                CanonicalExportRoot::Multi { label, volumes } => (label.as_str(), volumes),
                CanonicalExportRoot::Single { .. } => unreachable!(),
            };
            let now = SystemTime::now();
            let (total_avail, total_used) = volumes.iter().fold((0u64, 0u64), |acc, v| {
                let (a, u) = query_fs_quota(&v.canonical_root);
                (acc.0.saturating_add(a), acc.1.saturating_add(u))
            });
            append_collection_response(
                &mut xml,
                "/",
                label,
                now,
                now,
                "\"virtual-root\"",
                Some((total_avail, total_used)),
            );
            if depth >= 1 {
                for vol in volumes {
                    if let Ok(meta) = tokio::fs::metadata(&vol.canonical_root).await {
                        let segs = vec![vol.segment.clone()];
                        let href = format_dav_href(&segs, true);
                        let quota = query_fs_quota(&vol.canonical_root);
                        append_fs_response(&mut xml, &href, &vol.segment, &meta, Some(quota));
                    }
                }
            }
        }
        ResolvedDavTarget::FsPath {
            canonical_root,
            fs_path,
            segments,
            ..
        } => {
            let Ok(meta) = tokio::fs::metadata(&fs_path).await else {
                send_simple_response(writer, 404, "Not Found", keep_alive, "").await?;
                return Ok(());
            };
            let is_dir = meta.is_dir();
            let href = format_dav_href(&segments, is_dir);
            let display = segments
                .last()
                .map(String::as_str)
                .unwrap_or_else(|| match root {
                    CanonicalExportRoot::Single { name, .. } => name.as_str(),
                    CanonicalExportRoot::Multi { label, .. } => label.as_str(),
                });
            let quota = is_dir.then(|| query_fs_quota(&fs_path));
            append_fs_response(&mut xml, &href, display, &meta, quota);

            if is_dir && depth >= 1 {
                if let Ok(mut rd) = tokio::fs::read_dir(&fs_path).await {
                    let mut children = Vec::new();
                    while let Ok(Some(entry)) = rd.next_entry().await {
                        children.push(entry);
                    }
                    children.sort_by_key(|e| e.file_name());

                    for entry in children {
                        let name_os = entry.file_name();
                        let Some(name_str) = name_os.to_str() else {
                            continue;
                        };
                        let child_path = entry.path();
                        // Verify symlinks do not escape the canonical export root.
                        let Ok(canon_child) = tokio::fs::canonicalize(&child_path).await else {
                            continue;
                        };
                        if !canon_child.starts_with(&canonical_root) {
                            continue;
                        }
                        let Ok(child_meta) = tokio::fs::metadata(&canon_child).await else {
                            continue;
                        };
                        let mut child_segs = segments.clone();
                        child_segs.push(name_str.to_string());
                        let child_href = format_dav_href(&child_segs, child_meta.is_dir());
                        append_fs_response(&mut xml, &child_href, name_str, &child_meta, None);
                    }
                }
            }
        }
    }

    xml.push_str("</D:multistatus>");
    send_xml_response(writer, 207, "Multi-Status", keep_alive, None, &xml).await
}

async fn handle_proppatch<W: AsyncWrite + Unpin>(
    root: &CanonicalExportRoot,
    req: &HttpRequestHead,
    writer: &mut W,
    keep_alive: bool,
) -> Result<()> {
    let target = match resolve_dav_target(root, &req.target, true).await {
        Ok(t) => t,
        Err(err) => {
            send_path_error(writer, err, keep_alive).await?;
            return Ok(());
        }
    };

    let href = match target {
        ResolvedDavTarget::VirtualRoot => {
            send_simple_response(writer, 403, "Forbidden", keep_alive, "").await?;
            return Ok(());
        }
        ResolvedDavTarget::FsPath {
            fs_path, segments, ..
        } => {
            let is_dir = tokio::fs::metadata(&fs_path)
                .await
                .map(|m| m.is_dir())
                .unwrap_or(false);
            format_dav_href(&segments, is_dir)
        }
    };

    let xml = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><D:multistatus xmlns:D="DAV:"><D:response><D:href>{}</D:href><D:propstat><D:prop/><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>"#,
        xml_escape(&href)
    );
    send_xml_response(writer, 207, "Multi-Status", keep_alive, None, &xml).await
}

async fn handle_lock<W: AsyncWrite + Unpin>(
    root: &CanonicalExportRoot,
    locks: &Arc<WebDavLockTable>,
    req: &HttpRequestHead,
    body: &[u8],
    writer: &mut W,
    keep_alive: bool,
) -> Result<()> {
    let target = match resolve_dav_target(root, &req.target, false).await {
        Ok(t) => t,
        Err(err) => {
            send_path_error(writer, err, keep_alive).await?;
            return Ok(());
        }
    };

    let (fs_path, path_key) = match target {
        ResolvedDavTarget::VirtualRoot => {
            send_simple_response(writer, 403, "Forbidden", keep_alive, "").await?;
            return Ok(());
        }
        ResolvedDavTarget::FsPath {
            fs_path, segments, ..
        } => (fs_path, format_dav_href(&segments, false)),
    };

    // RFC 4918 allows locking a not-yet-existing resource (macOS Finder creates lock-null files).
    if tokio::fs::symlink_metadata(&fs_path).await.is_err() {
        let _ = tokio::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&fs_path)
            .await;
    }

    let preferred_token = req.header("if").and_then(extract_lock_token);
    let requested_owner = extract_xml_owner(body).unwrap_or_else(|| "tailcable".to_string());
    let (token, owner) = locks.acquire(&path_key, requested_owner, preferred_token.as_deref());
    let timeout_secs = DEFAULT_LOCK_TTL.as_secs();

    let xml = format!(
        r#"<?xml version="1.0" encoding="utf-8"?><D:prop xmlns:D="DAV:"><D:lockdiscovery><D:activelock><D:locktype><D:write/></D:locktype><D:lockscope><D:exclusive/></D:lockscope><D:depth>0</D:depth><D:owner>{}</D:owner><D:timeout>Second-{timeout_secs}</D:timeout><D:locktoken><D:href>{}</D:href></D:locktoken><D:lockroot><D:href>{}</D:href></D:lockroot></D:activelock></D:lockdiscovery></D:prop>"#,
        xml_escape(&owner),
        xml_escape(&token),
        xml_escape(&path_key)
    );

    let lock_header = format!("Lock-Token: <{token}>\r\n");
    send_xml_response(writer, 200, "OK", keep_alive, Some(&lock_header), &xml).await
}

async fn handle_unlock<W: AsyncWrite + Unpin>(
    locks: &Arc<WebDavLockTable>,
    req: &HttpRequestHead,
    writer: &mut W,
    keep_alive: bool,
) -> Result<()> {
    if let Some(raw_tok) = req.header("lock-token") {
        let token = raw_tok.trim().trim_start_matches('<').trim_end_matches('>');
        locks.unlock(token);
    }
    send_simple_response(writer, 204, "No Content", keep_alive, "").await
}

async fn handle_get_or_head<W: AsyncWrite + Unpin>(
    root: &CanonicalExportRoot,
    req: &HttpRequestHead,
    writer: &mut W,
    keep_alive: bool,
    head_only: bool,
) -> Result<()> {
    let target = match resolve_dav_target(root, &req.target, true).await {
        Ok(t) => t,
        Err(err) => {
            send_path_error(writer, err, keep_alive).await?;
            return Ok(());
        }
    };

    match target {
        ResolvedDavTarget::VirtualRoot => {
            let (label, volumes) = match root {
                CanonicalExportRoot::Multi { label, volumes } => (label.as_str(), volumes),
                CanonicalExportRoot::Single { .. } => unreachable!(),
            };
            let entries: Vec<(String, String)> = volumes
                .iter()
                .map(|v| {
                    let href = format_dav_href(std::slice::from_ref(&v.segment), true);
                    (href, format!("{}/", v.segment))
                })
                .collect();
            let html = render_directory_html(label, &entries);
            send_html_response(writer, keep_alive, head_only, &html).await
        }
        ResolvedDavTarget::FsPath {
            canonical_root,
            fs_path,
            segments,
            ..
        } => {
            let Ok(meta) = tokio::fs::metadata(&fs_path).await else {
                send_simple_response(writer, 404, "Not Found", keep_alive, "").await?;
                return Ok(());
            };

            if meta.is_dir() {
                let mut entries = Vec::new();
                if !segments.is_empty() {
                    let parent_href = format_dav_href(&segments[..segments.len() - 1], true);
                    entries.push((parent_href, "../".to_string()));
                }
                if let Ok(mut rd) = tokio::fs::read_dir(&fs_path).await {
                    let mut names = Vec::new();
                    while let Ok(Some(entry)) = rd.next_entry().await {
                        names.push(entry);
                    }
                    names.sort_by_key(|e| e.file_name());
                    for entry in names {
                        let Some(name_str) = entry.file_name().to_str().map(str::to_string) else {
                            continue;
                        };
                        let Ok(canon) = tokio::fs::canonicalize(entry.path()).await else {
                            continue;
                        };
                        if !canon.starts_with(&canonical_root) {
                            continue;
                        }
                        let is_dir = tokio::fs::metadata(&canon)
                            .await
                            .map(|m| m.is_dir())
                            .unwrap_or(false);
                        let mut child_segs = segments.clone();
                        child_segs.push(name_str.clone());
                        let href = format_dav_href(&child_segs, is_dir);
                        let label = if is_dir {
                            format!("{name_str}/")
                        } else {
                            name_str
                        };
                        entries.push((href, label));
                    }
                }
                let title = format_dav_href(&segments, true);
                let html = render_directory_html(&title, &entries);
                return send_html_response(writer, keep_alive, head_only, &html).await;
            }

            let total_len = meta.len();
            let etag = compute_etag(&meta);
            let last_mod = format_http_date(meta.modified().unwrap_or(UNIX_EPOCH));
            let content_type = guess_content_type(&fs_path);

            let (status_code, status_text, start, end, content_range_hdr) =
                if let Some(range_hdr) = req.header("range") {
                    match parse_single_byte_range(range_hdr, total_len) {
                        RangeParseResult::Valid { start, end } => (
                            206u16,
                            "Partial Content",
                            start,
                            end,
                            Some(format!(
                                "Content-Range: bytes {start}-{end}/{total_len}\r\n"
                            )),
                        ),
                        RangeParseResult::Unsatisfiable => {
                            let resp = format!(
                                "HTTP/1.1 416 Range Not Satisfiable\r\n\
                                 Content-Range: bytes */{total_len}\r\n\
                                 Content-Length: 0\r\n\
                                 Connection: {}\r\n\r\n",
                                conn_header_val(keep_alive)
                            );
                            writer.write_all(resp.as_bytes()).await?;
                            writer.flush().await?;
                            return Ok(());
                        }
                        RangeParseResult::Ignore => {
                            (200u16, "OK", 0, total_len.saturating_sub(1), None)
                        }
                    }
                } else {
                    (200u16, "OK", 0, total_len.saturating_sub(1), None)
                };

            let send_len = if total_len == 0 && status_code == 200 {
                0
            } else {
                end - start + 1
            };

            let resp_head = format!(
                "HTTP/1.1 {status_code} {status_text}\r\n\
                 Content-Type: {content_type}\r\n\
                 Content-Length: {send_len}\r\n\
                 Accept-Ranges: bytes\r\n\
                 ETag: {etag}\r\n\
                 Last-Modified: {last_mod}\r\n\
                 {}\
                 Connection: {}\r\n\r\n",
                content_range_hdr.as_deref().unwrap_or(""),
                conn_header_val(keep_alive)
            );
            writer.write_all(resp_head.as_bytes()).await?;

            if !head_only && send_len > 0 {
                let mut file = tokio::fs::File::open(&fs_path).await?;
                if start > 0 {
                    file.seek(SeekFrom::Start(start)).await?;
                }
                let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
                let mut remaining = send_len;
                while remaining > 0 {
                    let to_read = (remaining as usize).min(buf.len());
                    let n = file.read(&mut buf[..to_read]).await?;
                    if n == 0 {
                        break;
                    }
                    writer.write_all(&buf[..n]).await?;
                    remaining -= n as u64;
                }
            }
            writer.flush().await?;
            Ok(())
        }
    }
}

async fn handle_put<R, W>(
    root: &CanonicalExportRoot,
    req: &HttpRequestHead,
    reader: &mut R,
    writer: &mut W,
    keep_alive: bool,
) -> Result<bool>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let target = match resolve_dav_target(root, &req.target, false).await {
        Ok(t) => t,
        Err(err) => {
            // Do NOT send 100-continue; close connection if an unconsumed body may follow.
            send_path_error(writer, err, false).await?;
            return Ok(false);
        }
    };

    let fs_path = match target {
        ResolvedDavTarget::VirtualRoot => {
            send_simple_response(writer, 403, "Forbidden", false, "").await?;
            return Ok(false);
        }
        ResolvedDavTarget::FsPath {
            is_protected_root: true,
            ..
        } => {
            send_simple_response(writer, 405, "Method Not Allowed", false, "").await?;
            return Ok(false);
        }
        ResolvedDavTarget::FsPath { fs_path, .. } => fs_path,
    };

    if let Ok(meta) = tokio::fs::metadata(&fs_path).await {
        if meta.is_dir() {
            send_simple_response(writer, 405, "Method Not Allowed", false, "").await?;
            return Ok(false);
        }
    }

    let existed = tokio::fs::symlink_metadata(&fs_path).await.is_ok();

    if req
        .header("expect")
        .is_some_and(|e| e.to_ascii_lowercase().contains("100-continue"))
    {
        writer.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").await?;
        writer.flush().await?;
    }

    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&fs_path)
        .await?;

    if req.chunked {
        stream_chunked_body(reader, ChunkSink::File(&mut file)).await?;
    } else if let Some(mut remaining) = req.content_length {
        let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
        while remaining > 0 {
            let to_read = (remaining as usize).min(buf.len());
            let n = reader.read(&mut buf[..to_read]).await?;
            if n == 0 {
                return Err(DaemonError::Io(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "EOF mid-PUT upload",
                )));
            }
            file.write_all(&buf[..n]).await?;
            remaining -= n as u64;
        }
    }

    file.flush().await?;
    drop(file);

    let etag_hdr = tokio::fs::metadata(&fs_path)
        .await
        .ok()
        .map(|m| format!("ETag: {}\r\n", compute_etag(&m)))
        .unwrap_or_default();

    let (code, text) = if existed {
        (204, "No Content")
    } else {
        (201, "Created")
    };
    let resp = format!(
        "HTTP/1.1 {code} {text}\r\n\
         {etag_hdr}\
         Content-Length: 0\r\n\
         Connection: {}\r\n\r\n",
        conn_header_val(keep_alive)
    );
    writer.write_all(resp.as_bytes()).await?;
    writer.flush().await?;
    Ok(true)
}

async fn handle_mkcol<W: AsyncWrite + Unpin>(
    root: &CanonicalExportRoot,
    req: &HttpRequestHead,
    has_body: bool,
    writer: &mut W,
    keep_alive: bool,
) -> Result<()> {
    if has_body {
        return send_simple_response(writer, 415, "Unsupported Media Type", keep_alive, "").await;
    }

    let target = match resolve_dav_target(root, &req.target, false).await {
        Ok(t) => t,
        Err(err) => {
            send_path_error(writer, err, keep_alive).await?;
            return Ok(());
        }
    };

    let fs_path = match target {
        ResolvedDavTarget::VirtualRoot => {
            return send_simple_response(writer, 403, "Forbidden", keep_alive, "").await;
        }
        ResolvedDavTarget::FsPath {
            is_protected_root: true,
            ..
        } => {
            return send_simple_response(writer, 405, "Method Not Allowed", keep_alive, "").await;
        }
        ResolvedDavTarget::FsPath { fs_path, .. } => fs_path,
    };

    if tokio::fs::symlink_metadata(&fs_path).await.is_ok() {
        return send_simple_response(writer, 405, "Method Not Allowed", keep_alive, "").await;
    }

    tokio::fs::create_dir(&fs_path).await?;
    send_simple_response(writer, 201, "Created", keep_alive, "").await
}

async fn handle_delete<W: AsyncWrite + Unpin>(
    root: &CanonicalExportRoot,
    req: &HttpRequestHead,
    writer: &mut W,
    keep_alive: bool,
) -> Result<()> {
    let target = match resolve_dav_target(root, &req.target, true).await {
        Ok(t) => t,
        Err(err) => {
            send_path_error(writer, err, keep_alive).await?;
            return Ok(());
        }
    };

    let (canonical_root, fs_path) = match target {
        ResolvedDavTarget::VirtualRoot => {
            return send_simple_response(writer, 403, "Forbidden", keep_alive, "").await;
        }
        ResolvedDavTarget::FsPath {
            is_protected_root: true,
            ..
        } => {
            return send_simple_response(writer, 403, "Forbidden", keep_alive, "").await;
        }
        ResolvedDavTarget::FsPath {
            canonical_root,
            fs_path,
            ..
        } => (canonical_root, fs_path),
    };

    if fs_path == canonical_root || !fs_path.starts_with(&canonical_root) {
        return send_simple_response(writer, 403, "Forbidden", keep_alive, "").await;
    }

    let meta = tokio::fs::symlink_metadata(&fs_path).await?;
    if meta.is_dir() && !meta.file_type().is_symlink() {
        tokio::fs::remove_dir_all(&fs_path).await?;
    } else {
        tokio::fs::remove_file(&fs_path).await?;
    }

    send_simple_response(writer, 204, "No Content", keep_alive, "").await
}

async fn handle_move_or_copy<W: AsyncWrite + Unpin>(
    root: &CanonicalExportRoot,
    req: &HttpRequestHead,
    writer: &mut W,
    keep_alive: bool,
    is_move: bool,
) -> Result<()> {
    let Some(destination) = req.header("destination") else {
        return send_simple_response(
            writer,
            400,
            "Bad Request",
            keep_alive,
            "missing Destination",
        )
        .await;
    };

    let overwrite = !req
        .header("overwrite")
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("f"));

    let src = match resolve_dav_target(root, &req.target, true).await {
        Ok(t) => t,
        Err(err) => {
            send_path_error(writer, err, keep_alive).await?;
            return Ok(());
        }
    };
    let dst = match resolve_dav_target(root, destination, false).await {
        Ok(t) => t,
        Err(err) => {
            send_path_error(writer, err, keep_alive).await?;
            return Ok(());
        }
    };

    let (src_root, src_path) = match src {
        ResolvedDavTarget::VirtualRoot
        | ResolvedDavTarget::FsPath {
            is_protected_root: true,
            ..
        } => {
            return send_simple_response(writer, 403, "Forbidden", keep_alive, "").await;
        }
        ResolvedDavTarget::FsPath {
            canonical_root,
            fs_path,
            ..
        } => (canonical_root, fs_path),
    };

    let (dst_root, dst_path) = match dst {
        ResolvedDavTarget::VirtualRoot
        | ResolvedDavTarget::FsPath {
            is_protected_root: true,
            ..
        } => {
            return send_simple_response(writer, 403, "Forbidden", keep_alive, "").await;
        }
        ResolvedDavTarget::FsPath {
            canonical_root,
            fs_path,
            ..
        } => (canonical_root, fs_path),
    };

    if src_path == dst_path || dst_path.starts_with(&src_path) {
        return send_simple_response(writer, 403, "Forbidden", keep_alive, "").await;
    }

    let dst_existed = tokio::fs::symlink_metadata(&dst_path).await.is_ok();
    if dst_existed {
        if !overwrite {
            return send_simple_response(writer, 412, "Precondition Failed", keep_alive, "").await;
        }
        let dst_meta = tokio::fs::symlink_metadata(&dst_path).await?;
        if dst_meta.is_dir() && !dst_meta.file_type().is_symlink() {
            if dst_path == dst_root {
                return send_simple_response(writer, 403, "Forbidden", keep_alive, "").await;
            }
            tokio::fs::remove_dir_all(&dst_path).await?;
        } else {
            tokio::fs::remove_file(&dst_path).await?;
        }
    }

    if is_move {
        if let Err(_rename_err) = tokio::fs::rename(&src_path, &dst_path).await {
            // Cross-device move (e.g. between two partitions in MultiVolume): copy then delete.
            copy_recursive_safe(&src_root, &src_path, &dst_path).await?;
            let src_meta = tokio::fs::symlink_metadata(&src_path).await?;
            if src_meta.is_dir() && !src_meta.file_type().is_symlink() {
                tokio::fs::remove_dir_all(&src_path).await?;
            } else {
                tokio::fs::remove_file(&src_path).await?;
            }
        }
    } else {
        let depth_zero = req.header("depth").is_some_and(|d| d.trim() == "0");
        let src_meta = tokio::fs::metadata(&src_path).await?;
        if src_meta.is_dir() && depth_zero {
            tokio::fs::create_dir_all(&dst_path).await?;
        } else {
            copy_recursive_safe(&src_root, &src_path, &dst_path).await?;
        }
    }

    let (code, text) = if dst_existed {
        (204, "No Content")
    } else {
        (201, "Created")
    };
    send_simple_response(writer, code, text, keep_alive, "").await
}

fn copy_recursive_safe<'a>(
    src_root: &'a Path,
    src: &'a Path,
    dst: &'a Path,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 'a>> {
    Box::pin(async move {
        let canon = tokio::fs::canonicalize(src).await?;
        if !canon.starts_with(src_root) {
            return Err(DaemonError::Io(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "symlink escapes WebDAV root during copy",
            )));
        }
        let meta = tokio::fs::metadata(&canon).await?;
        if meta.is_dir() {
            tokio::fs::create_dir_all(dst).await?;
            let mut rd = tokio::fs::read_dir(&canon).await?;
            while let Some(entry) = rd.next_entry().await? {
                let child_src = entry.path();
                let child_dst = dst.join(entry.file_name());
                copy_recursive_safe(src_root, &child_src, &child_dst).await?;
            }
        } else {
            tokio::fs::copy(&canon, dst).await?;
        }
        Ok(())
    })
}

// ============================================================================
// Response Writers, XML, Dates, Range & Quota Helpers
// ============================================================================

fn conn_header_val(keep_alive: bool) -> &'static str {
    if keep_alive {
        "keep-alive"
    } else {
        "close"
    }
}

async fn send_path_error<W: AsyncWrite + Unpin>(
    writer: &mut W,
    err: PathResolveError,
    keep_alive: bool,
) -> Result<()> {
    match err {
        PathResolveError::BadRequest => {
            send_simple_response(writer, 400, "Bad Request", keep_alive, "").await
        }
        PathResolveError::Forbidden => {
            send_simple_response(writer, 403, "Forbidden", keep_alive, "").await
        }
        PathResolveError::NotFound => {
            send_simple_response(writer, 404, "Not Found", keep_alive, "").await
        }
        PathResolveError::Conflict => {
            send_simple_response(writer, 409, "Conflict", keep_alive, "").await
        }
    }
}

async fn send_simple_response<W: AsyncWrite + Unpin>(
    writer: &mut W,
    code: u16,
    reason: &str,
    keep_alive: bool,
    body: &str,
) -> Result<()> {
    let body_bytes = body.as_bytes();
    let head = if body_bytes.is_empty() {
        format!(
            "HTTP/1.1 {code} {reason}\r\n\
             Content-Length: 0\r\n\
             Connection: {}\r\n\r\n",
            conn_header_val(keep_alive)
        )
    } else {
        format!(
            "HTTP/1.1 {code} {reason}\r\n\
             Content-Type: text/plain; charset=utf-8\r\n\
             Content-Length: {}\r\n\
             Connection: {}\r\n\r\n",
            body_bytes.len(),
            conn_header_val(keep_alive)
        )
    };
    writer.write_all(head.as_bytes()).await?;
    if !body_bytes.is_empty() {
        writer.write_all(body_bytes).await?;
    }
    writer.flush().await?;
    Ok(())
}

async fn send_xml_response<W: AsyncWrite + Unpin>(
    writer: &mut W,
    code: u16,
    reason: &str,
    keep_alive: bool,
    extra_headers: Option<&str>,
    xml: &str,
) -> Result<()> {
    let bytes = xml.as_bytes();
    let head = format!(
        "HTTP/1.1 {code} {reason}\r\n\
         Content-Type: application/xml; charset=\"utf-8\"\r\n\
         Content-Length: {}\r\n\
         {}\
         Connection: {}\r\n\r\n",
        bytes.len(),
        extra_headers.unwrap_or(""),
        conn_header_val(keep_alive)
    );
    writer.write_all(head.as_bytes()).await?;
    writer.write_all(bytes).await?;
    writer.flush().await?;
    Ok(())
}

async fn send_html_response<W: AsyncWrite + Unpin>(
    writer: &mut W,
    keep_alive: bool,
    head_only: bool,
    html: &str,
) -> Result<()> {
    let bytes = html.as_bytes();
    let head = format!(
        "HTTP/1.1 200 OK\r\n\
         Content-Type: text/html; charset=utf-8\r\n\
         Content-Length: {}\r\n\
         Connection: {}\r\n\r\n",
        bytes.len(),
        conn_header_val(keep_alive)
    );
    writer.write_all(head.as_bytes()).await?;
    if !head_only {
        writer.write_all(bytes).await?;
    }
    writer.flush().await?;
    Ok(())
}

fn append_fs_response(
    xml: &mut String,
    href: &str,
    display_name: &str,
    meta: &std::fs::Metadata,
    quota: Option<(u64, u64)>,
) {
    let modified = meta.modified().unwrap_or(UNIX_EPOCH);
    let created = meta.created().unwrap_or(modified);
    let etag = compute_etag(meta);

    if meta.is_dir() {
        append_collection_response(xml, href, display_name, created, modified, &etag, quota);
    } else {
        let len = meta.len();
        let mod_str = format_http_date(modified);
        let crt_str = format_iso8601_utc(created);
        xml.push_str("<D:response><D:href>");
        xml.push_str(&xml_escape(href));
        xml.push_str("</D:href><D:propstat><D:prop>");
        xml.push_str("<D:displayname>");
        xml.push_str(&xml_escape(display_name));
        xml.push_str("</D:displayname>");
        xml.push_str("<D:resourcetype/>");
        xml.push_str(&format!("<D:getcontentlength>{len}</D:getcontentlength>"));
        xml.push_str("<D:getcontenttype>application/octet-stream</D:getcontenttype>");
        xml.push_str(&format!("<D:getlastmodified>{mod_str}</D:getlastmodified>"));
        xml.push_str(&format!("<D:creationdate>{crt_str}</D:creationdate>"));
        xml.push_str(&format!("<D:getetag>{}</D:getetag>", xml_escape(&etag)));
        xml.push_str(
            "<D:supportedlock><D:lockentry><D:lockscope><D:exclusive/></D:lockscope><D:locktype><D:write/></D:locktype></D:lockentry></D:supportedlock>",
        );
        xml.push_str("</D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>");
    }
}

fn append_collection_response(
    xml: &mut String,
    href: &str,
    display_name: &str,
    created: SystemTime,
    modified: SystemTime,
    etag: &str,
    quota: Option<(u64, u64)>,
) {
    let mod_str = format_http_date(modified);
    let crt_str = format_iso8601_utc(created);
    xml.push_str("<D:response><D:href>");
    xml.push_str(&xml_escape(href));
    xml.push_str("</D:href><D:propstat><D:prop>");
    xml.push_str("<D:displayname>");
    xml.push_str(&xml_escape(display_name));
    xml.push_str("</D:displayname>");
    xml.push_str("<D:resourcetype><D:collection/></D:resourcetype>");
    xml.push_str(&format!("<D:getlastmodified>{mod_str}</D:getlastmodified>"));
    xml.push_str(&format!("<D:creationdate>{crt_str}</D:creationdate>"));
    xml.push_str(&format!("<D:getetag>{}</D:getetag>", xml_escape(etag)));
    if let Some((avail, used)) = quota {
        xml.push_str(&format!(
            "<D:quota-available-bytes>{avail}</D:quota-available-bytes>\
             <D:quota-used-bytes>{used}</D:quota-used-bytes>"
        ));
    }
    xml.push_str(
        "<D:supportedlock><D:lockentry><D:lockscope><D:exclusive/></D:lockscope><D:locktype><D:write/></D:locktype></D:lockentry></D:supportedlock>",
    );
    xml.push_str("</D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>");
}

fn render_directory_html(title: &str, entries: &[(String, String)]) -> String {
    let mut html = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>TailCable Drive {}</title></head><body><h1>{}</h1><ul>",
        xml_escape(title),
        xml_escape(title)
    );
    for (href, label) in entries {
        html.push_str(&format!(
            "<li><a href=\"{}\">{}</a></li>",
            xml_escape(href),
            xml_escape(label)
        ));
    }
    html.push_str("</ul></body></html>");
    html
}

enum RangeParseResult {
    Valid { start: u64, end: u64 },
    Unsatisfiable,
    Ignore,
}

fn parse_single_byte_range(header: &str, total_len: u64) -> RangeParseResult {
    let trimmed = header.trim();
    let Some(spec) = trimmed.strip_prefix("bytes=") else {
        return RangeParseResult::Ignore;
    };
    // Only single-range requests are supported; multi-range falls back to full 200 OK.
    if spec.contains(',') {
        return RangeParseResult::Ignore;
    }
    if total_len == 0 {
        return RangeParseResult::Unsatisfiable;
    }
    let Some((start_s, end_s)) = spec.split_once('-') else {
        return RangeParseResult::Ignore;
    };
    let start_s = start_s.trim();
    let end_s = end_s.trim();

    if start_s.is_empty() {
        // Suffix range: bytes=-N
        let Ok(suffix) = end_s.parse::<u64>() else {
            return RangeParseResult::Ignore;
        };
        if suffix == 0 {
            return RangeParseResult::Unsatisfiable;
        }
        let start = total_len.saturating_sub(suffix);
        return RangeParseResult::Valid {
            start,
            end: total_len - 1,
        };
    }

    let Ok(start) = start_s.parse::<u64>() else {
        return RangeParseResult::Ignore;
    };
    if start >= total_len {
        return RangeParseResult::Unsatisfiable;
    }

    let end = if end_s.is_empty() {
        total_len - 1
    } else {
        let Ok(parsed_end) = end_s.parse::<u64>() else {
            return RangeParseResult::Ignore;
        };
        if parsed_end < start {
            return RangeParseResult::Unsatisfiable;
        }
        parsed_end.min(total_len - 1)
    };

    RangeParseResult::Valid { start, end }
}

fn query_fs_quota(path: &Path) -> (u64, u64) {
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        if let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) {
            let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
            // SAFETY: `c_path` is a valid NUL-terminated path and `st` is writable.
            let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut st) };
            if rc == 0 {
                let block_size = if st.f_frsize > 0 {
                    st.f_frsize as u64
                } else {
                    st.f_bsize as u64
                };
                let total = (st.f_blocks as u64).saturating_mul(block_size);
                let avail = (st.f_bavail as u64).saturating_mul(block_size);
                let free = (st.f_bfree as u64).saturating_mul(block_size);
                let used = total.saturating_sub(free);
                return (avail, used);
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    // Safe fallback if statvfs is unavailable (reports generous 16 GiB free space).
    (16 * 1024 * 1024 * 1024, 0)
}

fn compute_etag(meta: &std::fs::Metadata) -> String {
    let (secs, nanos) = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| (d.as_secs(), d.subsec_nanos()))
        .unwrap_or((0, 0));
    format!("\"{}-{secs}-{nanos}\"", meta.len())
}

fn guess_content_type(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("txt" | "log" | "md" | "csv") => "text/plain; charset=utf-8",
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("json") => "application/json",
        Some("xml") => "application/xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("pdf") => "application/pdf",
        Some("zip") => "application/zip",
        _ => "application/octet-stream",
    }
}

fn sanitize_virtual_segment(name: &str) -> String {
    let cleaned: String = name
        .trim()
        .chars()
        .filter(|&c| c != '/' && c != '\\' && c != '\0')
        .collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "Volume".to_string()
    } else {
        cleaned
    }
}

fn generate_opaque_lock_token() -> String {
    let mut b = [0u8; 16];
    let _ = getrandom::getrandom(&mut b);
    // RFC 4122 v4 UUID bits
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "opaquelocktoken:{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

fn extract_lock_token(if_header: &str) -> Option<String> {
    let start = if_header.find("opaquelocktoken:")?;
    let rest = &if_header[start..];
    let end = rest.find(['>', ')', ' ', '\t']).unwrap_or(rest.len());
    Some(rest[..end].to_string())
}

fn extract_xml_owner(body: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(body).ok()?;
    for tag in ["D:href>", "href>", "D:owner>", "owner>"] {
        if let Some(pos) = text.find(tag) {
            let after = &text[pos + tag.len()..];
            if let Some(end) = after.find('<') {
                let candidate = after[..end].trim();
                if !candidate.is_empty() && candidate.len() <= 128 {
                    return Some(candidate.to_string());
                }
            }
        }
    }
    None
}

/// XML-escapes text content and attribute values.
pub fn xml_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

/// RFC 3986 percent-encodes a single URI path segment (preserving unreserved ASCII chars
/// and encoding spaces, CJK/UTF-8 bytes, `%`, `#`, `?`, etc. as uppercase `%XX`).
pub fn percent_encode_path_segment(seg: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(seg.len());
    for &b in seg.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

/// Percent-decodes a single URI segment into UTF-8.
pub fn percent_decode_utf8(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = hex_val(bytes[i + 1])?;
            let lo = hex_val(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Breaks a Unix timestamp (seconds) into `(year, month 1..=12, day 1..=31, weekday 0=Sun..6=Sat, hour, min, sec)`.
fn civil_utc_from_unix_secs(secs: u64) -> (i64, u32, u32, usize, u32, u32, u32) {
    let days = (secs / 86_400) as i64;
    let rem = (secs % 86_400) as u32;
    let hour = rem / 3_600;
    let min = (rem % 3_600) / 60;
    let sec = rem % 60;
    // 1970-01-01 was Thursday (4)
    let weekday = ((days + 4).rem_euclid(7)) as usize;

    // Howard Hinnant's civil-from-days algorithm
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    if month <= 2 {
        year += 1;
    }
    (year, month, day, weekday, hour, min, sec)
}

/// Formats `SystemTime` as strict RFC 1123 GMT (`"Thu, 31 Dec 2026 10:15:30 GMT"`).
pub fn format_http_date(time: SystemTime) -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let secs = time
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (y, m, d, wd, hh, mm, ss) = civil_utc_from_unix_secs(secs);
    format!(
        "{}, {:02} {} {:04} {:02}:{:02}:{:02} GMT",
        DAYS[wd],
        d,
        MONTHS[(m as usize).saturating_sub(1).min(11)],
        y,
        hh,
        mm,
        ss
    )
}

/// Formats `SystemTime` as ISO 8601 UTC (`"2026-12-31T10:15:30Z"`).
pub fn format_iso8601_utc(time: SystemTime) -> String {
    let secs = time
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (y, m, d, _, hh, mm, ss) = civil_utc_from_unix_secs(secs);
    format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    fn temp_dav_dir(tag: &str) -> PathBuf {
        let mut rnd = [0u8; 6];
        getrandom::getrandom(&mut rnd).expect("csprng");
        let suffix: String = rnd.iter().map(|b| format!("{b:02x}")).collect();
        let path = std::env::temp_dir().join(format!("tailcable-webdav-{tag}-{suffix}"));
        std::fs::create_dir_all(&path).expect("mkdir");
        path
    }

    async fn spawn_test_webdav(
        root: WebDavExportRoot,
    ) -> (
        std::net::SocketAddr,
        Arc<WebDavLockTable>,
        CancellationToken,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let locks = WebDavLockTable::new();
        let locks_clone = Arc::clone(&locks);
        let cancel = CancellationToken::new();
        let task_cancel = cancel.clone();

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = task_cancel.cancelled() => break,
                    accepted = listener.accept() => {
                        let Ok((stream, _)) = accepted else { break; };
                        let r = root.clone();
                        let l = Arc::clone(&locks_clone);
                        let c = task_cancel.child_token();
                        tokio::spawn(async move {
                            let _ = serve_webdav_stream(r, l, stream, c).await;
                        });
                    }
                }
            }
        });
        (addr, locks, cancel)
    }

    async fn send_raw_http(addr: std::net::SocketAddr, req_bytes: &[u8]) -> (u16, String, Vec<u8>) {
        let mut stream = tokio::net::TcpStream::connect(addr).await.expect("connect");
        stream.write_all(req_bytes).await.expect("write req");
        stream.flush().await.expect("flush");
        read_http_response(&mut stream).await
    }

    async fn read_http_response<S: AsyncRead + Unpin>(stream: &mut S) -> (u16, String, Vec<u8>) {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let header_end = loop {
            let n = stream.read(&mut tmp).await.expect("read resp");
            assert!(n > 0, "EOF before response headers");
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };
        let head_str = String::from_utf8_lossy(&buf[..header_end]).into_owned();
        let status: u16 = head_str
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        let content_len: usize = head_str
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                if k.eq_ignore_ascii_case("content-length") {
                    v.trim().parse().ok()
                } else {
                    None
                }
            })
            .unwrap_or(0);
        let mut body = buf[header_end..].to_vec();
        while body.len() < content_len {
            let n = stream.read(&mut tmp).await.expect("read body");
            assert!(n > 0, "EOF mid response body");
            body.extend_from_slice(&tmp[..n]);
        }
        body.truncate(content_len);
        (status, head_str, body)
    }

    #[test]
    fn http_date_iso8601_and_percent_encoding_helpers() {
        assert_eq!(
            format_http_date(UNIX_EPOCH),
            "Thu, 01 Jan 1970 00:00:00 GMT"
        );
        assert_eq!(format_iso8601_utc(UNIX_EPOCH), "1970-01-01T00:00:00Z");

        // 2024-02-29T12:34:56Z (leap day!) = 1709210096
        let leap = UNIX_EPOCH + Duration::from_secs(1_709_210_096);
        assert_eq!(format_http_date(leap), "Thu, 29 Feb 2024 12:34:56 GMT");
        assert_eq!(format_iso8601_utc(leap), "2024-02-29T12:34:56Z");

        let enc = percent_encode_path_segment("测试 文档 #1.txt");
        assert_eq!(
            percent_decode_utf8(&enc).expect("decode"),
            "测试 文档 #1.txt"
        );
        assert_eq!(xml_escape("a&b<c>\"d'"), "a&amp;b&lt;c&gt;&quot;d&apos;");
    }

    #[tokio::test]
    async fn webdav_single_volume_crud_range_chunked_100_continue_lock_and_utf8() {
        let dir = temp_dav_dir("single");
        let (addr, locks, cancel) = spawn_test_webdav(WebDavExportRoot::SingleVolume {
            name: "Ventoy".into(),
            path: dir.clone(),
        })
        .await;

        // 1. OPTIONS advertises Class 1 + Class 2 (LOCK/UNLOCK) for macOS Finder read-write mount.
        let (st, head, _) = send_raw_http(
            addr,
            b"OPTIONS / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(st, 200);
        assert!(head.contains("DAV: 1, 2"));
        assert!(head.contains("LOCK") && head.contains("UNLOCK"));

        // 2. MKCOL with Chinese / Unicode directory name + PUT with Expect: 100-continue!
        let cn_dir = percent_encode_path_segment("备份目录");
        let cn_file = percent_encode_path_segment("固件 2026.bin");
        let (st, _, _) = send_raw_http(
            addr,
            format!("MKCOL /{cn_dir} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await;
        assert_eq!(st, 201);

        // Expect: 100-continue streaming PUT on a keep-alive socket!
        let mut s = tokio::net::TcpStream::connect(addr).await.expect("conn");
        let payload = b"0123456789ABCDEFhello-usb-storage!";
        let put_head = format!(
            "PUT /{cn_dir}/{cn_file} HTTP/1.1\r\nHost: 127.0.0.1\r\nExpect: 100-continue\r\nContent-Length: {}\r\n\r\n",
            payload.len()
        );
        s.write_all(put_head.as_bytes()).await.expect("write head");
        s.flush().await.expect("flush");

        let mut cont_buf = [0u8; 25];
        s.read_exact(&mut cont_buf)
            .await
            .expect("read 100-continue");
        assert_eq!(&cont_buf, b"HTTP/1.1 100 Continue\r\n\r\n");

        s.write_all(payload).await.expect("write payload");
        s.flush().await.expect("flush");
        let (st, _, _) = read_http_response(&mut s).await;
        assert_eq!(st, 201);

        // 3. Reuse SAME keep-alive connection for GET + Range: bytes=10-15 (206 Partial Content)!
        let range_req = format!(
            "GET /{cn_dir}/{cn_file} HTTP/1.1\r\nHost: 127.0.0.1\r\nRange: bytes=10-15\r\n\r\n"
        );
        s.write_all(range_req.as_bytes())
            .await
            .expect("write range");
        s.flush().await.expect("flush");
        let (st, head, body) = read_http_response(&mut s).await;
        assert_eq!(st, 206);
        assert!(head.contains(&format!("Content-Range: bytes 10-15/{}", payload.len())));
        assert_eq!(&body, b"ABCDEF");

        // 4. Chunked PUT overwriting the same file -> 204 No Content!
        let chunked_req = format!(
            "PUT /{cn_dir}/{cn_file} HTTP/1.1\r\nHost: 127.0.0.1\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n5\r\nHello\r\n7\r\n WebDAV\r\n0\r\n\r\n"
        );
        s.write_all(chunked_req.as_bytes())
            .await
            .expect("write chunked");
        s.flush().await.expect("flush");
        let (st, _, _) = read_http_response(&mut s).await;
        assert_eq!(st, 204);
        drop(s);

        let (st, _, full_body) = send_raw_http(
            addr,
            format!(
                "GET /{cn_dir}/{cn_file} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
            )
            .as_bytes(),
        )
        .await;
        assert_eq!(st, 200);
        assert_eq!(&full_body, b"Hello WebDAV");

        // 5. PROPFIND Depth: 1 verifies UTF-8 href percent-encoding, displayname, and RFC 4331 quota!
        let (st, _, xml_bytes) = send_raw_http(
            addr,
            b"PROPFIND / HTTP/1.1\r\nHost: 127.0.0.1\r\nDepth: 1\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(st, 207);
        let xml = String::from_utf8(xml_bytes).expect("utf8 xml");
        assert!(xml.contains(&format!("/{cn_dir}/")));
        assert!(xml.contains("<D:displayname>备份目录</D:displayname>"));
        assert!(xml.contains("<D:quota-available-bytes>"));
        assert!(xml.contains("<D:quota-used-bytes>"));

        // 6. LOCK -> PROPPATCH -> UNLOCK (macOS webdavfs read-write flow).
        let (st, lock_head, lock_body) = send_raw_http(
            addr,
            format!(
                "LOCK /{cn_dir}/{cn_file} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .as_bytes(),
        )
        .await;
        assert_eq!(st, 200);
        let token = lock_head
            .lines()
            .find_map(|l| l.strip_prefix("Lock-Token:"))
            .expect("Lock-Token header")
            .trim()
            .to_string();
        assert!(token.starts_with("<opaquelocktoken:"));
        assert!(String::from_utf8_lossy(&lock_body).contains("opaquelocktoken:"));
        assert_eq!(locks.active_count(), 1);

        let (st, _, _) = send_raw_http(
            addr,
            format!(
                "PROPPATCH /{cn_dir}/{cn_file} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .as_bytes(),
        )
        .await;
        assert_eq!(st, 207);

        let (st, _, _) = send_raw_http(
            addr,
            format!(
                "UNLOCK /{cn_dir}/{cn_file} HTTP/1.1\r\nHost: 127.0.0.1\r\nLock-Token: {token}\r\nConnection: close\r\n\r\n"
            )
            .as_bytes(),
        )
        .await;
        assert_eq!(st, 204);
        assert_eq!(locks.active_count(), 0);

        // 7. COPY, Overwrite: F -> 412, MOVE, and DELETE (+ refuse deleting root / -> 403).
        let (st, _, _) = send_raw_http(
            addr,
            format!(
                "COPY /{cn_dir}/{cn_file} HTTP/1.1\r\nHost: 127.0.0.1\r\nDestination: http://127.0.0.1:18555/{cn_dir}/copy.bin\r\nConnection: close\r\n\r\n"
            )
            .as_bytes(),
        )
        .await;
        assert_eq!(st, 201);

        let (st, _, _) = send_raw_http(
            addr,
            format!(
                "COPY /{cn_dir}/{cn_file} HTTP/1.1\r\nHost: 127.0.0.1\r\nDestination: /{cn_dir}/copy.bin\r\nOverwrite: F\r\nConnection: close\r\n\r\n"
            )
            .as_bytes(),
        )
        .await;
        assert_eq!(st, 412);

        let (st, _, _) = send_raw_http(
            addr,
            format!(
                "MOVE /{cn_dir}/copy.bin HTTP/1.1\r\nHost: 127.0.0.1\r\nDestination: http://127.0.0.1:18555/moved.bin\r\nConnection: close\r\n\r\n"
            )
            .as_bytes(),
        )
        .await;
        assert_eq!(st, 201);
        assert!(dir.join("moved.bin").exists());

        let (st, _, _) = send_raw_http(
            addr,
            b"DELETE / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(st, 403);

        let (st, _, _) = send_raw_http(
            addr,
            b"DELETE /moved.bin HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(st, 204);
        assert!(!dir.join("moved.bin").exists());

        cancel.cancel();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn webdav_multivolume_and_security_traversal_and_symlink_escape() {
        let base = temp_dav_dir("multi-sec");
        let vol_a = base.join("vol_a");
        let vol_b = base.join("vol_b");
        let outside = base.join("outside_secret.txt");
        std::fs::create_dir_all(&vol_a).expect("mkdir a");
        std::fs::create_dir_all(&vol_b).expect("mkdir b");
        std::fs::write(&outside, b"TOP-SECRET").expect("write outside");
        std::fs::write(vol_a.join("readme.txt"), b"from-ventoy").expect("write a");

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, vol_a.join("escape_link.txt"))
                .expect("create escaping symlink");
        }

        let (addr, _locks, cancel) = spawn_test_webdav(WebDavExportRoot::MultiVolume {
            label: "USB-Drive".into(),
            volumes: vec![
                WebDavVolume {
                    volume_name: "Ventoy".into(),
                    mount_path: vol_a.clone(),
                },
                WebDavVolume {
                    volume_name: "VTOYEFI".into(),
                    mount_path: vol_b.clone(),
                },
            ],
        })
        .await;

        // 1. Virtual root lists both partitions and refuses writes/deletes.
        let (st, _, xml_bytes) = send_raw_http(
            addr,
            b"PROPFIND / HTTP/1.1\r\nHost: 127.0.0.1\r\nDepth: 1\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(st, 207);
        let xml = String::from_utf8(xml_bytes).expect("xml");
        assert!(xml.contains("/Ventoy/"));
        assert!(xml.contains("/VTOYEFI/"));

        let (st, _, _) = send_raw_http(
            addr,
            b"PUT /rootfile.txt HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 2\r\nConnection: close\r\n\r\nhi",
        )
        .await;
        assert_eq!(st, 404); // "rootfile.txt" is not a mounted partition name

        let (st, _, _) = send_raw_http(
            addr,
            b"DELETE /Ventoy HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(st, 403);

        // 2. Inside partition is read/write; traversal `..` and `%2e%2e` and NUL are strictly rejected.
        for bad_path in [
            "/Ventoy/../outside_secret.txt",
            "/Ventoy/%2e%2e/outside_secret.txt",
            "/Ventoy/foo%00bar.txt",
            "/Ventoy/sub%2f..%2foutside_secret.txt",
        ] {
            let (st, _, _) = send_raw_http(
                addr,
                format!("GET {bad_path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
                    .as_bytes(),
            )
            .await;
            assert_eq!(st, 403, "expected 403 Forbidden for {bad_path}, got {st}");
        }

        // 3. Symlink escaping outside `vol_a` is rejected on GET and hidden from PROPFIND Depth: 1!
        #[cfg(unix)]
        {
            let (st, _, _) = send_raw_http(
                addr,
                b"GET /Ventoy/escape_link.txt HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
            )
            .await;
            assert_eq!(st, 403);

            let (st, _, listing) = send_raw_http(
                addr,
                b"PROPFIND /Ventoy/ HTTP/1.1\r\nHost: 127.0.0.1\r\nDepth: 1\r\nConnection: close\r\n\r\n",
            )
            .await;
            assert_eq!(st, 207);
            let listing_str = String::from_utf8(listing).expect("listing utf8");
            assert!(listing_str.contains("readme.txt"));
            assert!(!listing_str.contains("escape_link.txt"));
        }

        // 4. Legitimate write to second partition works!
        let (st, _, _) = send_raw_http(
            addr,
            b"PUT /VTOYEFI/grub.cfg HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 4\r\nConnection: close\r\n\r\nboot",
        )
        .await;
        assert_eq!(st, 201);
        assert_eq!(
            std::fs::read(vol_b.join("grub.cfg")).expect("read"),
            b"boot"
        );

        cancel.cancel();
        let _ = std::fs::remove_dir_all(&base);
    }
}
