// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! In-place FS backend for the remote-session daemon (SSH-Remote-Sessions M9).
//!
//! This is the **default** server backend (spec §1.1). Where the agentharborfs
//! backend serves the handle-based [`FsRequest`] union against an in-memory
//! [`agentharborfs_daemon::AgentHarborFsDaemon`] / `FsCore` overlay, the in-place backend
//! serves the *same* verbs by performing **real filesystem syscalls** on the
//! remote's real filesystem, with every path resolved (and confined) under a
//! `--workdir` root.
//!
//! The client side is unchanged: the agent runs locally with the FD-less
//! remote interpose shim (`AGENTHARBORFS_INTERPOSE_REMOTE=1`), and forwards
//! `FsRequest::{Open,Create,Read,Write,Close,GetAttr,Mkdir,Unlink,ReadDir,
//! Truncate}` to this daemon. Because both the agent's forwarded ops AND the
//! remotely-executed commands (which run directly on the real FS — no loopback
//! shim, see [`crate::command_exec`]) hit the same real filesystem, consistency
//! is automatic and no workspace population is required.
//!
//! ## Handle table
//!
//! [`FsRequest::{Open,Create}`] return an opaque `u64` handle (NOT an OS fd —
//! SCM_RIGHTS cannot survive an SSH stream-forward). This backend keeps a
//! per-connection [`InPlaceHandles`] table mapping each handle to an open
//! [`std::fs::File`]. `Read`/`Write`/`Truncate` look the handle up;
//! `Close`/disconnect drop it. Positional read/write (`pread`/`pwrite`) reuse
//! `FileExt::{read_at,write_at}` so an offset never disturbs another op's
//! cursor — matching the FD-less M2 semantics.
//!
//! ## Path confinement
//!
//! Every path argument is resolved under `workdir` and rejected if it escapes
//! (via `..` or an absolute path that climbs out, or — for existing
//! components — a symlink that points outside). See [`resolve_under_workdir`].
//! Confinement is on by default and can be disabled with the daemon's
//! `--unconfined` flag (used only for trusted callers).

use std::collections::HashMap;
use std::fs::File;
// `Write` is used by `handle_inplace_fs_request` on both platforms
// (it calls `File::flush()`). `Read` is only used by the unix serve-loop.
#[cfg(unix)]
use std::io::Read as _;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

#[cfg(unix)]
use std::os::unix::fs::FileExt;
#[cfg(unix)]
use std::os::unix::net::UnixStream;

use agentharborfs_proto::messages::{FsDirEntry, FsRequest, FsResponse};
// `Request` and `Response` are only used from the unix-side serve loop.
#[cfg(unix)]
use agentharborfs_proto::messages::{Request, Response};

const COMPONENT: &str = "ah-remote-session-daemon::inplace";

/// `EINVAL` as a u32, portable across unix / non-unix errno tables.
fn einval() -> u32 {
    #[cfg(unix)]
    {
        libc::EINVAL as u32
    }
    #[cfg(not(unix))]
    {
        22
    }
}

/// `EACCES` as a u32.
fn eacces() -> u32 {
    #[cfg(unix)]
    {
        libc::EACCES as u32
    }
    #[cfg(not(unix))]
    {
        13
    }
}

/// `EBADF` as a u32.
fn ebadf() -> u32 {
    #[cfg(unix)]
    {
        libc::EBADF as u32
    }
    #[cfg(not(unix))]
    {
        9
    }
}

/// `EIO` as a u32 — fallback for an `io::Error` with no `raw_os_error`.
fn eio() -> u32 {
    #[cfg(unix)]
    {
        libc::EIO as u32
    }
    #[cfg(not(unix))]
    {
        5
    }
}

/// Map a [`std::io::Error`] to a POSIX errno, preferring its real OS errno when
/// present (faithful propagation; matches a local kernel syscall) and falling
/// back to `EIO` only when the error carries none.
fn io_errno(e: &std::io::Error) -> u32 {
    match e.raw_os_error() {
        Some(code) => code as u32,
        None => eio(),
    }
}

