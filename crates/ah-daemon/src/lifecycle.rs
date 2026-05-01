// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Accept-vs-idle daemon loop and `SocketCleanup` Drop guard.

use std::future::Future;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use tracing::warn;

#[cfg(unix)]
use {
    std::os::unix::fs::PermissionsExt,
    tokio::net::{UnixListener, UnixStream},
    tokio::time::Instant,
};

#[derive(Debug, Clone)]
pub struct DaemonConfig {
    pub socket_path: PathBuf,
    pub idle_timeout: Duration,
}

#[cfg(unix)]
pub struct SocketCleanup(pub PathBuf);

#[cfg(unix)]
impl Drop for SocketCleanup {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(unix)]
fn ensure_parent_dir(path: &std::path::Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
        let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

#[cfg(unix)]
pub async fn run<F, Fut>(config: DaemonConfig, accept_handler: F) -> Result<()>
where
    F: Fn(UnixStream) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    ensure_parent_dir(&config.socket_path)?;
    if config.socket_path.exists() {
        let _ = tokio::fs::remove_file(&config.socket_path).await;
    }

    let listener = UnixListener::bind(&config.socket_path)?;
    let _cleanup = SocketCleanup(config.socket_path.clone());
    let _ = std::fs::set_permissions(&config.socket_path, std::fs::Permissions::from_mode(0o600));

    let idle = tokio::time::sleep(config.idle_timeout);
    tokio::pin!(idle);

    loop {
        tokio::select! {
            res = listener.accept() => {
                let (stream, _) = res?;
                idle.as_mut().reset(Instant::now() + config.idle_timeout);
                let handler = accept_handler.clone();
                tokio::spawn(async move {
                    handler(stream).await;
                });
            }
            _ = &mut idle => {
                warn!("daemon idle timeout reached; shutting down");
                break;
            }
        }
    }

    Ok(())
}

#[cfg(not(unix))]
pub async fn run<F, Fut>(_config: DaemonConfig, _accept_handler: F) -> Result<()>
where
    F: Send + Sync + 'static,
    Fut: Send + 'static,
{
    anyhow::bail!("ah-daemon lifecycle::run is not supported on this platform")
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tempfile::tempdir;
    use tokio::io::AsyncWriteExt;
    use tokio::net::UnixStream as TokioUnixStream;

    #[tokio::test]
    async fn idle_timeout_fires_when_no_connection() {
        let dir = tempdir().unwrap();
        let sock = dir.path().join("idle.sock");
        let cfg = DaemonConfig {
            socket_path: sock.clone(),
            idle_timeout: Duration::from_millis(200),
        };

        let started = std::time::Instant::now();
        let result = tokio::time::timeout(
            Duration::from_millis(800),
            run(cfg, |_stream| async move {}),
        )
        .await
        .expect("run did not return within timeout window");
        result.expect("run returned error");

        let elapsed = started.elapsed();
        assert!(
            elapsed >= Duration::from_millis(180),
            "elapsed {:?} should be at least the idle timeout",
            elapsed
        );
        assert!(
            elapsed < Duration::from_millis(500),
            "elapsed {:?} should be near the idle timeout, not much longer",
            elapsed
        );
        assert!(!sock.exists(), "socket should be cleaned up on exit");
    }

    #[tokio::test]
    async fn idle_timer_resets_on_accepted_connection() {
        let dir = tempdir().unwrap();
        let sock = dir.path().join("reset.sock");
        let cfg = DaemonConfig {
            socket_path: sock.clone(),
            idle_timeout: Duration::from_millis(200),
        };

        let connect_path = sock.clone();
        let connect_count = Arc::new(AtomicUsize::new(0));
        let connect_count_handler = connect_count.clone();

        let connector = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            for _ in 0..30 {
                if connect_path.exists() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            if let Ok(mut s) = TokioUnixStream::connect(&connect_path).await {
                let _ = s.write_all(b"x").await;
                let _ = s.shutdown().await;
            }
        });

        let started = std::time::Instant::now();
        let result = tokio::time::timeout(
            Duration::from_millis(1500),
            run(cfg, move |_stream| {
                let counter = connect_count_handler.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                }
            }),
        )
        .await
        .expect("run did not return within outer timeout");
        result.expect("run returned error");
        let elapsed = started.elapsed();
        let _ = connector.await;

        assert_eq!(
            connect_count.load(Ordering::SeqCst),
            1,
            "handler should have observed one connection"
        );
        assert!(
            elapsed >= Duration::from_millis(280),
            "idle timer should have been reset, elapsed {:?}",
            elapsed
        );
        assert!(
            elapsed < Duration::from_millis(600),
            "elapsed {:?} should not extend much beyond reset window",
            elapsed
        );
    }

    #[test]
    fn socket_cleanup_drops_file() {
        let dir = tempdir().unwrap();
        let sock = dir.path().join("cleanup.sock");
        std::fs::write(&sock, b"placeholder").unwrap();
        assert!(sock.exists());
        {
            let _guard = SocketCleanup(sock.clone());
        }
        assert!(
            !sock.exists(),
            "SocketCleanup should remove the file on drop"
        );
    }
}
