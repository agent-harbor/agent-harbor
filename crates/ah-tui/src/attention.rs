// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The TUI's client attention reporter (UI-Broker M1a;
//! `specs/UI-Introspection-and-Steering-Broker.md` § Client Attention
//! Reports; `specs/Notification-Routing.md` § Whereabouts).
//!
//! While the dashboard runs it tells the server whether the user is at this
//! terminal: terminal focus (xterm focus reporting, which `terminal.rs`
//! enables) and the time of the last keystroke or mouse event. `visible` is
//! true while the dashboard runs. Reports go every
//! [`REPORT_EVERY`] and at once when focus changes; input moves
//! `last_input_at` at most once per [`INPUT_THROTTLE`]. On drop the report is
//! withdrawn.
//!
//! [`AttentionTracker`] decides *what* and *when*; it is pure and unit-tested.
//! [`AttentionReporter`] runs it on a task and sends through [`AttentionApi`].

use ah_rest_api_contract::client_attention::{AttentionSurface, ClientAttentionReport};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

/// How often a report is resent (spec: 20 s).
pub const REPORT_EVERY: Duration = Duration::from_secs(20);
/// The least time between two input-driven reports (spec: 5 s).
pub const INPUT_THROTTLE: Duration = Duration::from_secs(5);

/// How the reporter reaches the server.
#[async_trait]
pub trait AttentionApi: Send + Sync {
    async fn report_attention(
        &self,
        client_id: &str,
        report: &ClientAttentionReport,
    ) -> Result<(), String>;
    async fn withdraw_attention(&self, client_id: &str) -> Result<(), String>;
}

#[async_trait]
impl AttentionApi for ah_rest_client::RestClient {
    async fn report_attention(
        &self,
        client_id: &str,
        report: &ClientAttentionReport,
    ) -> Result<(), String> {
        self.put_client_attention(client_id, report)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    async fn withdraw_attention(&self, client_id: &str) -> Result<(), String> {
        self.delete_client_attention(client_id).await.map_err(|e| e.to_string())
    }
}

/// Decides what this terminal reports and when.
#[derive(Debug, Clone)]
pub struct AttentionTracker {
    device_id: String,
    focused: bool,
    last_input: DateTime<Utc>,
    last_reported_input: DateTime<Utc>,
    last_sent: Option<DateTime<Utc>>,
}

impl AttentionTracker {
    /// A tracker that starts focused: a dashboard just started was started by
    /// someone at it, and a terminal without focus reporting never says
    /// otherwise.
    pub fn new(device_id: impl Into<String>, now: DateTime<Utc>) -> Self {
        Self {
            device_id: device_id.into(),
            focused: true,
            last_input: now,
            last_reported_input: now,
            last_sent: None,
        }
    }

    /// Terminal focus changed. Returns whether to report now. Gaining focus
    /// counts as input.
    pub fn on_focus(&mut self, focused: bool, now: DateTime<Utc>) -> bool {
        if focused {
            self.last_input = now;
        }
        let changed = focused != self.focused;
        self.focused = focused;
        changed || focused
    }

    /// A keystroke or mouse event. Returns whether to report now.
    pub fn on_input(&mut self, now: DateTime<Utc>) -> bool {
        self.last_input = now;
        let throttle = chrono::Duration::from_std(INPUT_THROTTLE).unwrap_or_default();
        now - self.last_reported_input >= throttle
    }

    /// Whether the periodic report is due.
    pub fn due(&self, now: DateTime<Utc>) -> bool {
        let every = chrono::Duration::from_std(REPORT_EVERY).unwrap_or_default();
        self.last_sent.is_none_or(|sent| now - sent >= every)
    }

