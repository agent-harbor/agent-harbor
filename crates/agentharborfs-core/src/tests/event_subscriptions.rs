// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Event subscriptions (`FsCore::subscribe_events`,
//! `FsCore::unsubscribe_events`; `specs/AgentHarborFS/AgentHarborFS-Core.md`
//! § "Events API").
//!
//! Every subscription is a sink of its own: each one subscribed receives
//! every change notification, and cancelling one — by the identifier its
//! subscription returned — stops that sink only.

use super::*;
use std::path::Path;
use std::sync::{Arc, Mutex};

/// A sink that records the paths of the `Created` events it receives.
#[derive(Default)]
struct Recorder {
    created: Mutex<Vec<String>>,
}

impl Recorder {
    fn created(&self) -> Vec<String> {
        self.created.lock().unwrap().clone()
    }
}

impl EventSink for Recorder {
    fn on_event(&self, evt: &EventKind) {
        if let EventKind::Created { path } = evt {
            self.created.lock().unwrap().push(path.clone());
        }
    }
}

/// Two sinks subscribed one after the other both receive a change; once
/// the first is unsubscribed only the second receives the next one, and
/// the first's identifier names no subscription any more.
///
/// Kills `vfs.rs: replace += with *= in FsCore::subscribe_events`: every
/// subscription got the same identifier, so the second replaced the first,
/// which received nothing.
#[test]
fn each_subscription_receives_events_until_it_is_cancelled() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);
    let first = Arc::new(Recorder::default());
    let second = Arc::new(Recorder::default());
    let first_id = core.subscribe_events(first.clone()).expect("subscribe the first sink");
    let second_id = core.subscribe_events(second.clone()).expect("subscribe the second sink");

    core.mkdir(&pid, Path::new("/a"), 0o755).expect("mkdir /a");
    assert_eq!(first.created(), ["/a"], "the first sink");
    assert_eq!(second.created(), ["/a"], "the second sink");
    assert_ne!(first_id, second_id, "two subscriptions, two identifiers");

    core.unsubscribe_events(first_id).expect("unsubscribe the first sink");
    core.mkdir(&pid, Path::new("/b"), 0o755).expect("mkdir /b");
    assert_eq!(first.created(), ["/a"], "the unsubscribed sink");
    assert_eq!(second.created(), ["/a", "/b"], "the sink still subscribed");

    assert!(
        matches!(core.unsubscribe_events(first_id), Err(FsError::NotFound)),
        "the first subscription is gone"
    );
    core.unsubscribe_events(second_id).expect("unsubscribe the second sink");
}
