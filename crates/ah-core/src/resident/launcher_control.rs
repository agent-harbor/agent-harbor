// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The resident launcher's control channel: how `ah server show-launcher`
//! (the GNOME-Wayland keybinding fallback, specs/Slint-Tier1-Launcher-PRD.md
//! "Quick-launch mode") tells a running Background Process to show its window.
//!
//! One request per connection, one line each way: the client writes
//! [`SHOW_LAUNCHER_REQUEST`] and a newline; the process answers `ok` or
//! `error: <reason>` and closes. The endpoint is an owner-only Unix socket (a
//! named pipe on Windows) beside the process's instance lock, so it exists
//! exactly while a Background Process owns that lock and is found through the
//! same environment overrides as the lock.
//!
//! This is the Background Process's own endpoint, not the daemon's control
//! socket: the daemon neither shows windows nor knows whether a display exists.

use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
    thread::JoinHandle,
    time::Duration,
};

use ah_ipc::IpcListener;
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// The request line that shows the launcher.
pub const SHOW_LAUNCHER_REQUEST: &str = "show-launcher";

/// How long the process waits for a client's request line, and how long the
/// client waits for the answer.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// Why `show-launcher` did not show the launcher.
#[derive(Debug, Error)]
pub enum ShowLauncherError {
    /// Nothing is listening: no Background Process is running (or its
    /// endpoint is a stale file from one that died).
    #[error(
        "the Agent Harbor Background Process is not running (nothing is listening at {path}); \
         start it from the Agent Harbor app or with `ah-background`, then try again"
    )]
    NotRunning { path: PathBuf },
    /// A process answered but could not show the launcher, or the exchange
    /// failed.
    #[error("could not show the launcher: {0}")]
    Failed(String),
}

/// Ask the Background Process listening at `path` to show the launcher.
pub async fn request_show_launcher(path: &Path) -> Result<(), ShowLauncherError> {
    let stream = match ah_ipc::connect(path).await {
        Ok(stream) => stream,
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            return Err(ShowLauncherError::NotRunning {
                path: path.to_path_buf(),
            });
        }
        Err(err) => {
            return Err(ShowLauncherError::Failed(format!(
                "connecting to {}: {err}",
                path.display()
            )));
        }
    };
    let exchange = async {
        let mut stream = BufReader::new(stream);
        stream.write_all(format!("{SHOW_LAUNCHER_REQUEST}\n").as_bytes()).await?;
        stream.flush().await?;
        let mut answer = String::new();
        stream.read_line(&mut answer).await?;
        Ok::<_, io::Error>(answer)
    };
    let answer = tokio::time::timeout(REQUEST_TIMEOUT, exchange)
        .await
        .map_err(|_| ShowLauncherError::Failed("timed out waiting for the answer".to_owned()))?
        .map_err(|err| ShowLauncherError::Failed(err.to_string()))?;
    match answer.trim_end() {
        "ok" => Ok(()),
        other => Err(ShowLauncherError::Failed(
            other.strip_prefix("error: ").unwrap_or(other).to_owned(),
        )),
    }
}

/// Shows the launcher; called on the server's thread, once per request.
pub type ShowHandler = dyn Fn() -> Result<(), String> + Send + Sync;

/// The Background Process's end: answers [`SHOW_LAUNCHER_REQUEST`] with
/// `handler` until dropped. Dropping removes the endpoint.
pub struct LauncherControlServer {
    path: PathBuf,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl LauncherControlServer {
    /// Bind `path` and serve on a thread of its own. The caller holds the
    /// Background Process's instance lock, so any file already at `path` is
    /// the leftover of a process that died and is replaced.
    pub fn start(path: &Path, handler: Arc<ShowHandler>) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        remove_stale_endpoint(path)?;
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        // Bound inside the runtime: a Unix listener registers with its reactor.
        let listener = {
            let _guard = runtime.enter();
            IpcListener::bind_owner_only(path)?
        };
        let (shutdown, stop) = tokio::sync::oneshot::channel();
        let thread = std::thread::Builder::new()
            .name("ah-background-launcher-control".to_owned())
            .spawn(move || runtime.block_on(serve(listener, handler, stop)))?;
        Ok(Self {
            path: path.to_path_buf(),
            shutdown: Some(shutdown),
            thread: Some(thread),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for LauncherControlServer {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let _ = remove_stale_endpoint(&self.path);
    }
}

fn remove_stale_endpoint(path: &Path) -> io::Result<()> {
    if ah_ipc::is_named_pipe_path(path) {
        return Ok(());
    }
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

async fn serve(
    mut listener: IpcListener,
    handler: Arc<ShowHandler>,
    mut stop: tokio::sync::oneshot::Receiver<()>,
) {
    loop {
        let stream = tokio::select! {
            _ = &mut stop => return,
            accepted = listener.accept() => match accepted {
                Ok(stream) => stream,
                Err(_) => continue,
            },
        };
        // One client at a time is enough for a keybinding; a slow one is cut
        // off by the request timeout.
        let _ = tokio::time::timeout(REQUEST_TIMEOUT, answer(stream, Arc::clone(&handler))).await;
    }
}

async fn answer(stream: ah_ipc::BoxedIpcStream, handler: Arc<ShowHandler>) -> io::Result<()> {
    let mut stream = BufReader::new(stream);
    let mut line = String::new();
    stream.read_line(&mut line).await?;
    let reply = if line.trim_end() == SHOW_LAUNCHER_REQUEST {
        match tokio::task::spawn_blocking(move || handler()).await {
            Ok(Ok(())) => "ok\n".to_owned(),
            Ok(Err(reason)) => format!("error: {reason}\n"),
            Err(err) => format!("error: {err}\n"),
        }
    } else {
        format!("error: unknown request {:?}\n", line.trim_end())
    };
    stream.write_all(reply.as_bytes()).await?;
    stream.flush().await
}
