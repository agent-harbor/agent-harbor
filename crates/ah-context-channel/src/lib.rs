// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The owner-only channel a local capture serves context-breakdown asks on
//! (`specs/LLM-Request-Capture.md` LRC-AREQ4, "Carrier and authorization": a
//! local-MITM session is answered by its own device's daemon, which asks the
//! component that holds the capture "over a channel only the session's own
//! user can open").
//!
//! The plaintext of a local capture is in the capture wrapper process (the
//! `llm-api-proxy` the recorder launches around the agent), not in the
//! recorder, so that process serves the channel ([`serve`]) and whoever asks
//! (the daemon's `GET /api/v1/sessions/{id}/context-breakdown`, the recorder's
//! own live view) connects to it ([`ask`]). The channel is an owner-only IPC
//! endpoint (`ah_ipc`: a `0600` Unix socket in a `0700` directory, a named
//! pipe on Windows) at a path every party derives from the Agent Harbor
//! session id ([`socket_path`]); the client connects with
//! [`ah_ipc::connect_trusted`], which refuses a listener the kernel does not
//! attest as this user's, unsandboxed process.
//!
//! One ask per connection: the client writes one JSON line ([`LocalAsk`]), the
//! server answers one JSON line ([`LlmProxyContextAnswer`], the same shape the
//! remote proxy posts to the hub) and closes. The answer is a summary (counts,
//! labels, paths, ranges), never text of the request; the channel stores and
//! logs none.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use ah_rest_api_contract::LlmProxyContextAnswer;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

/// The key a local capture holds its one session's bodies under.
pub const LOCAL_SESSION_KEY: &str = "local";

/// The longest ask line the server reads.
const ASK_LINE_MAX: u64 = 4096;
/// How long the server waits for a client's ask line.
const ASK_READ_TIMEOUT: Duration = Duration::from_secs(10);
/// The largest answer line the client reads (the contract's 256 KiB plus
/// framing).
const ANSWER_LINE_MAX: u64 = 300 * 1024;

/// One ask on the channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalAsk {
    /// The Agent Harbor session asked about (named in the answer).
    pub ah_session_id: String,
    /// The request the caller wants; absent: the held one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// Recompute instead of answering from the cache.
    #[serde(default)]
    pub refresh: bool,
}

/// The directory of the channel endpoints (owner-only).
pub fn socket_dir() -> PathBuf {
    std::env::temp_dir().join("agent-harbor").join("context")
}

/// The path of the channel of Agent Harbor session `ah_session_id`: derived
/// from the id, so the daemon finds it with nothing but the id. A short digest
/// of the id names the file, since a Unix socket path is at most about 100
/// bytes (macOS' `TMPDIR` alone takes half).
pub fn socket_path(ah_session_id: &str) -> PathBuf {
    let digest = Sha256::digest(ah_session_id.as_bytes());
    let name: String = digest.iter().take(8).map(|byte| format!("{byte:02x}")).collect();
    socket_dir().join(format!("{name}.sock"))
}

/// What serves the asks: the capture process's holder.
pub trait AskHandler: Send + Sync + 'static {
    /// Answer one ask.
    fn answer(
        &self,
        ask: LocalAsk,
    ) -> Pin<Box<dyn Future<Output = LlmProxyContextAnswer> + Send + '_>>;
}

/// Create `dir` (and its missing parents) owner-only, and make it owner-only
/// when it exists and is this user's.
#[cfg(unix)]
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _};
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let meta = std::fs::symlink_metadata(dir)?;
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    let uid = unsafe { libc::geteuid() };
    if meta.is_dir() && meta.uid() == uid && meta.mode() & 0o077 != 0 {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)
}