/// A path-confinement rejection (the resolved path escaped `--workdir`).
#[derive(Debug)]
pub struct ConfinementError {
    /// The errno to report to the client (always `EACCES`).
    pub errno: u32,
    /// Human-readable detail.
    pub message: String,
}

/// Resolve a client-supplied path under `workdir`, rejecting any path that
/// escapes the root.
///
/// The client sends *absolute-looking* paths (the agent's view of the remote
/// filesystem). We treat the path as relative to `workdir`: a leading `/` is
/// stripped so `/foo` becomes `<workdir>/foo`, and `..` components are
/// resolved *lexically* and refused the moment they would climb above the root.
/// Additionally, for the portion of the path that already exists, we resolve
/// symlinks (`canonicalize` of the deepest existing ancestor) and re-check that
/// the real location is still inside the canonicalized `workdir` — so a symlink
/// planted inside the workdir that points outside it is also rejected.
///
/// When `confine` is false the path is resolved under `workdir` but escapes are
/// permitted (the lexical climb-out check is skipped). Symlinks are still
/// followed by the eventual syscall, as on any normal filesystem.
pub fn resolve_under_workdir(
    workdir: &Path,
    raw: &Path,
    confine: bool,
) -> Result<PathBuf, ConfinementError> {
    // Reduce the request path to a sequence of *normal* components, resolving
    // `.`/`..` lexically. A `..` that would pop above the root is an escape.
    let mut rel: Vec<std::ffi::OsString> = Vec::new();
    for comp in raw.components() {
        match comp {
            Component::Prefix(_) | Component::RootDir => {
                // Absolute path from the client: re-root it at workdir.
                rel.clear();
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if rel.pop().is_none() && confine {
                    return Err(ConfinementError {
                        errno: eacces(),
                        message: format!(
                            "path {} escapes workdir {} via ..",
                            raw.display(),
                            workdir.display()
                        ),
                    });
                }
                if !confine {
                    // Allow the climb-out lexically by recording it.
                    rel.push(std::ffi::OsString::from(".."));
                }
            }
            Component::Normal(part) => rel.push(part.to_os_string()),
        }
    }

    let mut resolved = workdir.to_path_buf();
    for part in &rel {
        resolved.push(part);
    }

    if !confine {
        return Ok(resolved);
    }

    // Symlink-escape check: canonicalize the deepest existing ancestor of the
    // resolved path and confirm it still lives inside the canonical workdir.
    // (A not-yet-existing leaf cannot be a symlink, so resolving its ancestor
    // is sufficient and avoids ENOENT on canonicalize of the full path.)
    let canon_root = workdir.canonicalize().map_err(|e| ConfinementError {
        errno: io_errno(&e),
        message: format!("workdir {} is not resolvable: {}", workdir.display(), e),
    })?;

    let mut existing = resolved.clone();
    loop {
        match existing.canonicalize() {
            Ok(real) => {
                if !real.starts_with(&canon_root) {
                    return Err(ConfinementError {
                        errno: eacces(),
                        message: format!(
                            "path {} resolves outside workdir {} (symlink escape)",
                            raw.display(),
                            workdir.display()
                        ),
                    });
                }
                break;
            }
            Err(_) => {
                // Strip the leaf and retry on the parent; stop at the root.
                if !existing.pop() || existing.as_os_str().is_empty() {
                    break;
                }
            }
        }
    }

    Ok(resolved)
}

/// Per-connection open-handle table: opaque `u64` handle → open [`File`].
///
/// Handles are minted from a process-global monotonic counter so two
/// connections never observe the same id (the in-place backend never shares a
/// handle across connections; a disconnect drops every handle this connection
/// opened).
#[derive(Default)]
pub struct InPlaceHandles {
    map: HashMap<u64, File>,
}

static NEXT_HANDLE: AtomicU64 = AtomicU64::new(1);

impl InPlaceHandles {
    /// A fresh, empty handle table.
    pub fn new() -> Self {
        Self::default()
    }

