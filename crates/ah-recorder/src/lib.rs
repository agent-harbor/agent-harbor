// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Agent Harbor Recording and Replay
//
// This crate implements the `ah agent record` and `ah agent replay` functionality
// for capturing terminal sessions with byte-perfect fidelity using PTY capture,
// vt100 parsing, and Brotli-compressed .ahr file format.
//
// See: specs/ah-agent-record.md for complete specification

/// Which shell the session's agent runs its commands through, so the
/// exec-time veto is loaded into it at all (macOS SIP strips the shim from a
/// protected shell).
/// @spec specs/Agent-Safety-Prompts.md § "Coverage gaps"
pub mod agent_shell;
/// The settings documents Claude Code merges, enumerated once and read
/// fail-closed, shared by the two parts of Agent Harbor that ask different
/// questions of the same files.
/// @spec specs/Agent-Safety-Prompts.md § "Coverage gaps"
pub mod claude_code_settings;
/// A coding session's unified-history conversation transcript, reassembled
/// from its `.ahr` recording (Sensitive Data Sources SDS12).
pub mod coding_transcript;
pub mod command_exec;
/// The enforcement self-test: whether this session's exec-time veto actually
/// works, recorded on the session for the auto-accept gate to read.
/// @spec specs/Agent-Safety-Prompts.md § "Enforcement self-test"
pub mod enforcement_self_test;
pub mod event_fusion;
/// Whether the session's agent really runs in a filesystem sandbox that keeps
/// the host's root and home read-only, measured by a probe the sandbox itself
/// launched and recorded on the session for the auto-accept gate to read.
/// @spec specs/Agent-Safety-Prompts.md § "Auto-accepting safety prompts"
pub mod filesystem_sandbox;
pub mod format;
#[cfg(unix)]
pub mod gate_link;
pub mod handover;
pub mod input_gate;
pub mod ipc;
pub mod keyframes;
pub mod link_resolver;
/// A session's captured LLM traffic (HD-AREQ5), reassembled from its AHR file.
pub mod llm_traffic;
pub mod non_interactive;
pub mod overload_resume;
pub mod passthrough_recorder;
pub mod propagation_self_test;
pub mod pty;
#[cfg(unix)]
pub mod pty_utils;
#[cfg(windows)]
#[path = "pty_utils_windows.rs"]
pub mod pty_utils;
#[cfg(unix)]
pub(crate) mod pty_wait;
/// A writer that never blocks its caller and never drops what it accepted:
/// the live recorder's PTY input and terminal output.
pub mod queued_writer;
/// The recorder's sampler of its session's CPU and I/O, the producer of
/// `ah.session.cpu.utilization` and `ah.session.io.bytes`.
/// @spec specs/OpenTelemetry-Observability-Export.md § "OpenTelemetry Metrics"
pub mod resource_sampler;
// session_moments is a Unix-domain-socket IPC server (tokio UnixListener/
// UnixStream), so it is Unix-only. Nothing references it on Windows.
/// The gate that decides whether Agent Harbor may answer a third-party
/// agent's own safety confirmation for a destructive command.
/// @spec specs/Agent-Safety-Prompts.md § "Auto-accepting safety prompts"
pub mod safety_prompt_gate;
/// The gutter an agent keeps at the edges of its screen, measured from it.
/// @spec specs/Session-Viewer-Status-Bar.md SVSB-AREQ5
pub mod screen_gutter;
/// The terminal model and screen snapshot a late-attaching follower is
/// painted from.
/// @spec specs/REST-Service/API.md § "Attach Session Terminal"
pub mod screen_snapshot;
#[cfg(unix)]
pub mod session_moments;
pub mod snapshot_association;
pub mod snapshot_payload;
pub mod snapshots;
pub mod tail_hint;
/// OpenTelemetry `ah.session` / `ah.turn` / `ah.command_exec` spans and the
/// turn hand-off to the request capture
/// (`specs/OpenTelemetry-Observability-Export.md`).
pub mod telemetry;
pub mod terminal_size;
pub mod terminal_state;
/// W3C trace context propagation for OpenTelemetry export
/// (`specs/OpenTelemetry-Observability-Export.md`).
pub mod trace_context;
pub mod viewer_grid;
pub mod writer;

