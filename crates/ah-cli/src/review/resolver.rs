// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `--loop smart` conflict resolver, launched as a session of the review's
//! workflow task.
//!
//! When `ah review merge --loop smart` stops on a conflict between two
//! reviewers' fixes, an agent resolves it in the coordinator worktree and the
//! resolution is verified before it lands (`super::conflict`). That agent used
//! to be a process `ah review` launched itself, beside the reviewers it also
//! launched itself. Now every agent a review run starts is a session the daemon
//! launches through the orchestration SDK: the merge runs under the run's
//! workflow task (the loop invokes it with the task's `AH_SDK_*` environment),
//! and the resolver is a sub-session of that task, started by the daemon in the
//! coordinator worktree — which the server accepts only because it is a git
//! worktree of the task's own repository — with the task's launch envelope (the
//! operator's sandbox, home isolation and account).
//!
//! Outside a workflow task there is no SDK to spawn the resolver through, so
//! `--loop smart` is refused there rather than quietly behaving as `rigid`;
//! `ah review merge` on its own stays `rigid` by default, as it always was.

use std::path::Path;
use std::time::Duration;

use anyhow::Context as _;
use serde_json::{Value, json};

use super::conflict::{ReviewConflictRequest, ReviewConflictResolverAgent};

/// The SDK credentials a workflow task's scripts — and the commands they run —
/// inherit (`crates/ah-cli/src/exec_cmd.rs`, `ExecContext::node_command`).
#[derive(Clone, Debug)]
pub(crate) struct WorkflowSdk {
    base_url: String,
    token: String,
    task_id: String,
}

impl WorkflowSdk {
    /// The workflow task this process runs under, or `None` outside one.
    pub(crate) fn from_env() -> Option<Self> {
        let read = |name: &str| {
            std::env::var(name)
                .ok()
                .map(|value| value.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        Some(Self {
            base_url: read("AH_SDK_BASE_URL")?.trim_end_matches('/').to_string(),
            token: read("AH_SDK_TOKEN")?,
            task_id: read("AH_TASK_ID")?,
        })
    }
}

/// How often the resolver's session record is polled.
const POLL_INTERVAL: Duration = Duration::from_millis(500);

/// How long a resolver session may run before it is cancelled and the merge
/// falls back to `rigid`'s outcome (`--resolver-timeout`).
///
/// Generous on purpose: a resolution is one merge's worth of editing plus
/// whatever the agent runs to convince itself, and cutting a working resolver
/// off costs the operator a conflict they then settle by hand. The bound exists
/// for the session that never ends — a wedged agent, a lost daemon event — which
/// without it held `ah review merge`, and with it the whole review run, for
/// ever.
pub(crate) const DEFAULT_RESOLVER_TIMEOUT: Duration = Duration::from_secs(60 * 60);

/// Parse a `--resolver-timeout`: `90s`, `45m`, `2h`, or a bare number of
/// seconds. Zero is refused — it would cancel every resolver at launch.
pub(crate) fn parse_resolver_timeout(value: &str) -> Result<Duration, String> {
    let value = value.trim();
    let (number, unit) = match value.char_indices().last() {
        Some((at, 's')) => (&value[..at], 1),
        Some((at, 'm')) => (&value[..at], 60),
        Some((at, 'h')) => (&value[..at], 60 * 60),
        _ => (value, 1),
    };
    let seconds = number
        .trim()
        .parse::<u64>()
        .ok()
        .and_then(|number| number.checked_mul(unit))
        .filter(|seconds| *seconds > 0)
        .ok_or_else(|| {
            format!("invalid resolver timeout {value:?}: expected e.g. 90s, 45m, 2h, or seconds")
        })?;
    Ok(Duration::from_secs(seconds))
}

/// Session statuses that end a session.
const TERMINAL: [&str; 11] = [
    "completed",
    "succeeded",
    "done",
    "finished",
    "reclaimed",
    "failed",
    "error",
    "cancelled",
    "stopped",
    "interrupted",
    "timed_out",
];

/// Statuses that end a session successfully.
const SUCCEEDED: [&str; 5] = ["completed", "succeeded", "done", "finished", "reclaimed"];

/// A resolver agent the daemon launches as a sub-session of the review's task.
pub(crate) struct SdkConflictResolver {
    sdk: WorkflowSdk,
    /// The agent, as the SDK names one: the operator's `--agent`, and `--model`
    /// when one was given.
    agent: Value,
    http: reqwest::Client,
    /// How long the resolver session may run before it is cancelled.
    timeout: Duration,
    /// How often its session record is read.
    poll: Duration,
}

impl SdkConflictResolver {
    pub(crate) fn new(
        sdk: WorkflowSdk,
        agent: &str,
        model: Option<&str>,
        timeout: Duration,
    ) -> anyhow::Result<Self> {
        let agent = match model {
            Some(model) => json!({ "agent": agent, "model": model }),
            None => json!(agent),
        };
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .context("build the SDK client for the conflict resolver")?;
        Ok(Self {
            sdk,
            agent,
            http,
            timeout,
            poll: POLL_INTERVAL,
        })
    }

    async fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
    ) -> anyhow::Result<Value> {
        let url = format!("{}{path}", self.sdk.base_url);
        let mut request = self
            .http
            .request(method, &url)
            .header("Authorization", format!("AhSdkToken {}", self.sdk.token));
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request.send().await.with_context(|| format!("request {url}"))?;
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        if !status.is_success() {
            anyhow::bail!("{url} answered {status}: {}", text.trim());
        }
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&text).with_context(|| format!("{url} answered unreadable JSON"))
    }

