// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A capability the server installs after it has started answering.
//!
//! An image started by an in-place hand-over (`specs/Daemon-Hot-Upgrades.md`
//! § "In-place hand-over (macOS)") answers its inherited listeners before it
//! has finished the slow parts of its startup: the VM launchers (whose `tart
//! --version` probe can take its full 15 s) and the sandbox-job manager (whose
//! snapshot-provider probe and startup reconcile take tens of seconds on a
//! loaded Mac). Those parts are initialised in the background into a
//! [`Deferred`], and a request that needs one waits for that capability only;
//! every other request is answered at once.
//!
//! A reader never waits forever: when the initialiser ends without a value
//! (it failed, panicked or was cancelled) the reader gets `None`, which each
//! caller answers as it answered a capability that did not start before.

use tokio::sync::watch;

/// A value that is either ready, or being initialised in the background.
#[derive(Clone)]
pub struct Deferred<T: Clone> {
    rx: watch::Receiver<Option<T>>,
}

/// The initialiser's side of a pending [`Deferred`]. Dropping it without
/// [`Self::set`] releases every waiting reader with `None`.
pub struct DeferredInit<T: Clone> {
    tx: watch::Sender<Option<T>>,
}

impl<T: Clone> Deferred<T> {
    /// A value that is already there.
    pub fn ready(value: T) -> Self {
        let (_tx, rx) = watch::channel(Some(value));
        Self { rx }
    }

    /// A value to be set later through the returned initialiser.
    pub fn pending() -> (Self, DeferredInit<T>) {
        let (tx, rx) = watch::channel(None);
        (Self { rx }, DeferredInit { tx })
    }

    /// The value, waiting until the initialiser sets it; `None` when the
    /// initialiser ended without one.
    pub async fn get(&self) -> Option<T> {
        let mut rx = self.rx.clone();
        loop {
            if let Some(value) = rx.borrow_and_update().clone() {
                return Some(value);
            }
            if rx.changed().await.is_err() {
                return rx.borrow().clone();
            }
        }
    }

    /// The value if it is there now, without waiting.
    pub fn try_get(&self) -> Option<T> {
        self.rx.borrow().clone()
    }
}

impl<T: Clone + Default> Default for Deferred<T> {
    /// Ready with `T::default()` (for an optional capability: not installed).
    fn default() -> Self {
        Self::ready(T::default())
    }
}

impl<T: Clone + std::fmt::Debug> std::fmt::Debug for Deferred<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.try_get() {
            Some(value) => f.debug_tuple("Deferred::Ready").field(&value).finish(),
            None => f.write_str("Deferred::Pending"),
        }
    }
}

impl<T: Clone> DeferredInit<T> {
    /// Publish the value to every reader, present and future.
    pub fn set(self, value: T) {
        self.tx.send_replace(Some(value));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn a_reader_waits_for_the_value_and_later_readers_get_it_at_once() {
        let (deferred, init) = Deferred::<u32>::pending();
        assert_eq!(deferred.try_get(), None);
        let reader = deferred.clone();
        let waiting = tokio::spawn(async move { reader.get().await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!waiting.is_finished(), "the reader waits while pending");
        init.set(7);
        assert_eq!(waiting.await.unwrap(), Some(7));
        assert_eq!(deferred.get().await, Some(7));
        assert_eq!(deferred.try_get(), Some(7));
    }

    #[tokio::test]
    async fn an_initialiser_that_ends_without_a_value_releases_its_readers() {
        let (deferred, init) = Deferred::<u32>::pending();
        let reader = deferred.clone();
        let waiting = tokio::spawn(async move { reader.get().await });
        drop(init);
        let got = tokio::time::timeout(Duration::from_secs(5), waiting)
            .await
            .expect("the reader is released, not left waiting")
            .unwrap();
        assert_eq!(got, None);
    }

    #[tokio::test]
    async fn ready_and_default_values_need_no_initialiser() {
        assert_eq!(Deferred::ready(3u8).get().await, Some(3));
        assert_eq!(Deferred::<Option<u8>>::default().get().await, Some(None));
    }
}