/// Bind the channel at `path` (its directory is created owner-only) and serve
/// asks with `handler` until the returned task is aborted. A stale socket of a
/// previous launch of the same session is replaced.
pub fn serve<H: AskHandler>(
    handler: Arc<H>,
    path: &Path,
) -> std::io::Result<tokio::task::JoinHandle<()>> {
    if let Some(dir) = path.parent() {
        create_private_dir(dir)?;
    }
    // A leftover socket file (the session's earlier capture process) would make
    // the bind fail; only a socket of this user is removed.
    #[cfg(unix)]
    {
        use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};
        if let Ok(meta) = std::fs::symlink_metadata(path) {
            // SAFETY: `geteuid` has no preconditions and cannot fail.
            let uid = unsafe { libc::geteuid() };
            if meta.file_type().is_socket() && meta.uid() == uid {
                let _ = std::fs::remove_file(path);
            }
        }
    }
    let mut listener = ah_ipc::IpcListener::bind_owner_only(path)?;
    Ok(tokio::spawn(async move {
        loop {
            let stream = match listener.accept().await {
                Ok(stream) => stream,
                Err(error) => {
                    tracing::warn!(%error, "the context breakdown channel stopped accepting");
                    return;
                }
            };
            let handler = Arc::clone(&handler);
            tokio::spawn(async move {
                if let Err(error) = serve_one(handler.as_ref(), stream).await {
                    tracing::debug!(%error, "a context breakdown ask failed");
                }
            });
        }
    }))
}

async fn serve_one<H: AskHandler>(
    handler: &H,
    stream: ah_ipc::BoxedIpcStream,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream).take(ASK_LINE_MAX);
    let mut line = String::new();
    tokio::time::timeout(ASK_READ_TIMEOUT, reader.read_line(&mut line))
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "no ask line"))??;
    let ask: LocalAsk = serde_json::from_str(line.trim())
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    let answer = handler.answer(ask).await;
    let mut stream = reader.into_inner();
    let mut bytes = serde_json::to_vec(&answer).map_err(std::io::Error::other)?;
    bytes.push(b'\n');
    stream.write_all(&bytes).await?;
    stream.flush().await
}

/// Why an ask on the channel failed before the holder answered.
#[derive(Debug, thiserror::Error)]
pub enum LocalAskError {
    /// Nothing serves the channel (no capture process, or it exited), or its
    /// listener is not this user's.
    #[error("no capture process serves the context channel: {0}")]
    Unreachable(std::io::Error),
    /// The server did not answer in time.
    #[error("the capture process did not answer in time")]
    Timeout,
    /// The answer is not a [`LlmProxyContextAnswer`].
    #[error("the capture process's answer is malformed: {0}")]
    Malformed(String),
}

/// Ask the capture process serving `path`, waiting at most `timeout`.
pub async fn ask(
    path: &Path,
    ask: &LocalAsk,
    timeout: Duration,
) -> Result<LlmProxyContextAnswer, LocalAskError> {
    let exchange = async {
        let mut stream = ah_ipc::connect_trusted(path).await.map_err(LocalAskError::Unreachable)?;
        let mut bytes =
            serde_json::to_vec(ask).map_err(|error| LocalAskError::Malformed(error.to_string()))?;
        bytes.push(b'\n');
        stream.write_all(&bytes).await.map_err(LocalAskError::Unreachable)?;
        stream.flush().await.map_err(LocalAskError::Unreachable)?;
        let mut reader = BufReader::new(stream).take(ANSWER_LINE_MAX);
        let mut line = String::new();
        reader.read_line(&mut line).await.map_err(LocalAskError::Unreachable)?;
        serde_json::from_str::<LlmProxyContextAnswer>(line.trim())
            .map_err(|error| LocalAskError::Malformed(error.to_string()))
    };
    tokio::time::timeout(timeout, exchange)
        .await
        .map_err(|_| LocalAskError::Timeout)?
}

#[cfg(all(test, unix))]
mod tests {
    //! The channel over a real socket: the client, the server loop and the
    //! file system modes. The handler is a stand-in only for the holder (its
    //! own tests cover what it computes).

    use super::*;
    use ah_rest_api_contract::LlmProxyContextError;

    struct Echo;

