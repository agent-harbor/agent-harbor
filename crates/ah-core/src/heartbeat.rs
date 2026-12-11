// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Heartbeat delivery system for periodic agent check-ins.
//!
//! Inspired by OpenClaw's heartbeat pattern: periodic agent invocations
//! with smart suppression of "all clear" results.

use crate::communication::{AgentStatusEvent, ChannelError, MessageId, Urgency};
use crate::status_reporter::StatusReporter;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use tracing::{debug, info, warn};

/// Result of a heartbeat check.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum HeartbeatResult {
    /// Everything is fine. Short summary (< 300 chars = suppressed).
    Ok(String),
    /// Something needs attention.
    Alert { message: String, urgency: Urgency },
    /// An error occurred during the check.
    Error(String),
}

/// Configuration for the heartbeat scheduler.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HeartbeatConfig {
    /// Interval between heartbeat checks, in seconds.
    #[serde(default = "default_interval_secs")]
    pub interval_secs: u64,
    /// Maximum length of "Ok" summary before it's treated as an alert.
    #[serde(default = "default_ok_max_len")]
    pub ok_max_len: usize,
    /// Whether heartbeat is enabled.
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_interval_secs() -> u64 {
    1800
} // 30 min
fn default_ok_max_len() -> usize {
    300
}
fn default_enabled() -> bool {
    true
}

impl Default for HeartbeatConfig {
    fn default() -> Self {
        Self {
            interval_secs: default_interval_secs(),
            ok_max_len: default_ok_max_len(),
            enabled: default_enabled(),
        }
    }
}

impl HeartbeatConfig {
    /// Return the interval as a `Duration`.
    pub fn interval(&self) -> Duration {
        Duration::from_secs(self.interval_secs)
    }
}

/// Heartbeat check function signature.
/// Implementations perform the actual check (query task state, etc.)
/// and return a HeartbeatResult.
pub type HeartbeatCheckFn = Box<dyn Fn() -> HeartbeatResult + Send + Sync>;

/// Scheduler that runs periodic heartbeat checks and delivers results.
pub struct HeartbeatScheduler {
    config: HeartbeatConfig,
    reporter: Arc<StatusReporter>,
    check_fn: HeartbeatCheckFn,
}

impl HeartbeatScheduler {
    /// Create a new heartbeat scheduler.
    pub fn new(
        config: HeartbeatConfig,
        reporter: Arc<StatusReporter>,
        check_fn: HeartbeatCheckFn,
    ) -> Self {
        Self {
            config,
            reporter,
            check_fn,
        }
    }

