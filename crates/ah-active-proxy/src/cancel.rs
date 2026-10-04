// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Response cancellation: the host's signal that a response was abandoned.
//!
//! `specs/Active-Proxy.md` §"V1 subprocess model" defines `item/cancel` as a
//! "best-effort cancellation notification for a disconnected or cancelled
//! provider response", and the ADR ("Composition and failure consequences")
//! makes cancellation one of the failures that "rolls back the entire item or
//! blocks it under an explicitly authorized policy. An earlier mutation is
//! never partially kept."
//!
//! A [`CancelSignal`] is shared by every item transaction of one response.
//! The host fires it once, with the [`AbortCause`]: the upstream provider
//! request failed or was reset ([`AbortCause::UpstreamCancelled`]), or the
//! downstream agent connection closed ([`AbortCause::DownstreamDisconnect`]).
//! [`crate::DecisionPipeline::evaluate_cancellable`] races every stage
//! against it; the first cause wins and later calls change nothing.
//!
//! The crate has no runtime: the signal wakes the [`Waker`] of every
//! evaluation currently waiting on it, and each evaluation removes its own
//! registration when it finishes or is dropped, so a long response does not
//! accumulate wakers of evaluations that already ended
//! ([`CancelSignal::watchers`]).

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};

use crate::event::AbortCause;

#[derive(Debug, Default)]
struct CancelState {
    cause: Option<AbortCause>,
    /// Registered evaluations and the waker of their latest pending poll.
    watchers: Vec<(u64, Option<Waker>)>,
    next_watcher: u64,
}

/// The cancellation signal of one response, shared by every item
/// transaction evaluated for it.
#[derive(Clone, Debug, Default)]
pub struct CancelSignal {
    state: Arc<Mutex<CancelState>>,
}

impl CancelSignal {
    /// A signal that has not fired.
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, CancelState> {
        // The state stays consistent under a panic in a waker: every update
        // is a single assignment or vector edit.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Fire the signal. Returns `true` when this call cancelled the
    /// response; a signal that already fired keeps its first cause and
    /// returns `false`. Every waiting evaluation is woken.
    pub fn cancel(&self, cause: AbortCause) -> bool {
        let wakers: Vec<Waker> = {
            let mut state = self.lock();
            if state.cause.is_some() {
                return false;
            }
            state.cause = Some(cause);
            state.watchers.iter_mut().filter_map(|(_, waker)| waker.take()).collect()
        };
        // Wake outside the lock: a waker may poll the evaluation inline.
        for waker in wakers {
            waker.wake();
        }
        true
    }

    /// The cause, once the signal fired.
    pub fn cause(&self) -> Option<AbortCause> {
        self.lock().cause
    }

    /// Evaluations currently registered on the signal. An evaluation
    /// deregisters when it finishes or is dropped, so this is zero whenever
    /// no evaluation of the response is in flight.
    pub fn watchers(&self) -> usize {
        self.lock().watchers.len()
    }

    /// Register one evaluation.
    pub(crate) fn watch(&self) -> CancelWatch {
        let mut state = self.lock();
        let id = state.next_watcher;
        state.next_watcher += 1;
        state.watchers.push((id, None));
        drop(state);
        CancelWatch {
            signal: self.clone(),
            id,
        }
    }
}

/// One evaluation's registration on a [`CancelSignal`]; dropping it
/// deregisters.
#[derive(Debug)]
pub(crate) struct CancelWatch {
    signal: CancelSignal,
    id: u64,
}

impl CancelWatch {
    /// The cause, if the signal fired, without registering a waker.
    pub(crate) fn cause(&self) -> Option<AbortCause> {
        self.signal.cause()
    }

    /// Ready with the cause once the signal fired; otherwise registers the
    /// current waker (replacing this evaluation's previous one).
    pub(crate) fn poll_cancelled(&mut self, cx: &mut Context<'_>) -> Poll<AbortCause> {
        let mut state = self.signal.lock();
        if let Some(cause) = &state.cause {
            return Poll::Ready(*cause);
        }
        if let Some((_, waker)) = state.watchers.iter_mut().find(|(id, _)| *id == self.id) {
            *waker = Some(cx.waker().clone());
        }
        Poll::Pending
    }
}

impl Drop for CancelWatch {
    fn drop(&mut self) {
        let id = self.id;
        self.signal.lock().watchers.retain(|(watcher, _)| *watcher != id);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::Wake;

    use super::*;

    struct CountingWaker(AtomicUsize);

    impl Wake for CountingWaker {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// The first cause wins, every pending watcher is woken exactly once,
    /// and a registration is removed when its watch is dropped.
    #[test]
    fn cancel_signal_wakes_watchers_once_and_keeps_the_first_cause() {
        crate::test_log::run_logged(
            "cancel_signal_wakes_watchers_once_and_keeps_the_first_cause",
            |_log| {
                let signal = CancelSignal::new();
                assert_eq!((signal.cause(), signal.watchers()), (None, 0));
                let counter = Arc::new(CountingWaker(AtomicUsize::new(0)));
                let waker = Waker::from(counter.clone());
                let mut cx = Context::from_waker(&waker);
                let mut first = signal.watch();
                let mut second = signal.clone().watch();
                let idle = signal.watch();
                assert_eq!(signal.watchers(), 3);
                assert_eq!(first.poll_cancelled(&mut cx), Poll::Pending);
                // A repeated poll replaces the waker; it is woken once.
                assert_eq!(first.poll_cancelled(&mut cx), Poll::Pending);
                assert_eq!(second.poll_cancelled(&mut cx), Poll::Pending);
                assert_eq!(idle.cause(), None);
                assert!(signal.cancel(AbortCause::UpstreamCancelled));
                assert_eq!(counter.0.load(Ordering::SeqCst), 2);
                assert!(!signal.cancel(AbortCause::DownstreamDisconnect));
                assert_eq!(counter.0.load(Ordering::SeqCst), 2);
                assert_eq!(signal.cause(), Some(AbortCause::UpstreamCancelled));
                assert_eq!(
                    first.poll_cancelled(&mut cx),
                    Poll::Ready(AbortCause::UpstreamCancelled)
                );
                assert_eq!(idle.cause(), Some(AbortCause::UpstreamCancelled));
                drop(first);
                assert_eq!(signal.watchers(), 2);
                drop((second, idle));
                assert_eq!(signal.watchers(), 0);
                // A watch registered after the signal fired sees the cause.
                let mut late = signal.watch();
                assert_eq!(
                    late.poll_cancelled(&mut cx),
                    Poll::Ready(AbortCause::UpstreamCancelled)
                );
                assert_eq!(counter.0.load(Ordering::SeqCst), 2);
            },
        );
    }

    /// Dropping one watch removes only its own registration, so the others
    /// are still woken.
    #[test]
    fn dropping_a_watch_keeps_the_other_registrations() {
        crate::test_log::run_logged("dropping_a_watch_keeps_the_other_registrations", |_log| {
            let signal = CancelSignal::new();
            let counter = Arc::new(CountingWaker(AtomicUsize::new(0)));
            let waker = Waker::from(counter.clone());
            let mut cx = Context::from_waker(&waker);
            let mut watches: Vec<CancelWatch> = (0..4).map(|_| signal.watch()).collect();
            for watch in &mut watches {
                assert_eq!(watch.poll_cancelled(&mut cx), Poll::Pending);
            }
            let removed = watches.remove(1);
            drop(removed);
            assert_eq!(signal.watchers(), 3);
            assert!(signal.cancel(AbortCause::DownstreamDisconnect));
            assert_eq!(counter.0.load(Ordering::SeqCst), 3);
        });
    }
}
