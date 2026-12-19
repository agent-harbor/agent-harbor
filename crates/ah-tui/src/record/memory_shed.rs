// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the recorder sheds when its memory guard sheds
//! (`specs/Process-Memory-Bounds.md` § Escalation of the recorder
//! (PMB-AREQ6), step 2).
//!
//! The guard sheds on its own thread, on crossing the soft limit and at the
//! cap, but the structures to shed belong to the recorder's loop. So the
//! guard only asks: [`request_sheds`] registers a shedder that notifies the
//! loop, and the loop sheds at its next turn, before the guard measures
//! again.

use std::sync::Arc;

use ah_memory_guard::{ShedderHandle, add_shedder};
use tokio::sync::Notify;

/// Ask the recorder's loop to shed whenever the guard of `component` sheds,
/// until the returned handle is dropped. The loop waits on the returned
/// [`Notify`]; a request made while it is busy is kept for its next wait.
pub(super) fn request_sheds(component: &str) -> (ShedderHandle, Arc<Notify>) {
    let requested = Arc::new(Notify::new());
    let notify = Arc::clone(&requested);
    let handle = add_shedder(
        component,
        "recorder structures",
        Box::new(move || notify.notify_one()),
    );
    (handle, requested)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    struct Scripted(Arc<AtomicU64>);

    impl ah_memory_guard::FootprintProbe for Scripted {
        fn footprint(&self) -> std::io::Result<u64> {
            Ok(self.0.load(Ordering::SeqCst))
        }
    }

    /// The guard's shed reaches the recorder's loop as a request, and a
    /// dropped handle stops asking. A component of its own, so that no other
    /// test's guard asks.
    #[tokio::test]
    async fn the_guards_shed_asks_the_recorders_loop_to_shed() {
        let component = "recorder-shed-request-test";
        let footprint = Arc::new(AtomicU64::new(850));
        let mut guard = ah_memory_guard::MemoryGuard::new(
            component,
            1000,
            Duration::from_millis(1),
            Duration::from_secs(3600),
            Box::new(Scripted(Arc::clone(&footprint))),
        );
        let (handle, requested) = request_sheds(component);
        let stop = || panic!("must not stop below the cap");
        let exit = || panic!("must not exit below the cap");

        assert!(!guard.check(&stop, &exit), "crossing the soft limit sheds");
        tokio::time::timeout(Duration::from_secs(1), requested.notified())
            .await
            .expect("the loop is asked to shed");

        drop(handle);
        footprint.store(10, Ordering::SeqCst);
        assert!(!guard.check(&stop, &exit));
        footprint.store(850, Ordering::SeqCst);
        assert!(!guard.check(&stop, &exit), "crossing again sheds again");
        assert!(
            tokio::time::timeout(Duration::from_millis(100), requested.notified())
                .await
                .is_err(),
            "a dropped handle asks no more"
        );
    }
}