    /// The report to send now; marks it sent.
    pub fn report(&mut self, now: DateTime<Utc>) -> ClientAttentionReport {
        self.last_sent = Some(now);
        self.last_reported_input = self.last_input;
        ClientAttentionReport {
            device_id: self.device_id.clone(),
            device_label: None,
            surface: AttentionSurface::Tui,
            front_end_id: "ah-tui".to_string(),
            visible: true,
            focused: self.focused,
            last_input_at: Some(self.last_input),
            locked: None,
            push_subscription_id: None,
        }
    }
}

enum Signal {
    Focus(bool),
    Input,
}

/// Reports on a background task until dropped; then withdraws.
pub struct AttentionReporter {
    tx: Option<mpsc::UnboundedSender<Signal>>,
}

impl AttentionReporter {
    /// Start reporting through `api` under a fresh client id and this
    /// install's device id. Needs a tokio runtime.
    pub fn spawn(api: Arc<dyn AttentionApi>) -> Self {
        let (tx, mut rx) = mpsc::unbounded_channel::<Signal>();
        let client_id = format!("tui-{}", uuid::Uuid::new_v4());
        let mut tracker = AttentionTracker::new(device_id(), Utc::now());
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(REPORT_EVERY);
            loop {
                let send = tokio::select! {
                    _ = ticker.tick() => tracker.due(Utc::now()),
                    signal = rx.recv() => match signal {
                        Some(Signal::Focus(f)) => tracker.on_focus(f, Utc::now()),
                        Some(Signal::Input) => tracker.on_input(Utc::now()),
                        None => break,
                    },
                };
                if send {
                    let report = tracker.report(Utc::now());
                    // Advisory: a failed report is dropped, the next tries again.
                    let _ = api.report_attention(&client_id, &report).await;
                }
            }
            let _ = api.withdraw_attention(&client_id).await;
        });
        Self { tx: Some(tx) }
    }

    /// Terminal focus changed.
    pub fn focus(&self, focused: bool) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Signal::Focus(focused));
        }
    }

    /// A keystroke or mouse event.
    pub fn input(&self) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Signal::Input);
        }
    }
}

impl Drop for AttentionReporter {
    fn drop(&mut self) {
        // Closing the channel ends the task, which withdraws the report.
        self.tx.take();
    }
}

/// This install's device id: a random id kept in the TUI's state directory
/// (`$XDG_STATE_HOME/agent-harbor/attention-device-id`, else
/// `~/.local/state/…`, `%LOCALAPPDATA%` on Windows). A fresh one when the
/// directory cannot be written: the device then counts as new each run.
pub fn device_id() -> String {
    let dir = std::env::var_os("XDG_STATE_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from))
        .or_else(|| {
            std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/state"))
        })
        .map(|d| d.join("agent-harbor"));
    let fresh = || uuid::Uuid::new_v4().to_string();
    let Some(dir) = dir else { return fresh() };
    let path = dir.join("attention-device-id");
    if let Ok(existing) = std::fs::read_to_string(&path) {
        let existing = existing.trim();
        if !existing.is_empty() && existing.len() <= 64 {
            return existing.to_string();
        }
    }
    let id = fresh();
    let _ = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(&path, &id));
    id
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + secs, 0).unwrap()
    }

    #[test]
    fn first_report_is_due_and_focused() {
        let mut t = AttentionTracker::new("dev", at(0));
        assert!(t.due(at(0)));
        let r = t.report(at(0));
        assert_eq!(
            (r.surface, r.front_end_id.as_str(), r.visible, r.focused),
            (AttentionSurface::Tui, "ah-tui", true, true)
        );
        assert!(!t.due(at(10)));
        assert!(t.due(at(20)));
    }

    #[test]
    fn focus_changes_report_at_once_and_focus_gain_counts_as_input() {
        let mut t = AttentionTracker::new("dev", at(0));
        t.report(at(0));
        assert!(t.on_focus(false, at(3)));
        assert!(!t.report(at(3)).focused);
        assert!(!t.on_focus(false, at(4)), "no change, no report");
        assert!(t.on_focus(true, at(9)));
        let r = t.report(at(9));
        assert!(r.focused);
        assert_eq!(r.last_input_at, Some(at(9)));
    }

    #[test]
    fn input_is_throttled() {
        let mut t = AttentionTracker::new("dev", at(0));
        t.report(at(0));
        assert!(!t.on_input(at(2)));
        assert!(t.on_input(at(6)));
        assert_eq!(t.report(at(6)).last_input_at, Some(at(6)));
        assert!(!t.on_input(at(8)));
    }
}