    /// Run the heartbeat loop. Blocks until the shutdown signal is received.
    pub async fn run(&self, mut shutdown: watch::Receiver<bool>) {
        if !self.config.enabled {
            info!("Heartbeat disabled");
            return;
        }

        let mut interval = tokio::time::interval(self.config.interval());
        interval.tick().await; // Skip immediate first tick

        loop {
            tokio::select! {
                _ = interval.tick() => {
                    self.run_check();
                }
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        info!("Heartbeat scheduler shutting down");
                        break;
                    }
                }
            }
        }
    }

    /// Run a single heartbeat check and deliver results.
    pub fn run_check(&self) -> Option<Result<MessageId, ChannelError>> {
        let result = (self.check_fn)();
        self.deliver(result)
    }

    /// Deliver a heartbeat result through channels with suppression.
    fn deliver(&self, result: HeartbeatResult) -> Option<Result<MessageId, ChannelError>> {
        match result {
            HeartbeatResult::Ok(summary) if summary.len() < self.config.ok_max_len => {
                // Suppressed -- "all clear" message is short enough to skip
                debug!(summary = %summary, "Heartbeat OK (suppressed)");
                None
            }
            HeartbeatResult::Ok(summary) => {
                // Long summary -- treat as informational, deliver through reporter
                debug!(
                    summary_len = summary.len(),
                    "Heartbeat OK (long, delivering)"
                );
                let event = AgentStatusEvent::Heartbeat { status: summary };
                self.reporter.report(&event)
            }
            HeartbeatResult::Alert { message, .. } => {
                warn!("Heartbeat alert: {message}");
                // Deliver alerts as Failed events to get High urgency routing
                let event = AgentStatusEvent::Failed {
                    task_id: "heartbeat".to_string(),
                    error: message,
                };
                self.reporter.report(&event)
            }
            HeartbeatResult::Error(detail) => {
                warn!("Heartbeat error: {detail}");
                // Deliver errors as Failed events to get High urgency routing
                let event = AgentStatusEvent::Failed {
                    task_id: "heartbeat".to_string(),
                    error: detail,
                };
                self.reporter.report(&event)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::communication::ChannelRouter;
    use crate::status_reporter::{NotificationPreferences, StatusReporter};

    fn test_reporter() -> Arc<StatusReporter> {
        let router = ChannelRouter::cli_only();
        Arc::new(StatusReporter::with_router(router))
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_heartbeat_ok_suppressed() {
        let reporter = test_reporter();
        let scheduler = HeartbeatScheduler::new(
            HeartbeatConfig::default(),
            reporter,
            Box::new(|| HeartbeatResult::Ok("All systems operational".to_string())),
        );

        let result = scheduler.run_check();
        assert!(result.is_none(), "Short OK summary should be suppressed");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_heartbeat_ok_long_delivered() {
        let reporter = test_reporter();
        // Create a summary longer than ok_max_len (300)
        let long_summary = "a".repeat(350);
        let summary_clone = long_summary.clone();
        let scheduler = HeartbeatScheduler::new(
            HeartbeatConfig::default(),
            reporter,
            Box::new(move || HeartbeatResult::Ok(summary_clone.clone())),
        );

        let result = scheduler.run_check();
        assert!(
            result.is_some(),
            "Long OK summary should be delivered, not suppressed"
        );
        assert!(result.unwrap().is_ok());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_heartbeat_alert_delivered() {
        let reporter = test_reporter();
        let scheduler = HeartbeatScheduler::new(
            HeartbeatConfig::default(),
            reporter,
            Box::new(|| HeartbeatResult::Alert {
                message: "Task stuck for 2 hours".to_string(),
                urgency: Urgency::High,
            }),
        );

        let result = scheduler.run_check();
        assert!(result.is_some(), "Alert should always be delivered");
        assert!(result.unwrap().is_ok());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_heartbeat_error_delivered() {
        let reporter = test_reporter();
        let scheduler = HeartbeatScheduler::new(
            HeartbeatConfig::default(),
            reporter,
            Box::new(|| HeartbeatResult::Error("Cannot reach task manager".to_string())),
        );

        let result = scheduler.run_check();
        assert!(result.is_some(), "Error should always be delivered");
        assert!(result.unwrap().is_ok());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_config_defaults() {
        let config = HeartbeatConfig::default();
        assert_eq!(config.interval_secs, 1800);
        assert_eq!(config.ok_max_len, 300);
        assert!(config.enabled);
        assert_eq!(config.interval(), Duration::from_secs(1800));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_config_custom_ok_max_len() {
        let config = HeartbeatConfig {
            ok_max_len: 50,
            ..Default::default()
        };
        let reporter = test_reporter();
        let scheduler = HeartbeatScheduler::new(
            config,
            reporter,
            // 60 chars > custom ok_max_len of 50
            Box::new(|| HeartbeatResult::Ok("a]".repeat(30))),
        );

        let result = scheduler.run_check();
        assert!(
            result.is_some(),
            "Summary exceeding custom ok_max_len should be delivered"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_heartbeat_ok_at_boundary_suppressed() {
        // Exactly at ok_max_len - 1 should be suppressed (< 300)
        let reporter = test_reporter();
        let summary = "x".repeat(299);
        let summary_clone = summary.clone();
        let scheduler = HeartbeatScheduler::new(
            HeartbeatConfig::default(),
            reporter,
            Box::new(move || HeartbeatResult::Ok(summary_clone.clone())),
        );

        let result = scheduler.run_check();
        assert!(
            result.is_none(),
            "Summary at 299 chars should be suppressed"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_heartbeat_ok_at_boundary_delivered() {
        // Exactly at ok_max_len (300) should NOT be suppressed (< 300 is false)
        let reporter = test_reporter();
        let summary = "x".repeat(300);
        let summary_clone = summary.clone();
        let scheduler = HeartbeatScheduler::new(
            HeartbeatConfig::default(),
            reporter,
            Box::new(move || HeartbeatResult::Ok(summary_clone.clone())),
        );

        let result = scheduler.run_check();
        assert!(
            result.is_some(),
            "Summary at exactly 300 chars should be delivered"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_config_serialization() {
        let config = HeartbeatConfig::default();
        let json = serde_json::to_string(&config).unwrap();
        let deserialized: HeartbeatConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.interval_secs, 1800);
        assert_eq!(deserialized.ok_max_len, 300);
        assert!(deserialized.enabled);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_config_deserialization_defaults() {
        let json = "{}";
        let config: HeartbeatConfig = serde_json::from_str(json).unwrap();
        assert_eq!(config.interval_secs, 1800);
        assert_eq!(config.ok_max_len, 300);
        assert!(config.enabled);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_heartbeat_result_serialization() {
        let ok = HeartbeatResult::Ok("all good".to_string());
        let json = serde_json::to_string(&ok).unwrap();
        assert!(json.contains("Ok"));

        let alert = HeartbeatResult::Alert {
            message: "stuck".to_string(),
            urgency: Urgency::High,
        };
        let json = serde_json::to_string(&alert).unwrap();
        assert!(json.contains("Alert"));
        assert!(json.contains("High"));

        let error = HeartbeatResult::Error("failure".to_string());
        let json = serde_json::to_string(&error).unwrap();
        assert!(json.contains("Error"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_suppressed_with_reporter_min_urgency() {
        // Even if the reporter has min_urgency set to High, a short Ok is suppressed
        // at the heartbeat level (never reaches the reporter).
        let prefs = NotificationPreferences {
            min_urgency: Some(Urgency::High),
            ..Default::default()
        };
        let router = ChannelRouter::cli_only();
        let reporter = Arc::new(StatusReporter::new(router, prefs));
        let scheduler = HeartbeatScheduler::new(
            HeartbeatConfig::default(),
            reporter,
            Box::new(|| HeartbeatResult::Ok("fine".to_string())),
        );

        let result = scheduler.run_check();
        assert!(
            result.is_none(),
            "Short OK is suppressed at heartbeat level, before reporter"
        );
    }

    /// `run` ("Run the heartbeat loop. Blocks until the shutdown signal is received."): an
    /// enabled scheduler runs one check per interval, the first one interval after it starts,
    /// until shutdown is signalled; a disabled one runs none. The paused tokio clock jumps from
    /// one timer to the next, so the intervals are exact and nothing waits in real time.
    #[tokio::test(start_paused = true)]
    #[serial_test::parallel(env)]
    async fn run_checks_once_per_interval_until_shutdown_and_never_when_disabled() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        const INTERVAL: Duration = Duration::from_secs(60);
        // Three and a half intervals: the checks due at 60 s, 120 s and 180 s come first.
        const SHUTDOWN_AFTER: Duration = Duration::from_secs(210);
        for (enabled, expected_checks) in [(true, 3), (false, 0)] {
            let checks = Arc::new(AtomicUsize::new(0));
            let counted = Arc::clone(&checks);
            let scheduler = HeartbeatScheduler::new(
                HeartbeatConfig {
                    interval_secs: INTERVAL.as_secs(),
                    enabled,
                    ..Default::default()
                },
                test_reporter(),
                Box::new(move || {
                    counted.fetch_add(1, Ordering::SeqCst);
                    HeartbeatResult::Ok(String::new())
                }),
            );
            let (shutdown_tx, shutdown_rx) = watch::channel(false);
            let started = tokio::time::Instant::now();
            let running = async {
                scheduler.run(shutdown_rx).await;
                started.elapsed()
            };
            let shutting_down = async {
                tokio::time::sleep(SHUTDOWN_AFTER).await;
                // `send` would fail once a disabled scheduler has returned and dropped its
                // receiver; `send_replace` does not.
                shutdown_tx.send_replace(true);
            };
            let (returned_after, ()) = tokio::join!(running, shutting_down);
            assert_eq!(
                checks.load(Ordering::SeqCst),
                expected_checks,
                "checks run with enabled = {enabled}"
            );
            if enabled {
                assert_eq!(
                    returned_after, SHUTDOWN_AFTER,
                    "returns when shutdown is signalled"
                );
            }
        }
    }
}