    /// Cancel a resolver session that ran out of time. Best-effort: a failure is
    /// part of the error the caller reports, never a reason to keep waiting.
    async fn cancel(&self, session_id: &str) -> anyhow::Result<()> {
        self.request(
            reqwest::Method::DELETE,
            &format!("/sessions/{session_id}"),
            None,
        )
        .await
        .map(|_| ())
    }
}

#[async_trait::async_trait]
impl ReviewConflictResolverAgent for SdkConflictResolver {
    async fn launch(
        &self,
        request: &ReviewConflictRequest,
        prompt_file: &Path,
    ) -> anyhow::Result<()> {
        let prompt = std::fs::read_to_string(prompt_file).with_context(|| {
            format!(
                "read the conflict resolver's prompt {}",
                prompt_file.display()
            )
        })?;
        let worktree =
            std::fs::canonicalize(&request.worktree).unwrap_or_else(|_| request.worktree.clone());
        let spawned = self
            .request(
                reqwest::Method::POST,
                &format!("/tasks/{}/sub-sessions", self.sdk.task_id),
                Some(&json!({
                    "role": "coordinator",
                    "agent": self.agent,
                    "prompt": prompt,
                    "workspace": { "path": worktree },
                    "metadata": {
                        "phase": "review-conflict",
                        "coordinatorBranch": request.coordinator_branch,
                        "conflictedReviewer": request.conflicted_reviewer,
                    },
                })),
            )
            .await
            .context("spawn the conflict resolver's session")?;
        let session_id = spawned
            .get("id")
            .and_then(Value::as_str)
            .context("the resolver's session was spawned without an id")?
            .to_string();
        println!(
            "conflict resolver: session {session_id} in {}",
            worktree.display()
        );
        let deadline = tokio::time::Instant::now() + self.timeout;
        loop {
            if tokio::time::Instant::now() >= deadline {
                // The caller treats an `Err` as a failed launch: it refuses the
                // resolution and falls back to `rigid`'s outcome, handing the
                // conflict to the operator — which is the right end for a
                // resolver that never finished.
                let cancelled = match self.cancel(&session_id).await {
                    Ok(()) => "cancelled it".to_string(),
                    Err(error) => format!(
                        "cancelling it failed ({error:#}); stop it with \
                         `ah session cancel {session_id}`"
                    ),
                };
                anyhow::bail!(
                    "the conflict resolver's session {session_id} did not finish within {}s; {cancelled}",
                    self.timeout.as_secs()
                );
            }
            let session = self
                .request(
                    reqwest::Method::GET,
                    &format!("/sessions/{session_id}"),
                    None,
                )
                .await
                .context("read the conflict resolver's session")?;
            let status = session
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_ascii_lowercase();
            if TERMINAL.contains(&status.as_str()) {
                if SUCCEEDED.contains(&status.as_str()) {
                    return Ok(());
                }
                anyhow::bail!("the conflict resolver's session {session_id} ended {status}");
            }
            tokio::time::sleep(
                self.poll.min(deadline.saturating_duration_since(tokio::time::Instant::now())),
            )
            .await;
        }
    }

