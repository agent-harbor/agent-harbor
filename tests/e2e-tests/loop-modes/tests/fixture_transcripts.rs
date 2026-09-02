// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Structural regressions for real-agent tool transcripts in loop-mode fixtures.

use ah_scenario_format::{AgentEditsData, Scenario, TimelineEvent};
use std::collections::HashSet;
use std::fs::File;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Keeps complete diagnostics out of successful test output while preserving a
/// unique log for every invocation. On failure the runner receives only the log
/// path and size, as required by the repository test logging contract.
struct TestLog {
    file: File,
    path: PathBuf,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let directory = workspace_root().join("target/test-logs/loop-modes");
        std::fs::create_dir_all(&directory).expect("create loop-mode test log directory");
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock predates Unix epoch")
            .as_nanos();
        let path = directory.join(format!(
            "fixture-transcript-{test_name}-{}-{nonce}.log",
            std::process::id()
        ));
        let file = File::create(&path).expect("create unique loop-mode fixture log");
        let mut log = Self { file, path };
        log.record(format_args!("test={test_name}"));
        log
    }

    fn record(&mut self, message: std::fmt::Arguments<'_>) {
        writeln!(self.file, "{message}").expect("append loop-mode fixture log");
        self.file.flush().expect("flush loop-mode fixture log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "full diagnostic log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .expect("loop-modes crate must be nested below the workspace root")
        .to_path_buf()
}

fn scenario_path(file_name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scenarios").join(file_name)
}

fn load_scenario(file_name: &str, log: &mut TestLog) -> Scenario {
    let path = scenario_path(file_name);
    log.record(format_args!("scenario={}", path.display()));
    Scenario::from_file(&path)
        .unwrap_or_else(|error| panic!("load structured scenario {}: {error}", path.display()))
}

fn edit_files(event: &TimelineEvent) -> Option<&[ah_scenario_format::FileEditSpec]> {
    let TimelineEvent::AgentEdits { agent_edits, .. } = event else {
        return None;
    };
    let AgentEditsData::Extended(edits) = agent_edits else {
        panic!("loop-mode fixture writes must use the extended file-edit form");
    };
    Some(&edits.files)
}

/// Assert the causal transcript real agents enforce: a successful same-role
/// read completes before a response boundary releases the write.
fn assert_preceded_by_same_target_read(
    scenario: &Scenario,
    write_index: usize,
    call_ids: &mut HashSet<String>,
    log: &mut TestLog,
) {
    let write = scenario.timeline.get(write_index).expect("write index belongs to the scenario");
    let files = edit_files(&write.event).expect("selected event is an agent write");
    assert!(
        !files.is_empty(),
        "scripted overwrite must target at least one file"
    );

    let boundary = write_index
        .checked_sub(1)
        .and_then(|index| scenario.timeline.get(index))
        .expect("every overwrite must have a preceding response boundary");
    assert_eq!(
        boundary.role, write.role,
        "read boundary and overwrite must belong to the same agent session"
    );
    let TimelineEvent::LlmResponse { llm_response, meta } = &boundary.event else {
        panic!("every overwrite must follow a response boundary after its read");
    };
    assert!(
        llm_response.is_empty(),
        "the read boundary must not add client-visible content before the write"
    );
    let boundary_agents = meta
        .as_ref()
        .and_then(|value| value.get("toolRoundBoundaryFor"))
        .and_then(|value| value.as_sequence())
        .expect("the read boundary must explicitly name its affected agents");
    assert!(
        boundary_agents.len() == 1 && boundary_agents[0].as_str() == Some("claude"),
        "only Claude requires a separate provider response for this overwrite"
    );

    let read = write_index
        .checked_sub(2)
        .and_then(|index| scenario.timeline.get(index))
        .expect("every overwrite must have a read before its response boundary");
    assert_eq!(
        read.role, write.role,
        "read and overwrite must belong to the same agent session"
    );
    let TimelineEvent::AgentToolUse { agent_tool_use, .. } = &read.event else {
        panic!("every overwrite must be causally preceded by a real agent tool read");
    };
    assert_eq!(agent_tool_use.tool_name, "readFile");
    assert_eq!(
        agent_tool_use.status.as_deref(),
        Some("ok"),
        "the scripted read must require a successful tool result"
    );
    assert!(
        agent_tool_use.result.is_some(),
        "the scripted read must declare its successful result"
    );
    let call_id = agent_tool_use
        .tool_call_id
        .as_deref()
        .expect("each scripted read must have a stable tool call id");
    assert!(
        call_ids.insert(call_id.to_string()),
        "read tool call ids must be unique after YAML alias expansion: {call_id}"
    );
    let read_path = agent_tool_use
        .args
        .get("path")
        .and_then(|value| value.as_str())
        .expect("readFile path must be a string");
    for file in files {
        assert_eq!(
            file.path, read_path,
            "the agent must read the same existing file it overwrites"
        );
    }
    log.record(format_args!(
        "write_index={write_index} role={} call_id={call_id} target={read_path}",
        write.role.as_deref().unwrap_or("<none>")
    ));
}

#[test]
fn spec_refine_fixture_reads_each_existing_apply_target_before_writing() {
    let mut log = TestLog::new("spec-refine-read-before-write");
    let scenario = load_scenario("spec-refine-converges.yaml", &mut log);
    let apply_writes: Vec<usize> = scenario
        .timeline
        .iter()
        .enumerate()
        .filter_map(|(index, event)| {
            (event.role.as_deref() == Some("apply") && edit_files(&event.event).is_some())
                .then_some(index)
        })
        .collect();
    assert_eq!(
        apply_writes.len(),
        6,
        "the fixture must retain all six apply turns, including overrun guards"
    );

    let mut call_ids = HashSet::new();
    for write_index in apply_writes {
        assert_preceded_by_same_target_read(&scenario, write_index, &mut call_ids, &mut log);
    }
    assert_eq!(call_ids.len(), 6);
}

fn assert_design_review_overwrite(
    scenario: &Scenario,
    role: &str,
    call_ids: &mut HashSet<String>,
    log: &mut TestLog,
) {
    let writes: Vec<usize> = scenario
        .timeline
        .iter()
        .enumerate()
        .filter_map(|(index, event)| {
            (event.role.as_deref() == Some(role) && edit_files(&event.event).is_some())
                .then_some(index)
        })
        .collect();
    assert_eq!(
        writes.len(),
        2,
        "design review role {role} must keep its below-bar and passing verdicts"
    );
    let before_first = writes[0]
        .checked_sub(1)
        .and_then(|index| scenario.timeline.get(index))
        .expect("the first verdict must have a preceding session event");
    assert!(
        matches!(before_first.event, TimelineEvent::UserInputs { .. }),
        "the first verdict must remain a creation, without reading a missing file"
    );
    for file in edit_files(&scenario.timeline[writes[0]].event)
        .expect("the first design verdict is an agent write")
    {
        assert_eq!(
            file.mode.as_deref(),
            Some("create"),
            "the first verdict must create its previously missing target"
        );
    }
    assert_preceded_by_same_target_read(scenario, writes[1], call_ids, log);
}

#[test]
fn design_fixtures_read_each_existing_review_verdict_before_overwriting() {
    let mut log = TestLog::new("design-review-read-before-write");
    let mut call_ids = HashSet::new();

    let logo = load_scenario("design-logo.yaml", &mut log);
    for role in ["review_minimalist", "review_brutalist"] {
        assert_design_review_overwrite(&logo, role, &mut call_ids, &mut log);
    }

    let fanout = load_scenario("design-fanout.yaml", &mut log);
    assert_design_review_overwrite(&fanout, "review", &mut call_ids, &mut log);
    assert_eq!(call_ids.len(), 3);
}

#[test]
fn boundary_read_call_ids_are_unique_across_all_changed_fixtures() {
    let mut log = TestLog::new("boundary-read-ids-globally-unique");
    let mut call_ids = HashSet::new();
    let mut boundary_count = 0usize;

    for file_name in [
        "spec-refine-converges.yaml",
        "design-logo.yaml",
        "design-fanout.yaml",
    ] {
        let scenario = load_scenario(file_name, &mut log);
        for (index, tagged) in scenario.timeline.iter().enumerate() {
            let TimelineEvent::LlmResponse { meta, .. } = &tagged.event else {
                continue;
            };
            if meta.as_ref().and_then(|value| value.get("toolRoundBoundaryFor")).is_none() {
                continue;
            }
            let read = scenario
                .timeline
                .get(index.checked_sub(1).expect("boundary follows a Read"))
                .expect("boundary Read belongs to the scenario");
            let TimelineEvent::AgentToolUse { agent_tool_use, .. } = &read.event else {
                panic!("marked boundary must immediately follow its Read");
            };
            let call_id = agent_tool_use
                .tool_call_id
                .as_deref()
                .expect("boundary Read has a stable call ID");
            assert!(
                call_ids.insert(call_id.to_string()),
                "boundary Read call ID is reused across fixtures: {call_id}"
            );
            boundary_count += 1;
            log.record(format_args!(
                "fixture={file_name} boundary_index={index} call_id={call_id}"
            ));
        }
    }

    assert_eq!(
        boundary_count, 9,
        "six spec and three design overwrites need boundaries"
    );
    assert_eq!(call_ids.len(), boundary_count);
}
