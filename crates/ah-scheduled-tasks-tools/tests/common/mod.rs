// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Helpers shared by this crate's integration tests: the server side the
//! tools reach through their [`ServerHooks`] (the downstream workspace tasks
//! a `task` fire starts, the task-cancel route that stops them, and the
//! practice-owner check), and the store writes with which the Runner leaves
//! a dispatched `task` fire's run in flight.

// Each test binary uses a subset of these helpers.
#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_domain_types::scheduled_task::ScheduledTask;
use ah_local_db::ScheduledTasksStore;
use ah_scheduled_tasks_tools::{ServerHookError, ServerHooks};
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

/// The server side of one test, as the [`ServerHooks`] the tools call.
///
/// Each downstream task is a tokio task that runs until its cancel arrives,
/// as a real task's sessions run until the server's task-cancel route stops
/// them. A cancel of a task this server never started succeeds, as the route
/// answers for a task that no longer exists. The owner check gives one fixed
/// answer, for every task.
pub struct FakeServer {
    /// The stop signal of every started task, by task id.
    stops: Mutex<HashMap<String, Arc<Notify>>>,
    /// Every cancel the server received, as `(org_id, task_id)`, in order.
    cancels: Mutex<Vec<(String, String)>>,
    /// The id of every task whose owner the server was asked about, in
    /// order.
    owner_checks: Mutex<Vec<String>>,
    /// When set, the server refuses every cancel with this detail and the
    /// task goes on running.
    cancel_refusal: Option<String>,
    /// The owner check's answer: whether the owner is effective, or the
    /// detail of a check that could not be made.
    owner_answer: Result<bool, String>,
}

impl FakeServer {
    fn build(cancel_refusal: Option<String>, owner_answer: Result<bool, String>) -> Arc<Self> {
        Arc::new(Self {
            stops: Mutex::new(HashMap::new()),
            cancels: Mutex::new(Vec::new()),
            owner_checks: Mutex::new(Vec::new()),
            cancel_refusal,
            owner_answer,
        })
    }

    /// A server that stops the task it is asked to cancel, and finds every
    /// owner effective.
    pub fn new() -> Arc<Self> {
        Self::build(None, Ok(true))
    }

    /// A server that refuses every cancel with `detail`.
    pub fn refusing_cancels(detail: &str) -> Arc<Self> {
        Self::build(Some(detail.to_string()), Ok(true))
    }

    /// A server that finds no owner effective, as after the owning
    /// practice is disabled.
    pub fn with_owner_not_effective() -> Arc<Self> {
        Self::build(None, Ok(false))
    }

    /// A server whose owner check cannot be made, failing with `detail`.
    pub fn with_failing_owner_check(detail: &str) -> Arc<Self> {
        Self::build(None, Err(detail.to_string()))
    }

    /// Start the downstream task `task_id`; it runs until it is cancelled.
    pub fn start(&self, task_id: &str) -> DownstreamTask {
        let stop = Arc::new(Notify::new());
        self.stops
            .lock()
            .expect("downstream tasks lock")
            .insert(task_id.to_string(), Arc::clone(&stop));
        DownstreamTask {
            handle: tokio::spawn(async move { stop.notified().await }),
        }
    }

    /// Every cancel the server received so far, as `(org_id, task_id)`.
    pub fn cancels(&self) -> Vec<(String, String)> {
        self.cancels.lock().expect("cancels lock").clone()
    }

    /// The id of every task whose owner the server was asked about so far.
    pub fn owner_checks(&self) -> Vec<String> {
        self.owner_checks.lock().expect("owner checks lock").clone()
    }
}

#[async_trait]
impl ServerHooks for FakeServer {
    async fn owner_is_effective(&self, task: &ScheduledTask) -> Result<bool, ServerHookError> {
        self.owner_checks.lock().expect("owner checks lock").push(task.id.clone());
        self.owner_answer.clone().map_err(ServerHookError::new)
    }

    async fn cancel_task(&self, org_id: &str, task_id: &str) -> Result<(), ServerHookError> {
        self.cancels
            .lock()
            .expect("cancels lock")
            .push((org_id.to_string(), task_id.to_string()));
        if let Some(detail) = &self.cancel_refusal {
            return Err(ServerHookError::new(detail));
        }
        if let Some(stop) = self.stops.lock().expect("downstream tasks lock").get(task_id) {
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
