// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Helpers shared by this crate's integration tests: the downstream
//! workspace tasks a `task` fire starts, the [`TaskCanceller`] that stops
//! them, and the store writes with which the Runner leaves a dispatched
//! `task` fire's run in flight.

// Each test binary uses a subset of these helpers.
#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_local_db::ScheduledTasksStore;
use ah_scheduled_tasks_tools::{TaskCancelError, TaskCanceller};
use async_trait::async_trait;
use chrono::Utc;
use sqlx::AnyPool;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

// The scheduler's per-test log, which stays quiet unless its test fails.
#[path = "../../../ah-scheduled-tasks-runtime/tests/common/failure_log.rs"]
mod failure_log;
pub use failure_log::FailureLog;

/// How long a test waits for a cancelled downstream task to stop. The cancel
/// is delivered before `trigger` returns, so a cancelled task stops at once;
/// the bound only keeps a regression from hanging the test.
pub const STOP_TIMEOUT: Duration = Duration::from_secs(5);

/// The downstream workspace tasks of one test, and the [`TaskCanceller`] the
/// tools stop them through.
///
/// Each task is a tokio task that runs until its cancel arrives, as a real
/// task's sessions run until the server's task-cancel route stops them. A
/// cancel of a task this route never started succeeds, as the route answers
/// for a task that no longer exists.
pub struct WorkspaceTasks {
    /// The stop signal of every started task, by task id.
    stops: Mutex<HashMap<String, Arc<Notify>>>,
    /// Every cancel the route received, as `(org_id, task_id)`, in order.
    requests: Mutex<Vec<(String, String)>>,
    /// When set, the route refuses every cancel with this detail and the
    /// task goes on running.
    refusal: Option<String>,
}

impl WorkspaceTasks {
    /// A task-cancel route that stops the task it is asked to cancel.
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            stops: Mutex::new(HashMap::new()),
            requests: Mutex::new(Vec::new()),
            refusal: None,
        })
    }

    /// A task-cancel route that refuses every cancel with `detail`.
    pub fn refusing(detail: &str) -> Arc<Self> {
        Arc::new(Self {
            stops: Mutex::new(HashMap::new()),
            requests: Mutex::new(Vec::new()),
            refusal: Some(detail.to_string()),
        })
    }

    /// Start the downstream task `task_id`; it runs until it is cancelled.
    pub fn start(&self, task_id: &str) -> DownstreamTask {
        let stop = Arc::new(Notify::new());
        self.stops
            .lock()
            .expect("workspace tasks lock")
            .insert(task_id.to_string(), Arc::clone(&stop));
        DownstreamTask {
            handle: tokio::spawn(async move { stop.notified().await }),
        }
    }

    /// Every cancel the route received so far, as `(org_id, task_id)`.
    pub fn requests(&self) -> Vec<(String, String)> {
        self.requests.lock().expect("cancel requests lock").clone()
    }
}

#[async_trait]
impl TaskCanceller for WorkspaceTasks {
    async fn cancel_task(&self, org_id: &str, task_id: &str) -> Result<(), TaskCancelError> {
        self.requests
            .lock()
            .expect("cancel requests lock")
            .push((org_id.to_string(), task_id.to_string()));
        if let Some(detail) = &self.refusal {
            return Err(TaskCancelError::new(detail));
        }
        if let Some(stop) = self.stops.lock().expect("workspace tasks lock").get(task_id) {
            // `notify_one` keeps the permit for a task not yet waiting.
            stop.notify_one();
        }
        Ok(())
    }
}

/// A started downstream task.
pub struct DownstreamTask {
    handle: JoinHandle<()>,
}

impl DownstreamTask {
    /// Whether the task stops within [`STOP_TIMEOUT`].
    pub async fn stops(self) -> bool {
        matches!(
            tokio::time::timeout(STOP_TIMEOUT, self.handle).await,
            Ok(Ok(()))
        )
    }

    /// Whether the task is still running.
    pub fn is_running(&self) -> bool {
        !self.handle.is_finished()
    }
}

/// Leave the `Pending` run `run_id` as the Runner leaves a dispatched `task`
/// fire's run while its downstream task runs (`specs/Scheduled-Tasks.md`
/// § "Run history"): `Running`, with the task's id. These are the Runner's
/// own two writes: it claims the run, then records the dispatch with no end.
pub async fn mark_running_with_task(pool: &AnyPool, org_id: &str, run_id: &str, task_id: &str) {
    let store = ScheduledTasksStore::new(pool);
    assert!(
        store
            .claim_pending_run(org_id, run_id, Utc::now())
            .await
            .expect("claim the run"),
        "run {run_id} must be Pending to be dispatched"
    );
    assert!(
        store
            .record_run_dispatch(org_id, run_id, None, Some(task_id), None, None)
            .await
            .expect("record the dispatch"),
        "run {run_id} must be Running to record its dispatch"
    );
}
