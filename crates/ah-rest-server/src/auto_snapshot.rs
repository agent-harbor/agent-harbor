// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Automatic filesystem snapshot hooks.
//!
//! Milestone 6 requires taking a filesystem snapshot after every file edit and
//! after every terminal command execution. We reuse the same helper that backs
//! the `ah agent fs snapshot` CLI (`ah-snapshot-service::take_snapshot`) so the
//! logic lives in a lower-layer crate and can be shared by other entrypoints.

use ah_rest_api_contract::{Session, SessionEvent, SessionToolStatus};
use ah_snapshot_service::{SnapshotRequest, take_snapshot};
use anyhow::Result;
use tracing::{info, warn};

/// Return true when the incoming event should trigger an automatic snapshot.
pub fn should_snapshot(event: &SessionEvent) -> bool {
    match event {
        SessionEvent::FileEdit(_) => true,
        SessionEvent::ToolResult(_) => true,
        // Treat a terminal command that ends with a failure the same as success.
        SessionEvent::ToolUse(evt) => matches!(
            evt.status,
            SessionToolStatus::Completed | SessionToolStatus::Failed
        ),
        _ => false,
    }
}

/// Create a snapshot synchronously for the given event/session.
pub async fn create_snapshot(session: &Session, event: &SessionEvent) -> Result<()> {
    if !should_snapshot(event) {
        return Ok(());
    }

    if session.workspace.mount_path.is_empty() {
        warn!(
            session_id = %session.id,
            "Skipping auto snapshot because workspace path is missing"
        );
        return Ok(());
    }

    let label = build_label(session, event);
    let mut request = SnapshotRequest::from_workspace(&session.workspace.mount_path);
    request.label = Some(label.clone());

    let result = take_snapshot(request).await?;

    info!(
        session_id = %session.id,
        snapshot_id = %result.snapshot.id,
        label = %label,
        "Created auto filesystem snapshot"
    );

    Ok(())
}

fn build_label(session: &Session, event: &SessionEvent) -> String {
    match event {
        SessionEvent::FileEdit(edit) => format!("auto-fileedit-{}-{}", session.id, edit.timestamp),
        SessionEvent::ToolResult(tool) => format!("auto-tool-{}-{}", session.id, tool.timestamp),
        SessionEvent::ToolUse(tool) => format!("auto-tool-{}-{}", session.id, tool.timestamp),
        _ => format!("auto-{}", session.id),
    }
}