    impl AskHandler for Echo {
        fn answer(
            &self,
            ask: LocalAsk,
        ) -> Pin<Box<dyn Future<Output = LlmProxyContextAnswer> + Send + '_>> {
            Box::pin(async move {
                LlmProxyContextAnswer {
                    result: None,
                    error: Some(LlmProxyContextError {
                        code: "request_superseded".into(),
                        reason: None,
                        latest_request_id: ask.request_id,
                    }),
                }
            })
        }
    }

    #[test]
    fn the_socket_path_is_derived_from_the_session_id_and_short() {
        let path = socket_path("ses-0123456789abcdef");
        assert_eq!(path, socket_path("ses-0123456789abcdef"));
        assert_ne!(path, socket_path("ses-0123456789abcdee"));
        // A Unix socket path is at most about 100 bytes.
        assert!(
            path.as_os_str().len()
                < 100 + std::env::temp_dir().as_os_str().len().saturating_sub(40)
        );
        assert_eq!(path.extension().and_then(|e| e.to_str()), Some("sock"));
    }

    #[tokio::test]
    async fn an_ask_is_answered_over_an_owner_only_socket() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("ctx").join("a.sock");
        let server = serve(Arc::new(Echo), &path).expect("serve");
        // The directory and the socket are owner-only.
        let mode =
            |p: &Path| std::fs::symlink_metadata(p).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode(path.parent().unwrap()), 0o700);
        assert_eq!(mode(&path), 0o600);
        let answer = ask(
            &path,
            &LocalAsk {
                ah_session_id: "s".into(),
                request_id: Some("req-1".into()),
                refresh: false,
            },
            Duration::from_secs(10),
        )
        .await
        .expect("an answer");
        assert_eq!(
            answer.error.expect("an error").latest_request_id.as_deref(),
            Some("req-1")
        );
        server.abort();
    }

    #[tokio::test]
    async fn nothing_serving_is_unreachable_and_a_silent_server_times_out() {
        let dir = tempfile::tempdir().expect("dir");
        let missing = dir.path().join("none.sock");
        let ask_for = LocalAsk {
            ah_session_id: "s".into(),
            request_id: None,
            refresh: false,
        };
        let error = ask(&missing, &ask_for, Duration::from_secs(2)).await.unwrap_err();
        assert!(matches!(error, LocalAskError::Unreachable(_)), "{error}");

        // A server that accepts and never answers.
        struct Silent;
        impl AskHandler for Silent {
            fn answer(
                &self,
                _: LocalAsk,
            ) -> Pin<Box<dyn Future<Output = LlmProxyContextAnswer> + Send + '_>> {
                Box::pin(futures::future::pending())
            }
        }
        let path = dir.path().join("silent.sock");
        let server = serve(Arc::new(Silent), &path).expect("serve");
        let error = ask(&path, &ask_for, Duration::from_millis(300)).await.unwrap_err();
        assert!(matches!(error, LocalAskError::Timeout), "{error}");
        server.abort();
    }

    #[tokio::test]
    async fn a_malformed_ask_gets_no_answer_and_does_not_stop_the_server() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("m.sock");
        let server = serve(Arc::new(Echo), &path).expect("serve");
        let mut stream = ah_ipc::connect(&path).await.expect("connect");
        stream.write_all(b"this is not json\n").await.expect("write");
        let mut rest = String::new();
        let read =
            tokio::time::timeout(Duration::from_secs(5), stream.read_to_string(&mut rest)).await;
        assert!(
            read.is_ok(),
            "the server closes a connection whose ask it cannot read"
        );
        assert!(rest.is_empty());
        // ... and still serves the next ask.
        let ok = ask(
            &path,
            &LocalAsk {
                ah_session_id: "s".into(),
                request_id: Some("r".into()),
                refresh: true,
            },
            Duration::from_secs(5),
        )
        .await;
        assert!(ok.is_ok());
        server.abort();
    }

    #[tokio::test]
    async fn a_stale_socket_of_an_earlier_launch_is_replaced() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("stale.sock");
        let first = serve(Arc::new(Echo), &path).expect("serve");
        first.abort();
        let _ = first.await;
        // The socket file is still there; a new capture process replaces it.
        assert!(path.exists());
        let second = serve(Arc::new(Echo), &path).expect("a stale socket is replaced");
        let ok = ask(
            &path,
            &LocalAsk {
                ah_session_id: "s".into(),
                request_id: Some("r".into()),
                refresh: false,
            },
            Duration::from_secs(5),
        )
        .await;
        assert!(ok.is_ok());
        second.abort();
    }
}