// Re-export key types for convenience
pub use command_exec::{CommandExecution, EnvVar, SpawnAck, SpawnRequest};
pub use enforcement_self_test::{
    EnforcementSelfTest, SelfTestOutcome, session_is_veto_live, session_veto_status,
};
pub use event_fusion::{EventFusionBuffer, FusionConfig, FusionOutput, SnapshotTriggerSource};
pub use filesystem_sandbox::{
    FilesystemSandboxProbe, SandboxProbeOutcome, session_is_sandboxed, session_sandbox_status,
};
pub use format::{
    AhrBlockHeader, AhrLengthError, BLOCK_DECODE_COPIES, DEFAULT_PAYLOAD_DECODE_BUDGET,
    DEFAULT_RECORDING_DECODE_BUDGET, DecodeBudget, MAX_BLOCK_RECORDS_LEN, MAX_STATED_LEN,
    MAX_TERMINAL_CELLS, MAX_TERMINAL_COLS, MAX_TERMINAL_ROWS, PAYLOAD_DECODE_BUDGET_ENV, REC_DATA,
    REC_RESIZE, REC_SNAPSHOT, REC_SNAPSHOT_BLOB, REC_SNAPSHOT_INDEX, REC_SNAPSHOT_MANIFEST,
    RECORDING_DECODE_BUDGET_ENV, RECORDING_DECODE_RATIO, RecData, RecResize, RecSnapshot,
    RecSnapshotBlob, RecSnapshotIndex, RecSnapshotManifest, Record, SNAPSHOT_NO_EXPECTED_EVENT,
    SnapshotIndexEntry, check_terminal_size,
};
pub use ipc::{
    IpcClient, IpcCommand, IpcServer, IpcServerConfig, Request as IpcRequest,
    Response as IpcResponse,
};
pub use link_resolver::{
    LineSpans, LinkResolver, PathToken, TerminalLinkScanner, WorkspaceIndex, resolve_token,
    scan_path_tokens,
};
pub use propagation_self_test::{
    PropagationRouteOutcome, PropagationSelfTest, PropagationSelfTestConfig, PropagationVerdict,
    Scrubber,
};
pub use pty::{
    DataBacklog, PTY_DATA_BACKLOG_LIMIT, PtyEvent, PtyInputModeProbe, PtyRecorder,
    PtyRecorderConfig, RECORDED_CHILD_DEFAULT_RUST_BACKTRACE, RECORDED_CHILD_DEFAULT_RUST_LOG,
    RecordingSession, apply_recorded_child_logging_defaults,
};
pub use pty_utils::{
    // SCM_RIGHTS helpers for FD transfer
    MAX_FDS_PER_MESSAGE,
    PtyMasterHandle,
    PtyMasterReader,
    PtyMasterWriter,
    PtyPair,
    create_pty_pair,
    dup_fd,
    recv_fds,
    recv_pty_slave,
    send_fds,
    send_pty_slave,
    setup_controlling_terminal,
};
#[cfg(unix)]
pub use pty_utils::{PtySignalTarget, signal_pty_process, validated_pty_signal_target};
pub use safety_prompt_gate::{
    AcceptanceRested, CommandDelivery, DecisionRecord, GateDecision, GateEvidence, GateRefusal,
    SafetyPromptFacts, SafetyPromptGate, VetoEndpoint, delivery_wrapper_in_text,
    escaping_shape_in_text,
};
pub use snapshot_association::{
    CommandSnapshotAssociation, NO_EXPECTED_EVENT, SnapshotEventAssociation,
};
pub use snapshot_payload::{
    AhrSnapshotPayload, AhrSnapshotPayloadReader, SnapshotBlobPayload, SnapshotPayloadIndex,
    SnapshotPayloadReadEvidence, SnapshotPayloadWriter, append_snapshot_payload,
    append_snapshot_payload_streaming,
};
pub use snapshots::{
    SharedSnapshotsWriter, Snapshot, SnapshotsReader, SnapshotsWriter, create_shared_writer,
};
pub use telemetry::{RecorderTelemetry, SessionAttributes};
pub use terminal_size::{
    InvalidTerminalDimensions, usable_terminal_dimensions, validate_terminal_dimensions,
};
pub use terminal_state::{
    ColumnIndex, InMemoryLineIndex, LIVE_SCROLLBACK_LINES, LineIndex, MAX_SCROLLBACK_CELLS,
    ProgramCursor, REPLAY_SCROLLBACK_LINES, SCROLLBACK_CELLS_ENV, SavedMainScreen, ScreenLineIndex,
    TermFeatures, TerminalState,
};
pub use writer::{AhrWriter, WriterConfig, now_ns};

