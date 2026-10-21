// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cross-platform IPC transport primitives.
//!
//! Unix uses Unix domain sockets. Windows uses named pipes.

pub mod codesign;
pub mod peer;
pub mod readiness;
pub use peer::{CodeSignatureAttestation, PeerProcess, SandboxAttestation};
pub use readiness::{
    ReadinessChannel, ReadinessError, ReadinessNotifier, ReadinessWaiter, ReadyProbe,
};

use std::io;
use std::path::{Path, PathBuf};
use tokio::io::{AsyncRead, AsyncWrite};

#[cfg(windows)]
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeServer, ServerOptions};
#[cfg(unix)]
use tokio::net::{UnixListener, UnixStream};

pub trait IpcStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T> IpcStream for T where T: AsyncRead + AsyncWrite + Unpin + Send {}

pub type BoxedIpcStream = Box<dyn IpcStream>;

pub struct IpcListener {
    #[cfg(unix)]
    inner: UnixListener,
    #[cfg(windows)]
    pipe_name: String,
    /// The instance currently waiting for a client to connect.
    #[cfg(windows)]
    pending: NamedPipeServer,
    // NOTE: We intentionally do NOT pre-create spare pipe instances.
    // A newly-created `NamedPipeServer` can accept client connections
    // immediately (before `connect()` is called on it), which means
    // spares "steal" clients from the `pending` instance and `accept()`
    // never sees those connections.  The client-side `connect()` function
    // already retries on ERROR_PIPE_BUSY, so the brief window between
    // accept iterations is handled gracefully.
}

impl IpcListener {
    pub fn bind(path: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        {
            Ok(Self {
                inner: UnixListener::bind(path)?,
            })
        }
        #[cfg(windows)]
        {
            let pipe_name = to_pipe_name(path);
            let pending = ServerOptions::new().first_pipe_instance(true).create(&pipe_name)?;
            Ok(Self { pipe_name, pending })
        }
    }

    pub async fn accept(&mut self) -> io::Result<BoxedIpcStream> {
        Ok(self.accept_with_peer().await?.0)
    }

    /// [`Self::accept`], together with the kernel's account of the peer (see
    /// [`PeerProcess`]).
    pub async fn accept_with_peer(&mut self) -> io::Result<(BoxedIpcStream, PeerProcess)> {
        #[cfg(unix)]
        {
            let (stream, _addr) = self.inner.accept().await?;
            let peer = PeerProcess::of_unix_stream(&stream);
            Ok((Box::new(stream), peer))
        }
        #[cfg(windows)]
        {
            self.pending.connect().await?;
            let next = ServerOptions::new().create(&self.pipe_name)?;
            let connected = std::mem::replace(&mut self.pending, next);
            Ok((Box::new(connected), PeerProcess::unknown()))
        }
    }
}

pub async fn connect(path: &Path) -> io::Result<BoxedIpcStream> {
    #[cfg(unix)]
    {
        Ok(Box::new(UnixStream::connect(path).await?))
    }
    #[cfg(windows)]
    {
        let pipe_name = to_pipe_name(path);
        let mut last_err: Option<io::Error> = None;
        for _ in 0..100 {
            match ClientOptions::new().open(&pipe_name) {
                Ok(client) => return Ok(Box::new(client)),
                Err(e) => {
                    last_err = Some(e);
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
            }
        }
        Err(last_err.unwrap_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("Failed to connect to pipe {}", pipe_name),
            )
        }))
    }
}

/// [`connect`], refusing a listener this process must not trust (see
/// [`PeerProcess::trusted_listener`]) before anything is written to it: a
/// sandboxed process that bound the path first gets a closed connection and
/// nothing else. For clients that send the listener secrets or output, or act
/// on what it answers.
pub async fn connect_trusted(path: &Path) -> io::Result<BoxedIpcStream> {
    #[cfg(unix)]
    {
        let stream = UnixStream::connect(path).await?;
        if let Err(reason) = PeerProcess::of_unix_stream(&stream).trusted_listener() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("refusing the listener at {}: {reason}", path.display()),
            ));
        }
        Ok(Box::new(stream))
    }
    #[cfg(windows)]
    {
        connect(path).await
    }
}

#[cfg(windows)]
pub fn to_pipe_name(path: &Path) -> String {
    let raw = path.to_string_lossy().to_string();
    if raw.starts_with(r"\\.\pipe\") {
        return raw;
    }
    let sanitized: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '-'
            }
        })
        .collect();
    format!(r"\\.\pipe\{}", sanitized)
}

#[cfg(not(windows))]
pub fn to_pipe_name(path: &Path) -> String {
    path.to_string_lossy().to_string()
}

pub fn is_named_pipe_path(path: &Path) -> bool {
    path.to_string_lossy().starts_with(r"\\.\pipe\")
}

pub fn normalize_ipc_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(to_pipe_name(path))
    }
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}