    fn insert(&mut self, file: File) -> u64 {
        let id = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed);
        self.map.insert(id, file);
        id
    }

    fn get(&self, id: u64) -> Option<&File> {
        self.map.get(&id)
    }

    fn remove(&mut self, id: u64) -> Option<File> {
        self.map.remove(&id)
    }

    /// Number of currently-open handles (used by disconnect cleanup + tests).
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// Whether the table is empty.
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

/// Immutable configuration for an in-place backend instance.
#[derive(Clone, Debug)]
pub struct InPlaceConfig {
    /// Root directory every request path is resolved under.
    pub workdir: PathBuf,
    /// Whether to confine resolution under `workdir` (reject escapes).
    pub confine: bool,
}

/// Serve a single [`FsRequest`] against the real filesystem, rooted (and
/// confined) under `config.workdir`, mutating the per-connection `handles`
/// table. Returns the [`FsResponse`] to send back to the client.
///
/// This mirrors the verb set of `agentharborfs_daemon::handle_fs_request` (the M2
/// `FsCore` path) one-for-one, but every operation is a real syscall via
/// `std::fs` / `FileExt`, and errno is propagated from the OS.
pub fn handle_inplace_fs_request(
    config: &InPlaceConfig,
    request: FsRequest,
    handles: &mut InPlaceHandles,
) -> FsResponse {
    // Decode a UTF-8 path or return EINVAL.
    fn decode_path(bytes: &[u8]) -> Result<PathBuf, FsResponse> {
        match std::str::from_utf8(bytes) {
            Ok(s) => Ok(PathBuf::from(s)),
            Err(_) => Err(FsResponse::error(
                "invalid UTF-8 in path".to_string(),
                Some(einval()),
            )),
        }
    }

    // Resolve + confine a decoded path.
    let resolve = |raw: &Path| -> Result<PathBuf, FsResponse> {
        resolve_under_workdir(&config.workdir, raw, config.confine).map_err(|e| {
            tracing::warn!(
                component = COMPONENT,
                error = %e.message,
                "rejecting path that escapes workdir"
            );
            FsResponse::error(e.message, Some(e.errno))
        })
    };

    match request {
        FsRequest::Open(req) => {
            let raw = match decode_path(&req.path) {
                Ok(p) => p,
                Err(resp) => return resp,
            };
            let path = match resolve(&raw) {
                Ok(p) => p,
                Err(resp) => return resp,
            };
            let mut opts = std::fs::OpenOptions::new();
            opts.read(req.read).write(req.write);
            // O_TRUNC: honour the shim's truncate intent on an existing file,
            // matching `open(O_WRONLY|O_TRUNC)` (SSH-Remote-Sessions M2 Gap A).
            if req.truncate {
                opts.truncate(true);
            }
            match opts.open(&path) {
                Ok(file) => FsResponse::handle(handles.insert(file)),
                Err(e) => FsResponse::error(format!("open failed: {e}"), Some(io_errno(&e))),
            }
        }
        FsRequest::Create(req) => {
            let raw = match decode_path(&req.path) {
                Ok(p) => p,
                Err(resp) => return resp,
            };
            let path = match resolve(&raw) {
                Ok(p) => p,
                Err(resp) => return resp,
            };
            // create+truncate, matching the FsCore Create semantics.
            match std::fs::OpenOptions::new()
                .read(req.read)
                .write(req.write)
                .create(true)
                .truncate(true)
                .open(&path)
            {
                Ok(file) => FsResponse::handle(handles.insert(file)),
                Err(e) => FsResponse::error(format!("create failed: {e}"), Some(io_errno(&e))),
            }
        }
        FsRequest::Read(req) => match handles.get(req.handle) {
            None => FsResponse::error("read: bad handle".to_string(), Some(ebadf())),
            Some(file) => {
                let mut buf = vec![0u8; req.len];
                match read_at(file, &mut buf, req.offset) {
                    Ok(n) => {
                        buf.truncate(n);
                        FsResponse::data(buf)
                    }
                    Err(e) => FsResponse::error(format!("read failed: {e}"), Some(io_errno(&e))),
                }
            }
        },
        FsRequest::Write(req) => match handles.get(req.handle) {
            None => FsResponse::error("write: bad handle".to_string(), Some(ebadf())),
            Some(file) => match write_at(file, &req.data, req.offset) {
                Ok(n) => FsResponse::written(n),
                Err(e) => FsResponse::error(format!("write failed: {e}"), Some(io_errno(&e))),
            },
        },
        FsRequest::Close(req) => match handles.remove(req.handle) {
            Some(file) => {
                // Flush + drop the file; surface a flush error as the close errno.
                let mut file = file;
                match file.flush() {
                    Ok(()) => FsResponse::ok(),
                    Err(e) => FsResponse::error(format!("close failed: {e}"), Some(io_errno(&e))),
                }
            }
            None => FsResponse::error("close: bad handle".to_string(), Some(ebadf())),
        },
        FsRequest::GetAttr(req) => {
            let raw = match decode_path(&req.path) {
                Ok(p) => p,
                Err(resp) => return resp,
            };
            let path = match resolve(&raw) {
                Ok(p) => p,
                Err(resp) => return resp,
            };
            // symlink_metadata so a symlink reports as a symlink (matches the
            // FsCore is_symlink semantics) rather than following it.
            match std::fs::symlink_metadata(&path) {
                Ok(meta) => {
                    let ft = meta.file_type();
                    FsResponse::attrs(meta.len(), ft.is_dir(), ft.is_symlink())
                }
                Err(e) => FsResponse::error(format!("getattr failed: {e}"), Some(io_errno(&e))),
            }
        }
        FsRequest::Mkdir(req) => {
            let raw = match decode_path(&req.path) {
                Ok(p) => p,
                Err(resp) => return resp,
            };
            let path = match resolve(&raw) {
                Ok(p) => p,
                Err(resp) => return resp,
            };
            match std::fs::create_dir(&path) {
                Ok(()) => FsResponse::ok(),
                Err(e) => FsResponse::error(format!("mkdir failed: {e}"), Some(io_errno(&e))),
            }
        }
        FsRequest::Unlink(req) => {
            let raw = match decode_path(&req.path) {
                Ok(p) => p,
                Err(resp) => return resp,
            };
            let path = match resolve(&raw) {
                Ok(p) => p,
                Err(resp) => return resp,
            };
            match std::fs::remove_file(&path) {
                Ok(()) => FsResponse::ok(),
                Err(e) => FsResponse::error(format!("unlink failed: {e}"), Some(io_errno(&e))),
            }
        }
        FsRequest::ReadDir(req) => {
            let raw = match decode_path(&req.path) {
                Ok(p) => p,
                Err(resp) => return resp,
            };
            let path = match resolve(&raw) {
                Ok(p) => p,
                Err(resp) => return resp,
            };
            match std::fs::read_dir(&path) {
                Ok(iter) => {
                    let mut entries = Vec::new();
                    for ent in iter {
                        let ent = match ent {
                            Ok(e) => e,
                            Err(e) => {
                                return FsResponse::error(
                                    format!("readdir failed: {e}"),
                                    Some(io_errno(&e)),
                                );
                            }
                        };
                        let name = ent.file_name().to_string_lossy().into_owned().into_bytes();
                        // symlink_metadata: do not follow, so a symlink entry is
                        // reported as such (and a dangling symlink still lists).
                        let (is_dir, is_symlink, len) = match ent.path().symlink_metadata() {
                            Ok(m) => (m.is_dir(), m.file_type().is_symlink(), m.len()),
                            Err(_) => (false, false, 0),
                        };
                        entries.push(FsDirEntry {
                            name,
                            is_dir,
                            is_symlink,
                            len,
                        });
                    }
                    FsResponse::entries(entries)
                }
                Err(e) => FsResponse::error(format!("readdir failed: {e}"), Some(io_errno(&e))),
            }
        }
        FsRequest::Truncate(req) => match handles.get(req.handle) {
            None => FsResponse::error("ftruncate: bad handle".to_string(), Some(ebadf())),
            Some(file) => match file.set_len(req.length) {
                Ok(()) => FsResponse::ok(),
                Err(e) => FsResponse::error(format!("ftruncate failed: {e}"), Some(io_errno(&e))),
            },
        },
    }
}