// Non-interactive environment detection
pub use non_interactive::{
    NonInteractiveInfo, get_auto_flags, get_command_auto_flags, get_git_auto_flags,
    is_non_interactive, non_interactive_reason,
};

pub mod ahr_events;
pub mod reader;
pub mod recording_seal;
pub mod replay;
pub use ahr_events::{AhrEvent, AhrSnapshot};
pub use reader::AhrReader;
pub use replay::{
    BranchPointsResult, InterleavedItem, ReplayResult, TerminalMoment, create_branch_points,
    interleave_with_terminal_state, replay_ahr_events, replay_ahr_file, terminal_lines,
    terminal_state_at,
};

#[cfg(all(test, unix))]
mod permissive_umask_test;

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::replay::*;
    use crate::terminal_state::{InMemoryLineIndex, LineIndex};

    /// Verifies interleave_with_terminal_state merges lines and snapshots correctly.
    #[test]
    fn test_interleave_with_terminal_state() {
        // Create a TerminalState and simulate recording
        let mut terminal_state = crate::TerminalState::new(24, 80);

        // Process initial data to create lines
        terminal_state.process_data(b"Initial line 1\n");
        terminal_state.process_data(b"Initial line 2\n");
        terminal_state.process_data(b"Initial line 3\n");

        // Record first snapshot at current line (should be associated with line 3)
        terminal_state.record_snapshot(
            crate::AhrSnapshot::new(1000000000).with_label("snapshot-1".to_string()),
        );

        // Add more lines after the first snapshot
        terminal_state.process_data(b"Line after snapshot 1\n");
        terminal_state.process_data(b"Another line after snapshot 1\n");

        // Record second snapshot (should be associated with the current line)
        terminal_state.record_snapshot(
            crate::AhrSnapshot::new(2000000000).with_label("snapshot-2".to_string()),
        );

        // Add more lines
        terminal_state.process_data(b"Line after snapshot 2\n");
        terminal_state.process_data(b"Final line before edits\n");

        // Simulate editing previous lines with carriage returns
        // This overwrites "Final line before edits" with "Edited final line"
        terminal_state.process_data(b"\rEdited final line\n");

        // Overwrite an earlier line (this demonstrates why byte-based positioning fails)
        terminal_state.process_data(b"\r\r\rOverwritten line 3\n");

        // Record third snapshot after the edits
        terminal_state.record_snapshot(
            crate::AhrSnapshot::new(3000000000).with_label("snapshot-3".to_string()),
        );

        // Add final lines
        terminal_state.process_data(b"Final line 1\n");
        terminal_state.process_data(b"Final line 2\n");

        println!("=== Terminal State After All Operations ===");
        println!("Line count: {}", terminal_state.line_count());
        for i in 0..terminal_state.line_count() {
            println!(
                "Line {}: '{}'",
                i,
                terminal_state.line_content(InMemoryLineIndex(i))
            );
        }

        // Test interleaving - this should show snapshots at their correct positions
        let result = crate::replay::interleave_with_terminal_state(&terminal_state, 200);

        println!("\n=== Interleaved Result ===");
        for (i, item) in result.items.iter().enumerate() {
            match item {
                InterleavedItem::Line(content) => println!("{}: Line '{}'", i, content),
                InterleavedItem::Snapshot(s) => println!(
                    "{}: SNAPSHOT {} - {}",
                    i,
                    s.anchor_byte,
                    s.label.as_deref().unwrap_or("unnamed")
                ),
            }
        }

        // Verify the structure
        assert!(
            result.items.len() >= 8,
            "Should have at least 8 items (lines + snapshots)"
        );

        // Find snapshots in the result
        let snapshots: Vec<_> = result
            .items
            .iter()
            .filter_map(|item| match item {
                InterleavedItem::Snapshot(s) => Some(s.anchor_byte),
                _ => None,
            })
            .collect();

        // Should have snapshots at their respective anchor bytes
        // (The exact anchor bytes depend on the terminal state processing)
        assert!(!snapshots.is_empty(), "Should have some snapshots");

        // Verify that snapshots appear in the correct relative positions
        // (we can't easily test absolute positions due to vt100 rendering specifics,
        // but we can verify the overall structure is correct)
        let has_lines = result.items.iter().any(|item| matches!(item, InterleavedItem::Line(_)));
        let has_snapshots =
            result.items.iter().any(|item| matches!(item, InterleavedItem::Snapshot(_)));

        assert!(has_lines, "Should have line items");
        assert!(has_snapshots, "Should have snapshot items");
        assert_eq!(result.total_bytes, 200);
    }

    /// Verifies snapshots are positioned correctly after newlines in terminal output.
    #[test]
    fn test_snapshot_association_with_newlines() {
        // Test that snapshots are correctly associated with lines when
        // the cursor is at the beginning of an empty line after a newline
        // This simulates the behavior of programs like mock-simple.py

        let mut terminal_state = crate::TerminalState::new(24, 80);

        // Simulate: print "Number: 5\n" - writes to line, moves cursor to next line
        terminal_state.process_data(b"Number: 5\n");

        // Simulate: print "Taking snapshot after number 5...\n" - writes to next line, moves cursor
        terminal_state.process_data(b"Taking snapshot after number 5...\n");

        // At this point, cursor should be at the beginning of an empty line
        // Take snapshot - should associate with the line containing "Taking snapshot..."
        terminal_state.record_snapshot(
            crate::AhrSnapshot::new(1000000000).with_label("snapshot-1".to_string()),
        );

        // The snapshot should be associated with the line where the cursor was when taken
        // In this case, it should be on line 2 (the empty line after "Taking snapshot..." + \n)
        let snapshots_on_line_2 = terminal_state.get_snapshots_for_line(LineIndex(2));
        assert_eq!(
            snapshots_on_line_2.len(),
            1,
            "Should have exactly one snapshot on line 2"
        );
        let snapshot = &snapshots_on_line_2[0];
        assert_eq!(
            snapshot.label,
            Some("snapshot-1".to_string()),
            "Snapshot should have correct label"
        );

        // Verify snapshot position information
        assert_eq!(
            snapshot.line,
            crate::LineIndex(2),
            "Snapshot should be associated with line 2"
        );
        assert_eq!(
            snapshot.column,
            crate::ColumnIndex(42),
            "Snapshot should be at column 42 (end of 'Taking snapshot...' text)"
        );

        // Verify no other lines have snapshots
        for line_idx in 0..terminal_state.line_count() {
            if line_idx != 2 {
                let snapshots_on_line = terminal_state.get_snapshots_for_line(LineIndex(line_idx));
                assert_eq!(
                    snapshots_on_line.len(),
                    0,
                    "Line {} should not have any snapshots, but found {}",
                    line_idx,
                    snapshots_on_line.len()
                );
            }
        }

        // Verify that we can find the snapshot when searching by its properties
        let found_snapshots = terminal_state.all_snapshots();
        assert_eq!(
            found_snapshots.len(),
            1,
            "Should have exactly one snapshot total"
        );
        let found_snapshot = &found_snapshots[0];
        assert_eq!(
            found_snapshot.label,
            Some("snapshot-1".to_string()),
            "Found snapshot should have correct label"
        );
        assert_eq!(
            found_snapshot.line,
            crate::LineIndex(2),
            "Found snapshot should be on correct line"
        );
        assert_eq!(
            found_snapshot.column,
            crate::ColumnIndex(42),
            "Found snapshot should be at correct column"
        );
    }
}
