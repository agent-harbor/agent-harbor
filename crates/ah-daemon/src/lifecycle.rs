// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Accept-vs-idle daemon loop and `SocketCleanup` Drop guard.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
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

/// Boxed accept-handler trait object stored inside a [`DaemonListener`].
#[cfg(unix)]
pub type AcceptHandler =
    Box<dyn Fn(UnixStream) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync + 'static>;

/// Per-listener configuration accepted by [`run_multi`]. Each listener
/// binds an independent UDS path and dispatches accepted connections
/// through `accept_handler`. The shared idle timer (carried by
/// [`run_multi`]) resets on every accepted connection across all
/// listeners.
#[cfg(unix)]
pub struct DaemonListener {
    pub socket_path: PathBuf,
    pub accept_handler: AcceptHandler,
}

#[cfg(unix)]
impl DaemonListener {
    pub fn new<F, Fut>(socket_path: PathBuf, handler: F) -> Self
    where
        F: Fn(UnixStream) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        Self {
            socket_path,
            accept_handler: Box::new(move |stream| Box::pin(handler(stream))),
        }
    }
}

#[cfg(unix)]
pub async fn run<F, Fut>(config: DaemonConfig, accept_handler: F) -> Result<()>
where
    F: Fn(UnixStream) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let listener = DaemonListener::new(config.socket_path, accept_handler);
    run_multi(vec![listener], config.idle_timeout).await
}

#[cfg(unix)]
pub async fn run_multi(listeners: Vec<DaemonListener>, idle_timeout: Duration) -> Result<()> {
    if listeners.is_empty() {
        anyhow::bail!("run_multi requires at least one listener");
    }

    let mut bound: Vec<(UnixListener, std::sync::Arc<DaemonListener>)> =
        Vec::with_capacity(listeners.len());
    let mut cleanups: Vec<SocketCleanup> = Vec::with_capacity(listeners.len());

    for listener_cfg in listeners {
        ensure_parent_dir(&listener_cfg.socket_path)?;
        if listener_cfg.socket_path.exists() {
            let _ = tokio::fs::remove_file(&listener_cfg.socket_path).await;
        }
        let l = UnixListener::bind(&listener_cfg.socket_path)?;
        let _ = std::fs::set_permissions(
            &listener_cfg.socket_path,
            std::fs::Permissions::from_mode(0o600),
        );
        cleanups.push(SocketCleanup(listener_cfg.socket_path.clone()));
        bound.push((l, std::sync::Arc::new(listener_cfg)));
    }

    let idle = tokio::time::sleep(idle_timeout);
    tokio::pin!(idle);

    loop {
        let mut accept_futures = Vec::with_capacity(bound.len());
        for (i, (l, _)) in bound.iter().enumerate() {
            accept_futures.push(Box::pin(async move { (i, l.accept().await) }));
        }
        let any_accept = futures_util::future::select_all(accept_futures);

        tokio::select! {
            ((idx, res), _, _) = any_accept => {
                let (stream, _) = res?;
                idle.as_mut().reset(Instant::now() + idle_timeout);
                let cfg = bound[idx].1.clone();
                tokio::spawn(async move {
                    (cfg.accept_handler)(stream).await;
                });
            }
            _ = &mut idle => {
                warn!("daemon idle timeout reached; shutting down");
                break;
            }
        }
    }

    drop(cleanups);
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

#[cfg(not(unix))]
pub async fn run_multi(_listeners: Vec<()>, _idle_timeout: Duration) -> Result<()> {
    anyhow::bail!("ah-daemon lifecycle::run_multi is not supported on this platform")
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

    /// `run_multi` accepts on multiple sockets, dispatches to the right
    /// handler, and shares one idle timer that resets on any connection.
    #[tokio::test]
    async fn run_multi_dispatches_per_listener_and_shares_idle() {
        let dir = tempdir().unwrap();
        let sock_a = dir.path().join("a.sock");
        let sock_b = dir.path().join("b.sock");

        let count_a = Arc::new(AtomicUsize::new(0));
        let count_b = Arc::new(AtomicUsize::new(0));

        let count_a_h = count_a.clone();
        let count_b_h = count_b.clone();

        let listener_a = DaemonListener::new(sock_a.clone(), move |_stream| {
            let c = count_a_h.clone();
            async move {
                c.fetch_add(1, Ordering::SeqCst);
            }
        });
        let listener_b = DaemonListener::new(sock_b.clone(), move |_stream| {
            let c = count_b_h.clone();
            async move {
                c.fetch_add(1, Ordering::SeqCst);
            }
        });

        let connect_a = sock_a.clone();
        let connect_b = sock_b.clone();
        let connector = tokio::spawn(async move {
            for _ in 0..40 {
                if connect_a.exists() && connect_b.exists() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            if let Ok(mut s) = TokioUnixStream::connect(&connect_a).await {
                let _ = s.write_all(b"x").await;
                let _ = s.shutdown().await;
            }
            tokio::time::sleep(Duration::from_millis(80)).await;
            if let Ok(mut s) = TokioUnixStream::connect(&connect_b).await {
                let _ = s.write_all(b"y").await;
                let _ = s.shutdown().await;
            }
        });

        let started = std::time::Instant::now();
        let result = tokio::time::timeout(
            Duration::from_millis(2000),
            run_multi(vec![listener_a, listener_b], Duration::from_millis(200)),
        )
        .await
        .expect("run_multi did not return within outer timeout");
        result.expect("run_multi returned error");
        let elapsed = started.elapsed();
        let _ = connector.await;

        assert_eq!(count_a.load(Ordering::SeqCst), 1);
        assert_eq!(count_b.load(Ordering::SeqCst), 1);
        assert!(
            elapsed >= Duration::from_millis(280),
            "idle timer should have been reset by the second accept, elapsed {:?}",
            elapsed
        );
        assert!(!sock_a.exists());
        assert!(!sock_b.exists());
    }
}
