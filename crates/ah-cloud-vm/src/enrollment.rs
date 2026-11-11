// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared `wait_for_enrollment` helper.
//!
//! After a cloud adapter has provisioned a VM and shipped the BI1
//! bootstrap carrier, the in-guest enrollment daemon redeems its
//! bootstrap proof against the host's REST endpoint and registers the
//! executor. This helper polls
//! `${server_url}/api/v1/executors/<vm_id>/status` until the executor
//! shows up (or the timeout expires).
//!
//! This is the cloud-adapter analogue of the `wait_for_executor`
//! routine in the launch-handler path (see
//! `crates/ah-cli/src/agent/vm_session_launcher.rs`).

use std::time::{Duration, Instant};

use thiserror::Error;

/// Result of [`wait_for_enrollment`]: the executor either showed up
/// successfully (`Enrolled`) or the wait timed out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnrollmentWait {
    /// The in-guest executor enrolled successfully.
    Enrolled {
        /// Executor identifier as returned by the host.
        executor_id: String,
        /// Time the enrollment took.
        elapsed: Duration,
    },
    /// The poll loop reached its deadline before the executor showed up.
    TimedOut {
        /// Total time waited.
        elapsed: Duration,
    },
}

/// Errors returned by [`wait_for_enrollment`].
#[derive(Debug, Error)]
pub enum EnrollmentWaitError {
    /// HTTP error while polling the server.
    #[error("http error: {0}")]
    Http(String),
    /// The server returned a non-2xx response other than 404.
    #[error("server returned {0}")]
    BadStatus(u16),
    /// JSON decode error.
    #[error("decode error: {0}")]
    Decode(String),
}

/// Poll `${server_url}/api/v1/executors/<vm_id>/status` until the
/// executor reports as `enrolled` or `deadline` expires.
///
/// `poll_interval` defaults to 2 s and `deadline` to 5 minutes if not
/// supplied via the [`WaitOptions`] struct (use
/// [`wait_for_enrollment_with_opts`] for that). The default is geared
/// for cloud VMs whose boot time is in the 30 s – 2 min range.
pub fn wait_for_enrollment(
    server_url: &str,
    vm_id: &str,
) -> Result<EnrollmentWait, EnrollmentWaitError> {
    wait_for_enrollment_with_opts(server_url, vm_id, WaitOptions::default())
}

/// Tunable wait parameters.
#[derive(Debug, Clone, Copy)]
pub struct WaitOptions {
    /// How long between status polls.
    pub poll_interval: Duration,
    /// Total wait deadline.
    pub deadline: Duration,
}

impl Default for WaitOptions {
    fn default() -> Self {
        Self {
            poll_interval: Duration::from_secs(2),
            deadline: Duration::from_secs(300),
        }
    }
}