    fn describe(&self) -> String {
        format!(
            "a {} session of the review's workflow task, in the coordinator worktree",
            self.agent
                .get("agent")
                .and_then(Value::as_str)
                .or_else(|| self.agent.as_str())
                .unwrap_or("resolver")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    use axum::Router;
    use axum::extract::{Path as UrlPath, State};
    use axum::routing::{get, post};

    /// A workflow task's SDK whose resolver session never ends, recording what
    /// it is asked: the session's status is `running` until it is cancelled.
    async fn sdk_with_a_wedged_resolver() -> (WorkflowSdk, Arc<Mutex<Vec<String>>>) {
        let calls = Arc::new(Mutex::new(Vec::<String>::new()));
        let app = Router::new()
            .route(
                "/tasks/:task/sub-sessions",
                post(|State(calls): State<Arc<Mutex<Vec<String>>>>| async move {
                    calls.lock().expect("calls").push("spawn".to_string());
                    axum::Json(json!({ "id": "resolver-1" }))
                }),
            )
            .route(
                "/sessions/:id",
                get(
                    |State(calls): State<Arc<Mutex<Vec<String>>>>, UrlPath(id): UrlPath<String>| async move {
                        let cancelled = calls
                            .lock()
                            .expect("calls")
                            .contains(&format!("cancel {id}"));
                        axum::Json(json!({ "status": if cancelled { "cancelled" } else { "running" } }))
                    },
                )
                .delete(
                    |State(calls): State<Arc<Mutex<Vec<String>>>>, UrlPath(id): UrlPath<String>| async move {
                        calls.lock().expect("calls").push(format!("cancel {id}"));
                        axum::http::StatusCode::NO_CONTENT
                    },
                ),
            )
            .with_state(Arc::clone(&calls));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve");
        });
        (
            WorkflowSdk {
                base_url: format!("http://{address}"),
                token: "test-token".to_string(),
                task_id: "task-1".to_string(),
            },
            calls,
        )
    }

    /// A resolver session that never ends used to hold `ah review merge` — and
    /// with it the whole review run — for ever. Now the wait is bounded: past
    /// the timeout the session is cancelled and `launch` fails, which is the
    /// failure path the conflict loop already falls back to `rigid` on.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_resolver_that_never_finishes_is_cancelled_at_the_timeout() {
        let (sdk, calls) = sdk_with_a_wedged_resolver().await;
        let mut resolver =
            SdkConflictResolver::new(sdk, "claude", None, Duration::from_millis(300))
                .expect("resolver");
        resolver.poll = Duration::from_millis(20);
        let dir = tempfile::tempdir().expect("temp dir");
        let prompt = dir.path().join("prompt.md");
        std::fs::write(&prompt, "resolve it").expect("prompt");
        let request = ReviewConflictRequest {
            coordinator_branch: "ah-review/run".to_string(),
            worktree: dir.path().to_path_buf(),
            conflicted_reviewer: "security".to_string(),
            conflicted_branch: "ah-review-security-run".to_string(),
            conflicts: vec!["src/lib.rs".to_string()],
            merged: Vec::new(),
        };

        let started = std::time::Instant::now();
        let error =
            tokio::time::timeout(Duration::from_secs(10), resolver.launch(&request, &prompt))
                .await
                .expect("the resolver wait must be bounded")
                .expect_err("a resolver that never finishes is a failed launch");
        assert!(started.elapsed() >= Duration::from_millis(300));
        let message = format!("{error:#}");
        assert!(
            message.contains("resolver-1") && message.contains("did not finish within"),
            "{message}"
        );
        assert!(message.contains("cancelled it"), "{message}");
        assert_eq!(
            calls.lock().expect("calls").clone(),
            vec!["spawn".to_string(), "cancel resolver-1".to_string()]
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn resolver_timeouts_parse_in_the_units_an_operator_writes() {
        assert_eq!(parse_resolver_timeout("90s"), Ok(Duration::from_secs(90)));
        assert_eq!(
            parse_resolver_timeout("45m"),
            Ok(Duration::from_secs(45 * 60))
        );
        assert_eq!(
            parse_resolver_timeout("2h"),
            Ok(Duration::from_secs(2 * 3600))
        );
        assert_eq!(parse_resolver_timeout("600"), Ok(Duration::from_secs(600)));
        for bad in ["", "0", "0m", "-5", "1d", "h", "1.5h"] {
            assert!(
                parse_resolver_timeout(bad).is_err(),
                "{bad:?} must be refused"
            );
        }
    }
}
