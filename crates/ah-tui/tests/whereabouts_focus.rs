// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Notification-Routing A.10a: the TUI's client attention reporter turns
//! terminal focus events and keystrokes into reports
//! (`specs/UI-Introspection-and-Steering-Broker.md` § Client Attention
//! Reports). Verification entry `tui_reports_terminal_focus`.
//!
//! **The one substitute:** the transport is a recording stand-in for the two
//! REST calls, because this checks what the reporter task sends and when.
//! That the server turns those reports into "at the screen" is
//! `crates/ah-rest-server/tests/notification_whereabouts.rs`, against the
//! real server. The reporter task itself is the production code.

use ah_rest_api_contract::client_attention::{AttentionSurface, ClientAttentionReport};
use ah_tui::attention::{AttentionApi, AttentionReporter};
use async_trait::async_trait;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Default)]
struct Recorder {
    reports: Mutex<Vec<(String, ClientAttentionReport)>>,
    withdrawn: Mutex<Vec<String>>,
}

#[async_trait]
impl AttentionApi for Recorder {
    async fn report_attention(
        &self,
        client_id: &str,
        report: &ClientAttentionReport,
    ) -> Result<(), String> {
        self.reports.lock().unwrap().push((client_id.to_string(), report.clone()));
        Ok(())
    }
    async fn withdraw_attention(&self, client_id: &str) -> Result<(), String> {
        self.withdrawn.lock().unwrap().push(client_id.to_string());
        Ok(())
    }
}

async fn settle() {
    tokio::time::sleep(Duration::from_millis(100)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn tui_reports_terminal_focus() {
    let state = tempfile::tempdir().unwrap();
    // This test binary holds one test, so it owns the process environment.
    std::env::set_var("XDG_STATE_HOME", state.path());
    let recorder = Arc::new(Recorder::default());
    let reporter = AttentionReporter::spawn(recorder.clone() as Arc<dyn AttentionApi>);
    settle().await;

    // The first report goes at once, focused.
    let reports = recorder.reports.lock().unwrap().clone();
    assert_eq!(reports.len(), 1);
    let (client, first) = &reports[0];
    assert!(client.starts_with("tui-"));
    assert_eq!(first.surface, AttentionSurface::Tui);
    assert_eq!(first.front_end_id, "ah-tui");
    assert!(first.visible && first.focused);

    // Focus lost: reported at once.
    reporter.focus(false);
    settle().await;
    assert!(!recorder.reports.lock().unwrap().last().unwrap().1.focused);

    // A keystroke within the throttle sends nothing new.
    let before = recorder.reports.lock().unwrap().len();
    reporter.input();
    settle().await;
    assert_eq!(recorder.reports.lock().unwrap().len(), before);

    // Focus regained: reported at once, and it counts as input.
    reporter.focus(true);
    settle().await;
    let last = recorder.reports.lock().unwrap().last().unwrap().1.clone();
    assert!(last.focused);
    assert!(last.last_input_at >= first.last_input_at);

    // The device id is kept in the state directory and reused.
    let stored =
        std::fs::read_to_string(state.path().join("agent-harbor/attention-device-id")).unwrap();
    assert_eq!(stored.trim(), first.device_id);

    // Dropping the reporter withdraws the report.
    drop(reporter);
    settle().await;
    assert_eq!(
        recorder.withdrawn.lock().unwrap().as_slice(),
        std::slice::from_ref(client)
    );
}
