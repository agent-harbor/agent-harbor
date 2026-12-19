//! The hand-over of stop-signal handling from a recorded foreground launch
//! to its recorder.
//!
//! A recorded foreground launch (`ah claude` without `--detach`) registers its
//! session row as `running` before its recorder starts. Until the recorder
//! installs its own `SIGINT`/`SIGTERM`/`SIGHUP` handling, a stop signal ends
//! the process by its default action, and nothing settles the row: it stays
//! `running` with no process, and holds its `--name` for good (G5 of the
//! Bridge Manager step-0 smoke, 2026-12-04; `specs/Session-Handles.md`
//! SH-AREQ5 counts every non-terminal holder as live). The launch therefore
//! handles stop signals from before it writes the row (settling the row
//! `interrupted` / `stopped` as the signal reads, NI-OD5), and the recorder
//! takes that handling over only once its own is installed, through this
//! hand-over, so there is no window in which a stop signal has its default
//! action.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

/// The pending release, taken (and run) at most once.
type PendingRelease = Arc<Mutex<Option<Pin<Box<dyn Future<Output = ()> + Send>>>>>;

/// The release of the launch's stop-signal handling, for the recorder to run
/// once its own handling is installed ([`Self::release`]). Empty by default
/// (a detached child, a test, a launch without a row): releasing does nothing.
///
/// Cloneable so `RecordArgs` keeps its derives; every clone shares the one
/// release, which runs at most once.
#[derive(Clone, Default)]
pub struct StopSignalHandover {
    release: PendingRelease,
}

impl std::fmt::Debug for StopSignalHandover {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let pending = self.release.lock().map(|release| release.is_some()).unwrap_or(false);
        f.debug_struct("StopSignalHandover").field("pending", &pending).finish()
    }
}

impl StopSignalHandover {
    /// A hand-over that runs `release` when the recorder releases it.
    pub fn new(release: impl Future<Output = ()> + Send + 'static) -> Self {
        Self {
            release: Arc::new(Mutex::new(Some(Box::pin(release)))),
        }
    }

    /// Run the release, once: the first call awaits it, later calls (and an
    /// empty hand-over) return at once.
    pub async fn release(&self) {
        let release = match self.release.lock() {
            Ok(mut release) => release.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        };
        if let Some(release) = release {
            release.await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// The release runs once, through any clone; an empty hand-over is a
    /// no-op.
    #[tokio::test]
    async fn the_release_runs_once_through_any_clone() {
        let runs = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&runs);
        let handover = StopSignalHandover::new(async move {
            counted.fetch_add(1, Ordering::SeqCst);
        });
        let clone = handover.clone();
        assert!(format!("{handover:?}").contains("pending: true"));
        clone.release().await;
        handover.release().await;
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        assert!(format!("{handover:?}").contains("pending: false"));
        StopSignalHandover::default().release().await;
    }
}