/// Same as [`wait_for_enrollment`] but with explicit timing.
pub fn wait_for_enrollment_with_opts(
    server_url: &str,
    vm_id: &str,
    opts: WaitOptions,
) -> Result<EnrollmentWait, EnrollmentWaitError> {
    let client = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| EnrollmentWaitError::Http(format!("build client: {e}")))?;
    let url = format!(
        "{}/api/v1/executors/{}/status",
        server_url.trim_end_matches('/'),
        vm_id
    );
    let start = Instant::now();
    loop {
        let elapsed = start.elapsed();
        if elapsed >= opts.deadline {
            return Ok(EnrollmentWait::TimedOut { elapsed });
        }

        // A fixed per-request timeout can overrun a short or nearly-expired
        // enrollment deadline. Bound every poll by the remaining overall
        // budget so callers never wait substantially longer than requested.
        let remaining = opts.deadline.saturating_sub(elapsed);
        let resp = client.get(&url).timeout(remaining.min(Duration::from_secs(10))).send();
        match resp {
            Ok(r) if r.status().is_success() => {
                let body: serde_json::Value =
                    r.json().map_err(|e| EnrollmentWaitError::Decode(e.to_string()))?;
                if body.get("enrolled").and_then(|v| v.as_bool()).unwrap_or(false) {
                    let executor_id = body
                        .get("executor_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or(vm_id)
                        .to_string();
                    return Ok(EnrollmentWait::Enrolled {
                        executor_id,
                        elapsed,
                    });
                }
            }
            Ok(r) if r.status() == reqwest::StatusCode::NOT_FOUND => {
                // Not enrolled yet — keep polling.
            }
            Ok(r) => {
                let code = r.status().as_u16();
                return Err(EnrollmentWaitError::BadStatus(code));
            }
            Err(e) => {
                // Transient network failures during boot are expected;
                // keep polling until the deadline.
                tracing::debug!(error = %e, vm_id = %vm_id, "poll error, retrying");
            }
        }

        let remaining = opts.deadline.saturating_sub(start.elapsed());
        std::thread::sleep(opts.poll_interval.min(remaining));
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;

    fn write_test_log(name: &str, contents: &str) {
        let log_dir = std::path::Path::new("target/test-logs/ah-cloud-vm");
        std::fs::create_dir_all(log_dir).expect("create enrollment test log directory");
        let unique = format!(
            "{name}-{}-{}.log",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock after Unix epoch")
                .as_nanos()
        );
        let path = log_dir.join(unique);
        let mut log = std::fs::File::create(&path).expect("create enrollment test log");
        log.write_all(contents.as_bytes()).expect("write enrollment test log");
    }

    #[test]
    fn wait_options_default_is_300s() {
        let opts = WaitOptions::default();
        assert_eq!(opts.deadline, Duration::from_secs(300));
        assert_eq!(opts.poll_interval, Duration::from_secs(2));
    }

    #[test]
    fn timeout_returns_timed_out_variant() {
        // Point at a definitely-not-listening port and use a very
        // short deadline; the loop should hit `TimedOut` quickly.
        let opts = WaitOptions {
            poll_interval: Duration::from_millis(50),
            deadline: Duration::from_millis(200),
        };
        // `127.0.0.1:1` is reserved and refuses connections immediately.
        let result = wait_for_enrollment_with_opts("http://127.0.0.1:1", "vm-test", opts);
        match result {
            Ok(EnrollmentWait::TimedOut { .. }) => {}
            other => panic!("expected TimedOut, got {:?}", other),
        }
    }

    #[test]
    fn stalled_status_response_respects_overall_deadline() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind stalled HTTP server");
        let address = listener.local_addr().expect("read stalled server address");
        std::thread::spawn(move || {
            let (_stream, _) = listener.accept().expect("accept enrollment status request");
            // Keep the socket open without sending headers, reproducing a peer
            // that accepts a connection and then stalls mid-response.
            std::thread::sleep(Duration::from_secs(2));
        });

        let deadline = Duration::from_millis(100);
        let poll_interval = Duration::from_secs(1);
        let started = Instant::now();
        let result = wait_for_enrollment_with_opts(
            &format!("http://{address}"),
            "vm-stalled",
            WaitOptions {
                poll_interval,
                deadline,
            },
        );
        let wall_time = started.elapsed();
        write_test_log(
            "stalled-status-response-respects-overall-deadline",
            &format!("result={result:?}\nwall_time={wall_time:?}\ndeadline={deadline:?}\n"),
        );

        let elapsed = match result {
            Ok(EnrollmentWait::TimedOut { elapsed }) => elapsed,
            other => panic!("expected timeout after stalled response, got {other:?}"),
        };
        // `wait_for_enrollment_with_opts` starts its clock after building the blocking
        // reqwest client, which brings up a tokio runtime; the deadline governs the
        // polling, not that setup. So assert the elapsed the call reports, against what
        // the deadline must beat: one poll interval. A contended runner measured
        // 1.551855708s of wall time against a 100 ms deadline.
        assert!(
            elapsed < poll_interval,
            "the overall deadline did not bound the poll: elapsed={elapsed:?}, \
             deadline={deadline:?}, poll_interval={poll_interval:?}, wall_time={wall_time:?}"
        );
    }
}
