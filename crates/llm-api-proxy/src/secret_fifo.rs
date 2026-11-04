// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A secret handed from `ah` to an `llm-api-proxy` it starts, through a
//! pre-filled named pipe (Unix).
//!
//! Two secrets travel this way: the device token and shim key of a
//! remote-proxy launch ([`crate::remote::relay::create_credential_fifo`],
//! `specs/Remote-LLM-Proxy-Launch.md` § Client side, decision Q6) and the
//! local proxy's device CA key, which only `ah` reads from the Keychain
//! (decision Q108, `specs/Remote-LLM-Proxy-Trust.md` § Keychain access after
//! an upgrade). An argument or an environment variable would be readable by
//! every process of the same user (`/proc/<pid>/cmdline`,
//! `/proc/<pid>/environ`), the agent included.
//!
//! Why a pre-filled FIFO and not an inherited descriptor: the Linux sandbox
//! marks every descriptor above stderr close-on-exec before it starts the
//! proxy (`sandbox-core`'s `mark_inherited_fds_cloexec`), and the macOS
//! sandbox launcher applies its profile to the launcher and `exec`s, so no
//! single descriptor-passing scheme survives every substrate. A pipe's
//! contents exist only in the kernel's pipe buffer, never on disk.
//!
//! The writer ([`create`]) makes a fresh `0700` directory in the launch's
//! output directory, which every launch substrate makes visible to the
//! proxy at the same path, and the FIFO (`0600`) inside, so no other user
//! can reach it. The reader ([`read`]) checks both, opens the FIFO without
//! following links, unlinks it at once and drains it before the agent
//! starts, so the agent can neither open nor read it. Another process of
//! the same user could open it by name in the moment between the two; that
//! is the same user, whose processes the threat model treats as able to
//! drive `ah` itself (`specs/Credential-Threat-Model.md` T4b).

#[cfg(unix)]
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::time::Duration;

/// What the bytes read from a secret pipe so far amount to.
#[derive(Debug)]
pub enum Frame<T> {
    /// Not complete yet, and within the size limit: read more.
    Incomplete,
    /// The payload, parsed.
    Complete(T),
    /// More than the size limit without being complete.
    TooLarge,
}

/// The writer's half: a FIFO in a fresh private directory under `parent`
/// (named `<dir_prefix><uuid>/<file_name>`), already holding `payload`.
/// Returns the FIFO's path, for the reader's command line.
///
/// The payload stays in the pipe buffer only while some descriptor of the
/// pipe is open, so this function opens the FIFO read-write itself, writes
/// the payload, and **keeps that descriptor open for the rest of this
/// process's life** (it is deliberately leaked). On macOS the descriptor is
/// left inheritable, because the sandbox launcher `exec`s into the proxy and
/// a close-on-exec descriptor would take the payload with it; the proxy
/// drains the pipe before it starts the agent, so an agent that inherits the
/// descriptor finds the pipe empty and its name unlinked. Elsewhere it is
/// close-on-exec, so nothing this process spawns inherits it.
///
/// `payload` must stay below the pipe buffer (POSIX guarantees `PIPE_BUF` >=
/// 512 bytes written atomically; Linux and macOS buffer at least 16 KiB), or
/// the write would block with nobody reading: a payload over 8 KiB is
/// refused.
#[cfg(unix)]
pub fn create(
    parent: &Path,
    dir_prefix: &str,
    file_name: &str,
    payload: &[u8],
) -> std::io::Result<PathBuf> {
    use std::ffi::CString;
    use std::io::Write as _;
    use std::os::fd::{FromRawFd as _, IntoRawFd as _};
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::DirBuilderExt as _;

    if payload.len() > MAX_PAYLOAD_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("a secret pipe payload is limited to {MAX_PAYLOAD_BYTES} bytes"),
        ));
    }
    std::fs::create_dir_all(parent)?;
    let dir = parent.join(format!("{dir_prefix}{}", uuid::Uuid::new_v4().simple()));
    std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
    let fifo = dir.join(file_name);
    let c_path = CString::new(fifo.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "NUL in path"))?;
    // SAFETY: `mkfifo` reads a NUL-terminated path.
    if unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut flags = libc::O_RDWR | libc::O_NOFOLLOW;
    if !cfg!(target_os = "macos") {
        flags |= libc::O_CLOEXEC;
    }
    // SAFETY: `open` reads a NUL-terminated path; O_RDWR on a FIFO never
    // blocks (it is its own reader and writer).
    let raw = unsafe { libc::open(c_path.as_ptr(), flags) };
    if raw < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `raw` was just opened and is owned here.
    let mut holder = unsafe { std::fs::File::from_raw_fd(raw) };
    holder.write_all(payload)?;
    // Kept open for this process's lifetime (see above).
    let _ = holder.into_raw_fd();
    Ok(fifo)
}

/// The largest payload [`create`] writes.
pub const MAX_PAYLOAD_BYTES: usize = 8192;