/// Positional read (`pread`) that does not disturb the file cursor.
#[cfg(unix)]
fn read_at(file: &File, buf: &mut [u8], offset: u64) -> std::io::Result<usize> {
    file.read_at(buf, offset)
}

/// Positional write (`pwrite`) that does not disturb the file cursor.
#[cfg(unix)]
fn write_at(file: &File, buf: &[u8], offset: u64) -> std::io::Result<usize> {
    file.write_at(buf, offset)
}

#[cfg(not(unix))]
fn read_at(file: &File, buf: &mut [u8], offset: u64) -> std::io::Result<usize> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = file.try_clone()?;
    file.seek(SeekFrom::Start(offset))?;
    file.read(buf)
}

#[cfg(not(unix))]
fn write_at(file: &File, buf: &[u8], offset: u64) -> std::io::Result<usize> {
    use std::io::{Seek, SeekFrom, Write};
    let mut file = file.try_clone()?;
    file.seek(SeekFrom::Start(offset))?;
    file.write(buf)
}

/// The pluggable FS backend the remote-session daemon serves over the FS
/// listener (SSH-Remote-Sessions §1.1). `InPlace` is the default; `AgentHarborFs`
/// keeps the M2/M3 overlay path available behind `--mode agentharborfs`.
#[derive(Clone)]
pub enum FsBackend {
    /// In-place: real syscalls on real paths, rooted at `workdir` (the default).
    InPlace(Arc<InPlaceConfig>),
    /// AgentHarborFs overlay: the embedded `FsCore` (opt-in `--mode agentharborfs`).
    AgentHarborFs(Arc<Mutex<agentharborfs_daemon::AgentHarborFsDaemon>>),
}

impl std::fmt::Debug for FsBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FsBackend::InPlace(cfg) => f.debug_tuple("InPlace").field(&cfg.workdir).finish(),
            FsBackend::AgentHarborFs(_) => f.write_str("AgentHarborFs(..)"),
        }
    }
}

/// Serve a single FS-listener connection in **in-place mode**.
///
/// This is the in-place counterpart of
/// `agentharborfs_daemon::handle_client_connection_with_options` (the agentharborfs path).
/// It performs the same FD-less remote handshake negotiation — it requires the
/// client to advertise the `remote` capability and replies with the
/// remote/fdless/command-exec ack — then loops serving length-prefixed
/// [`Request`] messages. Only [`Request::Fs`] is meaningful in in-place mode
/// (the FD-less remote shim sends nothing else over the FS socket); any other
/// request type gets a typed `EINVAL` error rather than tearing the connection
/// down. On disconnect every handle this connection opened is dropped, so no
/// open file leaks into the long-lived daemon.
#[cfg(unix)]
pub fn serve_inplace_fs_connection(mut stream: UnixStream, config: Arc<InPlaceConfig>) {
    use agentharborfs_daemon::handshake::{
        HandshakeMessage, REMOTE_HANDSHAKE_REJECTION, handshake_advertises_remote,
        remote_handshake_ack,
    };

    // --- Handshake phase: read a length-prefixed HandshakeMessage. ---
    let handshake = match read_framed(&mut stream) {
        Some(buf) => match agentharborfs_daemon::decode_ssz_message::<HandshakeMessage>(&buf) {
            Ok(HandshakeMessage::Handshake(data)) => data,
            _ => return,
        },
        None => return,
    };

    // FD-less remote protocol only: refuse a non-remote client (matches the
    // agentharborfs path so a misconfigured shim gets a clear typed rejection).
    if !handshake_advertises_remote(&handshake) {
        tracing::warn!(
            component = COMPONENT,
            "rejecting non-remote handshake on in-place FS socket"
        );
        let _ = stream.write_all(REMOTE_HANDSHAKE_REJECTION.as_bytes());
        let _ = stream.flush();
        return;
    }
    if stream.write_all(remote_handshake_ack().as_bytes()).is_err() || stream.flush().is_err() {
        return;
    }

    // --- Request dispatch loop. ---
    let mut handles = InPlaceHandles::new();
    while let Some(buf) = read_framed(&mut stream) {
        let request = match agentharborfs_daemon::decode_ssz_message::<Request>(&buf) {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(component = COMPONENT, error = ?e, "failed to decode request");
                break;
            }
        };
        let response = match request {
            Request::Fs((_version, fs_req)) => {
                Response::fs(handle_inplace_fs_request(&config, fs_req, &mut handles))
            }
            other => {
                tracing::warn!(
                    component = COMPONENT,
                    "in-place backend received non-Fs request {:?}; replying EINVAL",
                    std::mem::discriminant(&other)
                );
                Response::fs(FsResponse::error(
                    "in-place backend only serves FsRequest verbs".to_string(),
                    Some(einval()),
                ))
            }
        };
        if !write_response(&mut stream, &response) {
            break;
        }
    }
    // Disconnect: drop every handle this connection opened.
    tracing::debug!(
        component = COMPONENT,
        open_handles = handles.len(),
        "in-place FS connection closed; dropping handles"
    );
}