/// The reader's half: read the FIFO at `path` that [`create`] made, then
/// unlink it and its directory, and return what `frame` makes of the
/// payload. `what` names the secret in the errors ("credential", "device CA
/// key").
///
/// The FIFO must be a FIFO (not a symlink) owned by this user with no group
/// or other permission bits, in a directory owned by this user with none
/// either; it is opened without following links and must be the same file
/// after opening. Its name is unlinked as soon as it is open, so nothing
/// started afterwards — the agent included — can open it. A pipe that does
/// not complete a frame within `timeout`, or ends before one, is an error.
/// The error is the detail only; the caller names the path.
#[cfg(unix)]
pub async fn read<T>(
    path: &Path,
    what: &str,
    timeout: Duration,
    mut frame: impl FnMut(&[u8]) -> Frame<T>,
) -> Result<T, String> {
    use std::ffi::CString;
    use std::io::Read as _;
    use std::os::fd::FromRawFd as _;
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};

    // SAFETY: `geteuid` has no preconditions.
    let euid = unsafe { libc::geteuid() };
    let meta = std::fs::symlink_metadata(path).map_err(|error| error.to_string())?;
    if !meta.file_type().is_fifo() {
        return Err("not a FIFO".to_string());
    }
    if meta.uid() != euid || meta.mode() & 0o077 != 0 {
        return Err("must be owned by this user with no group or other access".to_string());
    }
    let dir = path.parent().ok_or_else(|| "has no parent directory".to_string())?;
    let dir_meta = std::fs::symlink_metadata(dir).map_err(|error| error.to_string())?;
    if !dir_meta.is_dir() || dir_meta.uid() != euid || dir_meta.mode() & 0o077 != 0 {
        return Err(
            "its directory must be owned by this user with no group or other access".to_string(),
        );
    }
    let c_path =
        CString::new(path.as_os_str().as_bytes()).map_err(|_| "NUL in path".to_string())?;
    // SAFETY: `open` reads a NUL-terminated path. O_NONBLOCK keeps the open
    // from waiting for a writer.
    let raw = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if raw < 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    // SAFETY: `raw` was just opened and is owned here.
    let mut fifo = unsafe { std::fs::File::from_raw_fd(raw) };
    let opened = fifo.metadata().map_err(|error| error.to_string())?;
    if opened.dev() != meta.dev() || opened.ino() != meta.ino() {
        return Err("was replaced while it was opened".to_string());
    }
    // Unlink at once: from here on nothing can open it by name.
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_dir(dir);

    let deadline = tokio::time::Instant::now() + timeout;
    let mut payload = zeroize::Zeroizing::new(Vec::new());
    let mut chunk = zeroize::Zeroizing::new([0_u8; 512]);
    loop {
        match frame(&payload) {
            Frame::Complete(value) => return Ok(value),
            Frame::TooLarge => return Err("the payload is too large".to_string()),
            Frame::Incomplete => {}
        }
        match fifo.read(&mut chunk[..]) {
            Ok(0) => return Err(format!("the pipe ended before the {what} was complete")),
            Ok(read) => payload.extend_from_slice(&chunk[..read]),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if tokio::time::Instant::now() >= deadline {
                    return Err(format!(
                        "no {what} arrived within {} seconds",
                        timeout.as_secs()
                    ));
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error.to_string()),
        }
    }
}

/// Frame a payload as its first line, at most `max` bytes: what both
/// secrets use (one JSON object per line).
pub fn first_line(payload: &[u8], max: usize) -> Frame<&[u8]> {
    if let Some(end) = payload.iter().position(|byte| *byte == b'\n') {
        return Frame::Complete(&payload[..end]);
    }
    if payload.len() > max {
        return Frame::TooLarge;
    }
    Frame::Incomplete
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn line(payload: &[u8]) -> Frame<Vec<u8>> {
        match first_line(payload, 64) {
            Frame::Complete(line) => Frame::Complete(line.to_vec()),
            Frame::Incomplete => Frame::Incomplete,
            Frame::TooLarge => Frame::TooLarge,
        }
    }

    #[tokio::test]
    async fn a_payload_round_trips_and_the_fifo_is_gone_after() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fifo = create(dir.path(), ".test-secret-", "secret", b"the secret\n").expect("create");
        let read = read(&fifo, "secret", Duration::from_secs(5), line).await.expect("read");
        assert_eq!(read, b"the secret");
        assert!(!fifo.exists(), "the FIFO is unlinked once opened");
        assert!(!fifo.parent().expect("dir").exists(), "and its directory");
    }

    #[tokio::test]
    async fn an_incomplete_payload_times_out_with_the_secrets_name() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fifo = create(dir.path(), ".test-secret-", "secret", b"no newline").expect("create");
        let error = read(&fifo, "device CA key", Duration::from_millis(100), line)
            .await
            .expect_err("never completes");
        assert!(error.contains("no device CA key arrived"), "{error}");
    }

    #[tokio::test]
    async fn a_world_readable_fifo_or_a_regular_file_is_refused() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("tempdir");
        let fifo = create(dir.path(), ".test-secret-", "secret", b"x\n").expect("create");
        std::fs::set_permissions(&fifo, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        let error = read(&fifo, "secret", Duration::from_secs(1), line).await.expect_err("refused");
        assert!(error.contains("no group or other access"), "{error}");
        let file = dir.path().join("plain");
        std::fs::write(&file, b"x\n").expect("write");
        assert_eq!(
            read(&file, "secret", Duration::from_secs(1), line).await.expect_err("refused"),
            "not a FIFO"
        );
    }

    #[test]
    fn a_payload_over_the_limit_is_refused_before_anything_is_created() {
        let dir = tempfile::tempdir().expect("tempdir");
        let error = create(
            dir.path(),
            ".test-secret-",
            "secret",
            &vec![b'x'; MAX_PAYLOAD_BYTES + 1],
        )
        .expect_err("too large");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
        assert_eq!(std::fs::read_dir(dir.path()).expect("list").count(), 0);
    }

    #[test]
    fn first_line_frames_and_limits() {
        assert!(matches!(first_line(b"abc", 8), Frame::Incomplete));
        assert!(matches!(
            first_line(b"abc\ndef\n", 8),
            Frame::Complete(b"abc")
        ));
        assert!(matches!(first_line(b"abcdefghi", 8), Frame::TooLarge));
    }
}