/// Read one length-prefixed (`u32` LE) message body from the stream. Returns
/// `None` on EOF or any read error.
#[cfg(unix)]
fn read_framed(stream: &mut UnixStream) -> Option<Vec<u8>> {
    let mut len_buf = [0u8; 4];
    if stream.read_exact(&mut len_buf).is_err() {
        return None;
    }
    let len = u32::from_le_bytes(len_buf) as usize;
    let mut buf = vec![0u8; len];
    if stream.read_exact(&mut buf).is_err() {
        return None;
    }
    Some(buf)
}

/// Encode and write a length-prefixed [`Response`] in a single `write_all` (so
/// a reader using one `recvmsg` sees the whole frame), matching the agentharborfs
/// path's `send_response` framing. Returns `false` on a write error.
#[cfg(unix)]
fn write_response(stream: &mut UnixStream, response: &Response) -> bool {
    let encoded = agentharborfs_daemon::encode_ssz_message(response);
    let len_bytes = (encoded.len() as u32).to_le_bytes();
    let mut buf = Vec::with_capacity(4 + encoded.len());
    buf.extend_from_slice(&len_bytes);
    buf.extend_from_slice(&encoded);
    stream.write_all(&buf).is_ok() && stream.flush().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_reroots_absolute_under_workdir() {
        let wd = tempfile::tempdir().unwrap();
        let got = resolve_under_workdir(wd.path(), Path::new("/a/b/c"), true).unwrap();
        assert_eq!(got, wd.path().join("a").join("b").join("c"));
    }

    #[test]
    fn resolve_rejects_parent_escape_when_confined() {
        let wd = tempfile::tempdir().unwrap();
        let err = resolve_under_workdir(wd.path(), Path::new("/../../etc/passwd"), true)
            .expect_err("must reject .. escape");
        assert_eq!(err.errno, eacces());
    }

    #[test]
    fn resolve_allows_escape_when_unconfined() {
        let wd = tempfile::tempdir().unwrap();
        let got = resolve_under_workdir(wd.path(), Path::new("/../x"), false).unwrap();
        // Lexically climbs out: <workdir>/../x
        assert!(got.ends_with("x"));
    }

    // Creating a symlink is what makes this test meaningful — otherwise there
    // is no escape to reject. On Windows, `std::os::windows::fs::symlink_dir`
    // requires SeCreateSymbolicLinkPrivilege (Developer Mode or admin), which
    // is not granted to the default nextest runner. Without the symlink the
    // resolver just reroots `/link/secret` under the workdir and returns
    // success — a real answer for the input, but not the case the test is
    // written to cover. Gate to unix where the symlink can always be planted.
    #[cfg(unix)]
    #[test]
    fn resolve_rejects_symlink_escape() {
        let wd = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        // workdir/link -> outside (a symlink planted inside the workdir).
        std::os::unix::fs::symlink(outside.path(), wd.path().join("link")).unwrap();
        let err = resolve_under_workdir(wd.path(), Path::new("/link/secret"), true)
            .expect_err("symlink escape must be rejected");
        assert_eq!(err.errno, eacces());
    }
}
