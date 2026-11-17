// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Session Supervision M2 P3: the versioned `AhrImportCapability`
//! (`specs/Agent-Session-Supervision.md` §7.3, "Target execution profile and
//! capability", and §7.4, "AHR continuation checkpoint").
//!
//! * `test_session_supervision_ahr_import_capability_registry`: every
//!   advertised continuation target is an agent whose recovery capability
//!   registry entry declares an AHR import and whose production session
//!   writer is registered; importing a real AHR into it through the real
//!   `ah session resume-ahr` reports the capability of that registry
//!   revision, the exact coverage of the AHR (covered sequence, the event
//!   types left out) and the digest of the file it wrote, which the
//!   production reader parses. The preflight a continuation runs refuses,
//!   before anything is written, an agent that is no target and every
//!   `structured_context` import the default context policy does not admit:
//!   a lossy one (no approval input exists) and one whose target's context
//!   limit is undeclared. A `native` import is admitted and its losses are
//!   only reported.
//! * `test_session_supervision_archived_native_resume_passes_the_preflight`:
//!   the archived resume of a Claude Code and a Codex session (FSA7), and the
//!   native import into Grok Build (M2 P7), work with the preflight in front
//!   of them: the preflight admits the import, lossy or not, and the real
//!   `ah session resume-ahr` installs a native session in the agent's own
//!   store that the production reader parses back to the recorded
//!   conversation.
//! * `test_session_supervision_ahr_continuation_checkpoint_round_trip`: an
//!   immutable checkpoint binds a read-only AHR prefix (its content digest
//!   and covered sequence) to a real git snapshot of the session's working
//!   directory (its tree id). The prefix is exported through each supported
//!   writer, and each written session parses back, through the production
//!   reader of its format, to the conversation the source session holds,
//!   with the covered sequence the checkpoint declares and the artifact
//!   digest the import reported. The AHR and the snapshot are unchanged
//!   afterwards.
//!
//! The AHR is the synthetic Claude Code session of the FSA7 suites
//! (`common/archived_session_fixture.rs`) converted by the real
//! `ah session import`. Every `ah` runs with a temporary `HOME` (Grok
//! Build's store is its `.grok`), `AH_HOME`, `TMPDIR`, `CLAUDE_CONFIG_DIR`
//! and `CODEX_HOME`, from an unrelated working directory.
//!
//! # Mocks
//!
//! None. No agent is launched, so no model is called; the writers, the
//! reader, the recorder's AHR format, git and the filesystem are the real
//! ones.

#![cfg(unix)]

#[path = "common/archived_session_fixture.rs"]
mod archived_session_fixture;
#[path = "common/failure_log.rs"]
mod failure_log;

use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

use ah_agents::ahr_import::{
    AhrImportRefusal, advertised_continuation_targets, ahr_import_capability,
};
use ah_agents::session_writer_registry::{
    DanglingCallHandling, ToolNameMapping, WriterLoss, production_writer_fidelity,
};
use ah_cli::session_file_cmd::SessionFileAgent;
use ah_cli::session_resume_archived::preflight_continuation_import;
use ah_core::AgentType;
use ah_domain_types::canonical_json;
use ah_domain_types::session_supervision::AhrImportMode;
use ah_domain_types::session_supervision::{AhrContinuationCheckpoint, Initiator, InitiatorKind};
use ah_process_output::ReliableOutput;
use ah_recorder::format::{RecAgentEvent, session_event_kind_tag};
use ah_recorder::{AhrReader, AhrWriter, Record, WriterConfig};
use ah_recovery_capability::{Backend, registry};
use ah_rest_api_contract::{
    SessionEvent, SessionStatus, SessionStatusEvent, SessionToolStatus, SessionToolUseEvent,
};
use archived_session_fixture::{
    FIRST_MARKER, LAST_MARKER, THINKING_MARKER, TOOL_MARKER, write_claude_fixture,
};
use failure_log::FailureLog;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const SUITE: &str = "session-supervision-ahr-import";
const AH_RUN_TIMEOUT: Duration = Duration::from_secs(120);

/// Every advertised continuation target, with its `--agent` name and the
/// version a native target is stamped with (the top of its registry entry's
/// tested range). A target added to the registry and the writer registration
/// without a row here fails the registry test, so it cannot be advertised
/// untested.
fn target_table() -> BTreeMap<String, (AgentType, Option<&'static str>)> {
    [
        ("claude-code", AgentType::ClaudeCode, Some("2.1.312")),
        ("codex", AgentType::Codex, Some("0.165.0")),
        ("goose", AgentType::Goose, None),
        ("opencode", AgentType::OpenCode, None),
        ("gemini", AgentType::Gemini, None),
        ("qwen", AgentType::Qwen, None),
        ("grok", AgentType::Grok, Some("1.0.70")),
    ]
    .into_iter()
    .map(|(name, agent, version)| (name.to_string(), (agent, version)))
    .collect()
}

fn session_file_agent(name: &str) -> SessionFileAgent {
    serde_json::from_value(Value::String(name.to_string())).expect("a session-file agent name")
}

fn ah_bin() -> PathBuf {
    assert_cmd::cargo::cargo_bin!("ah").to_path_buf()
}

fn sha256_address(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

// ---------------------------------------------------------------------------
// The isolated environment
// ---------------------------------------------------------------------------

/// Temporary homes and agent stores, an unrelated working directory, and the
/// session's working directory: a git repository with one commit, the
/// filesystem snapshot a checkpoint is aligned with.
struct Env {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    ah_home: PathBuf,
    tmpdir: PathBuf,
    claude_config: PathBuf,
    codex_home: PathBuf,
    unrelated_cwd: PathBuf,
    work: PathBuf,
}

impl Env {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("temp dir");
        // Canonical, so the cwd recorded in the fixture is the one compared.
        let root = std::fs::canonicalize(tmp.path()).expect("canonical temp dir");
        let env = Self {
            home: root.join("home"),
            ah_home: root.join("ah-home"),
            tmpdir: root.join("tmp"),
            claude_config: root.join("claude-config"),
            codex_home: root.join("codex-home"),
            unrelated_cwd: root.join("unrelated"),
            work: root.join("work"),
            root,
            _tmp: tmp,
        };
        for dir in [
            &env.home,
            &env.ah_home,
            &env.tmpdir,
            &env.claude_config,
            &env.codex_home,
            &env.unrelated_cwd,
            &env.work,
        ] {
            std::fs::create_dir_all(dir).expect("create env dir");
        }
        env
    }

    /// `ah <args>` in the environment.
    fn ah(&self, log: &mut FailureLog, label: &str, args: &[&str]) -> Output {
        let mut command = Command::new(ah_bin());
        command
            .args(args)
            .current_dir(&self.unrelated_cwd)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.home)
            .env("AH_HOME", &self.ah_home)
            .env("TMPDIR", &self.tmpdir)
            .env("CLAUDE_CONFIG_DIR", &self.claude_config)
            .env("CODEX_HOME", &self.codex_home)
            .env("RUST_LOG", "warn")
            .env("NO_COLOR", "1");
        let output = output_within(command, &format!("ah {}", args.join(" ")));
        log.note(&format!("ah {}", args.join(" ")));
        log.output(label, &output);
        output
    }

    /// `ah --json <args>`, which must succeed; its JSON result.
    fn ah_json(&self, log: &mut FailureLog, label: &str, args: &[&str]) -> Value {
        let mut full = vec!["--json"];
        full.extend_from_slice(args);
        let output = self.ah(log, label, &full);
        assert!(output.status.success(), "{label}: {}", combined(&output));
        serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|err| panic!("{label}: expected JSON ({err}): {}", combined(&output)))
    }

    /// Every file under the trees an import may write to, except `.git`.
    fn written_files(&self) -> BTreeSet<PathBuf> {
        let mut files = BTreeSet::new();
        for dir in [
            &self.home,
            &self.ah_home,
            &self.tmpdir,
            &self.claude_config,
            &self.codex_home,
            &self.unrelated_cwd,
            &self.work,
        ] {
            collect_files(dir, &mut files);
        }
        files.retain(|path| !path.components().any(|c| c.as_os_str() == ".git"));
        files
    }
}

fn collect_files(dir: &Path, out: &mut BTreeSet<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.map_while(Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, out);
        } else {
            out.insert(path);
        }
    }
}

/// `command.output()` (stdin null), failing the test after the timeout.
fn output_within(mut command: Command, what: &str) -> Output {
    use std::io::Read;
    use wait_timeout::ChildExt;
    let mut child = command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap_or_else(|err| panic!("spawn {what}: {err}"));
    let mut stdout = child.stdout.take().expect("stdout");
    let mut stderr = child.stderr.take().expect("stderr");
    let out_thread = std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = stdout.read_to_end(&mut buffer);
        buffer
    });
    let err_thread = std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = stderr.read_to_end(&mut buffer);
        buffer
    });
    let status = match child.wait_timeout(AH_RUN_TIMEOUT).expect("wait") {
        Some(status) => status,
        None => {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{what} did not finish within {}s", AH_RUN_TIMEOUT.as_secs());
        }
    };
    Output {
        status,
        stdout: out_thread.join().unwrap_or_default(),
        stderr: err_thread.join().unwrap_or_default(),
    }
}

fn combined(output: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// `git <args>` in `dir`; its trimmed stdout.
fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "ahr-import-test")
        .env("GIT_AUTHOR_EMAIL", "ahr-import-test@example.invalid")
        .env("GIT_COMMITTER_NAME", "ahr-import-test")
        .env("GIT_COMMITTER_EMAIL", "ahr-import-test@example.invalid")
        .reliable_output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        combined(&output)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

// ---------------------------------------------------------------------------
// The recordings
// ---------------------------------------------------------------------------

/// Convert the FSA7 fixture, recorded in `env.work`, with the real
/// `ah session import`; returns the AHR and the native transcript.
fn import_fixture(env: &Env, log: &mut FailureLog) -> (PathBuf, PathBuf) {
    let fixtures = env.root.join("fixtures");
    let native = write_claude_fixture(&fixtures.join("native"), &env.work);
    let ahr = fixtures.join("imported.ahr");
    env.ah_json(
        log,
        "import",
        &[
            "session",
            "import",
            native.to_str().expect("utf-8"),
            "--agent",
            "claude-code",
            "--output",
            ahr.to_str().expect("utf-8"),
        ],
    );
    (ahr, native)
}

/// The agent-event records of an AHR, as `(event_idx, payload)`.
fn agent_events(ahr: &Path) -> Vec<(u32, Value)> {
    AhrReader::new(ahr)
        .expect("open AHR")
        .read_all_records()
        .expect("read AHR records")
        .into_iter()
        .filter_map(|record| match record {
            Record::AgentEvent(event) => Some((
                event.event_idx,
                serde_json::from_slice(&event.payload).unwrap_or(Value::Null),
            )),
            _ => None,
        })
        .collect()
}

/// A copy of `source` with one more agent event, `event`, after every other
/// one; written with the recorder's own writer. Returns its `event_idx`.
fn with_extra_event(source: &Path, target: &Path, event: &SessionEvent) -> u32 {
    let records = AhrReader::new(source)
        .expect("open AHR")
        .read_all_records()
        .expect("read AHR records");
    let next = records
        .iter()
        .filter_map(|record| match record {
            Record::AgentEvent(event) => Some(event.event_idx),
            _ => None,
        })
        .max()
        .expect("the fixture has agent events")
        + 1;
    let last_ts = records.iter().map(Record::ts_ns).max().unwrap_or(0);
    let tag = session_event_kind_tag(event);
    let payload = serde_json::to_vec(event).expect("event JSON");
    let mut writer = AhrWriter::create(target, WriterConfig::default()).expect("create AHR");
    for record in records {
        writer.append_record_sync(record).expect("copy record");
    }
    writer
        .append_record_sync(Record::AgentEvent(RecAgentEvent::new(
            last_ts + 1,
            next,
            tag,
            payload,
        )))
        .expect("append the event");
    writer.finalize().expect("finalize AHR");
    next
}

/// A copy of `source` with one more agent event: a `status` session event,
/// which maps to no conversation event, so an import of the copy is lossy.
fn with_status_event(source: &Path, target: &Path) -> u32 {
    with_extra_event(
        source,
        target,
        &SessionEvent::Status(SessionStatusEvent {
            status: SessionStatus::Running,
            timestamp: 1_767_323_049,
        }),
    )
}

/// The marker in the arguments of the call [`with_dangling_call`] adds.
const DANGLING_MARKER: &str = "DANGLING-CALL-MARKER-0b5e";

/// A copy of `source` whose recording ends with one more tool call, which no
/// result completes: a dangling call (the session stopped while it ran).
fn with_dangling_call(source: &Path, target: &Path) -> u32 {
    with_extra_event(
        source,
        target,
        &SessionEvent::ToolUse(SessionToolUseEvent {
            tool_name: b"Bash".to_vec(),
            tool_args: json!({ "command": format!("echo {DANGLING_MARKER}") })
                .to_string()
                .into_bytes(),
            tool_execution_id: b"dangling-call-1".to_vec(),
            status: SessionToolStatus::Started,
            timestamp: 1_767_323_050,
        }),
    )
}

/// The conversation a parsed session holds: the fixture's markers in the
/// order its events carry them, read from each event's parsed
/// `entry_type` (never the raw record it was parsed from), and the tool
/// names its calls use.
fn conversation_of(events: &Value) -> (Vec<&'static str>, BTreeSet<String>) {
    let mut markers = Vec::new();
    let mut tools = BTreeSet::new();
    for event in events.as_array().expect("an event list") {
        let entry = &event["entry_type"];
        if let Some(tool) = entry["tool_name"].as_str() {
            tools.insert(tool.to_string());
        }
        let content = entry["content"].as_str().unwrap_or_default();
        // A message can carry several markers (a writer that merges a turn's
        // text); they are listed in the order the text holds them.
        let mut found: Vec<(usize, &'static str)> =
            [FIRST_MARKER, THINKING_MARKER, TOOL_MARKER, LAST_MARKER]
                .into_iter()
                .filter_map(|marker| content.find(marker).map(|at| (at, marker)))
                .collect();
        found.sort();
        markers.extend(found.into_iter().map(|(_, marker)| marker));
    }
    (markers, tools)
}

/// `ah session-file inspect --events` of `path` as `agent`: the production
/// reader of the agent's format.
fn parse_back(env: &Env, log: &mut FailureLog, agent: &str, path: &Path) -> Value {
    env.ah_json(
        log,
        &format!("inspect-{agent}"),
        &[
            "session-file",
            "inspect",
            path.to_str().expect("utf-8"),
            "--agent",
            agent,
            "--events",
        ],
    )
}

/// `ah session resume-ahr` of `ahr` into `agent` without launching: the
/// native targets install into the temporary stores, the others write under
/// `out`.
fn import_into(
    env: &Env,
    log: &mut FailureLog,
    ahr: &Path,
    agent: &str,
    version: Option<&str>,
    out: &Path,
) -> Value {
    let ahr = ahr.to_str().expect("utf-8");
    let out = out.join(agent);
    let mut args = vec!["session", "resume-ahr", ahr, "--agent", agent];
    match version {
        Some(version) => args.extend(["--no-launch", "--target-version", version]),
        None => {
            std::fs::create_dir_all(&out).expect("output dir");
            args.extend(["--output", out.to_str().expect("utf-8")]);
        }
    }
    env.ah_json(log, &format!("resume-ahr-{agent}"), &args)
}

// ---------------------------------------------------------------------------
// test_session_supervision_ahr_import_capability_registry
// ---------------------------------------------------------------------------

#[test]
fn test_session_supervision_ahr_import_capability_registry() {
    let env = Env::new();
    let mut log = FailureLog::new(SUITE, "capability-registry");
    let table = target_table();

    // The advertised targets are exactly the agents whose registry entry
    // declares an import and that have a production writer, and each has a
    // row here.
    let advertised: BTreeSet<String> = advertised_continuation_targets()
        .iter()
        .map(|agent| format!("{agent:?}"))
        .collect();
    let tabled: BTreeSet<String> = table.values().map(|(agent, _)| format!("{agent:?}")).collect();
    assert_eq!(advertised, tabled, "advertised continuation targets");
    for (agent, _) in table.values() {
        let software = agent.software().expect("a target is agent software");
        let entry = registry()
            .classification(software, Backend::NativeCli)
            .expect("a target has a native-CLI entry");
        assert!(entry.ahr_import.is_some(), "{agent:?}");
        assert!(
            ah_agents::session_writer_registry::has_production_session_writer(agent),
            "{agent:?}"
        );
    }

    let (ahr, _) = import_fixture(&env, &mut log);
    let events = agent_events(&ahr);
    let max_seq = u64::from(events.iter().map(|(idx, _)| *idx).max().expect("agent events"));
    let lossy_ahr = env.root.join("fixtures").join("lossy.ahr");
    let status_seq = with_status_event(&ahr, &lossy_ahr);
    let dangling_ahr = env.root.join("fixtures").join("dangling.ahr");
    let dangling_seq = with_dangling_call(&ahr, &dangling_ahr);
    let out = env.root.join("structured");
    let mut imported_lossless = BTreeMap::new();
    let mut handlings = BTreeSet::new();

    for (name, (agent, version)) in &table {
        let capability = ahr_import_capability(agent).expect("a target has a capability");
        let expected = serde_json::to_value(&capability).expect("capability JSON");
        for (label, source, covered, lossy, dangling) in [
            ("imported", &ahr, max_seq, None, false),
            (
                "lossy",
                &lossy_ahr,
                u64::from(status_seq),
                Some(("status", 1u64)),
                false,
            ),
            (
                "dangling",
                &dangling_ahr,
                u64::from(dangling_seq),
                None,
                true,
            ),
        ] {
            let result = import_into(&env, &mut log, source, name, *version, &out.join(label));
            // The capability of the registry revision the import ran under.
            assert_eq!(result["capability"], expected, "{name}/{label}");
            assert_eq!(result["mode"], expected["mode"], "{name}/{label}");
            let writer = production_writer_fidelity(agent).expect("a target has a writer");
            assert_eq!(
                result["capability"]["tool_names"],
                serde_json::to_value(writer.tool_names).expect("mapping JSON"),
                "{name}/{label}"
            );
            assert_eq!(result["capability"]["writer_compacts"], false);
            // The exact coverage of the AHR read.
            let coverage = &result["coverage"];
            assert_eq!(coverage["covered_event_seq"], covered, "{name}/{label}");
            assert_eq!(
                coverage["agent_events"],
                events.len() + usize::from(lossy.is_some() || dangling),
                "{name}/{label}"
            );
            // A dangling call is counted, never paired with an invented
            // result, and handled as the writer declares.
            assert_eq!(
                coverage["dangling_tool_calls"],
                u64::from(dangling),
                "{name}/{label}: {coverage}"
            );
            assert_eq!(
                coverage["dangling_tool_call_handling"],
                if dangling {
                    json!(writer.dangling_tool_calls.as_str())
                } else {
                    Value::Null
                },
                "{name}/{label}: {coverage}"
            );
            if dangling {
                handlings.insert(writer.dangling_tool_calls.as_str());
            }
            if let Some((event_type, count)) = lossy {
                assert_eq!(
                    coverage["not_imported"][event_type], count,
                    "{name}/{label}: {coverage}"
                );
                assert_eq!(result["lossless"], false, "{name}/{label}");
            }
            // What the target's writer loses of the fixture (one thinking
            // block, one text after a tool result) and the tools it renames,
            // as its declaration says; the round-trip test checks the
            // declarations against the written sessions.
            let mut losses = serde_json::Map::new();
            for (loss, count) in [
                (WriterLoss::Thinking, 1u64),
                (WriterLoss::TextAfterToolResult, 1),
                (WriterLoss::DanglingToolCall, u64::from(dangling)),
            ] {
                if count > 0 && writer.losses.contains(&loss) {
                    losses.insert(loss.as_str().to_string(), json!(count));
                }
            }
            assert_eq!(
                coverage["writer_losses"],
                Value::Object(losses),
                "{name}/{label}"
            );
            let renamed = match writer.tool_names {
                ToolNameMapping::Identity => json!({}),
                ToolNameMapping::TargetTools => json!({"Bash": (writer.tool_name)("Bash")}),
            };
            assert_eq!(coverage["renamed_tools"], renamed, "{name}/{label}");
            assert_eq!(
                result["keeps_source_tool_names"],
                writer.tool_names == ToolNameMapping::Identity,
                "{name}/{label}"
            );
            if lossy.is_none() && !dangling {
                imported_lossless.insert(name.clone(), result["lossless"] == true);
            }
            assert_eq!(
                result["lossless"],
                coverage["raw_native_records"] == 0
                    && coverage["not_imported"].as_object().is_some_and(|m| m.is_empty())
                    && coverage["writer_losses"].as_object().is_some_and(|m| m.is_empty()),
                "{name}/{label}: lossless is exactly nothing left out"
            );
            // The digest of the artifact as written, which the production
            // reader of the target's format parses.
            let path = PathBuf::from(result["path"].as_str().expect("path"));
            let written = std::fs::read(&path).expect("read the written session");
            assert_eq!(
                result["artifact_digest"],
                sha256_address(&written),
                "{name}/{label}"
            );
            let parsed = parse_back(&env, &mut log, name, &path);
            assert!(
                !parsed.as_array().expect("events").is_empty(),
                "{name}/{label}: the written session parses to events"
            );
            // The written session holds the dangling call only when the
            // writer closes it (in the agent's own interrupted form, which
            // the ah-agents writer test checks), never when it drops it.
            if dangling {
                let holds_call = written
                    .windows(DANGLING_MARKER.len())
                    .any(|window| window == DANGLING_MARKER.as_bytes());
                assert_eq!(
                    holds_call,
                    writer.dangling_tool_calls != DanglingCallHandling::Dropped,
                    "{name}/{label}"
                );
            }
        }
    }
    // Both handlings of a dangling call occur among the targets.
    assert_eq!(
        handlings,
        BTreeSet::from(["closed_as_interrupted", "dropped"]),
        "dangling-call handlings"
    );

    // The default context policy, before anything is written (§7.3): a
    // `native` import is admitted, lossy or not, and its losses are only
    // reported in the coverage above. A `structured_context` import is
    // refused when lossy, for want of an approval, and otherwise because no
    // target's context limit is declared.
    // Both kinds of import occur: one target loses nothing of the fixture.
    assert!(
        imported_lossless.values().any(|lossless| *lossless)
            && imported_lossless.values().any(|lossless| !*lossless),
        "{imported_lossless:?}"
    );
    let before = env.written_files();
    for (name, (agent, _)) in &table {
        let target = session_file_agent(name);
        let mode = ahr_import_capability(agent).expect("a target").mode;
        if mode == AhrImportMode::Native {
            for source in [&ahr, &lossy_ahr, &dangling_ahr] {
                preflight_continuation_import(source, target)
                    .unwrap_or_else(|err| panic!("{name}: a native import is admitted: {err:#}"));
            }
            continue;
        }
        assert_eq!(mode, AhrImportMode::StructuredContext, "{name}");
        match preflight_continuation_import(&lossy_ahr, target)
            .expect_err("a lossy import is refused")
            .downcast::<AhrImportRefusal>()
        {
            Ok(AhrImportRefusal::LossyWithoutApproval { agent: refused }) => {
                assert_eq!(refused, agent.display_name());
            }
            other => panic!("{name}: lossy: {other:?}"),
        }
        let refusal = preflight_continuation_import(&ahr, target)
            .expect_err("no structured_context target declares a context limit")
            .downcast::<AhrImportRefusal>()
            .expect("a refusal");
        if imported_lossless[name.as_str()] {
            assert!(
                matches!(refusal, AhrImportRefusal::ContextLimitUndeclared { .. }),
                "{name}: {refusal:?}"
            );
        } else {
            assert!(
                matches!(refusal, AhrImportRefusal::LossyWithoutApproval { .. }),
                "{name}: {refusal:?}"
            );
        }
        // A dropped dangling call is a loss; a closed one is not.
        let writer = production_writer_fidelity(agent).expect("a writer");
        let refusal = preflight_continuation_import(&dangling_ahr, target)
            .expect_err("no structured_context target declares a context limit")
            .downcast::<AhrImportRefusal>()
            .expect("a refusal");
        let lossy = !imported_lossless[name.as_str()]
            || writer.dangling_tool_calls == DanglingCallHandling::Dropped;
        assert_eq!(
            matches!(refusal, AhrImportRefusal::LossyWithoutApproval { .. }),
            lossy,
            "{name}: dangling: {refusal:?}"
        );
    }
    // An agent that is no target is refused before the AHR is even read: a
    // path that does not exist is not reported.
    let missing = env.root.join("no-such.ahr");
    for name in ["anti-gravity", "cursor", "copilot", "muse", "zed"] {
        match preflight_continuation_import(&missing, session_file_agent(name))
            .expect_err("not a target")
            .downcast::<AhrImportRefusal>()
        {
            Ok(AhrImportRefusal::Unsupported { .. }) => {}
            other => panic!("{name}: {other:?}"),
        }
    }
    assert_eq!(
        env.written_files(),
        before,
        "a preflight, admitted or refused, writes nothing"
    );
}

// ---------------------------------------------------------------------------
// test_session_supervision_archived_native_resume_passes_the_preflight
// ---------------------------------------------------------------------------

/// The FSA7 archived resume of Claude Code and Codex must not regress behind
/// the continuation preflight: §7.3 asks for an approval only for
/// `structured_context` and `replay` results, so the preflight admits a
/// `native` import even when the writer loses part of the recording (both
/// writers drop thinking), and the import then installs a session the agent
/// resumes by id.
#[test]
fn test_session_supervision_archived_native_resume_passes_the_preflight() {
    let env = Env::new();
    let mut log = FailureLog::new(SUITE, "archived-native-resume");
    let table = target_table();
    let (ahr, _) = import_fixture(&env, &mut log);
    let lossy_ahr = env.root.join("fixtures").join("lossy.ahr");
    with_status_event(&ahr, &lossy_ahr);

    let grok_home = env.home.join(".grok");
    for (name, store) in [
        ("claude-code", &env.claude_config),
        ("codex", &env.codex_home),
        ("grok", &grok_home),
    ] {
        let (agent, version) = &table[name];
        let capability = ahr_import_capability(agent).expect("a native target");
        assert_eq!(capability.mode, AhrImportMode::Native, "{name}");
        assert!(
            !capability.writer_losses.is_empty(),
            "{name}: the writer loses something, so this proves a lossy native import is admitted"
        );
        for (label, source) in [("imported", &ahr), ("lossy", &lossy_ahr)] {
            preflight_continuation_import(source, session_file_agent(name)).unwrap_or_else(|err| {
                panic!("{name}/{label}: the preflight admits a native import: {err:#}")
            });
            let result = import_into(
                &env,
                &mut log,
                source,
                name,
                *version,
                &env.root.join("unused"),
            );
            assert_eq!(result["mode"], "native", "{name}/{label}");
            // Claude Code's and Codex's writers drop the fixture's thinking;
            // Grok Build's keeps it, so only the lossy recording loses
            // something there.
            let writer = production_writer_fidelity(agent).expect("a native target has a writer");
            assert_eq!(
                result["lossless"],
                label == "imported" && !writer.losses.contains(&WriterLoss::Thinking),
                "{name}/{label}: losses are reported"
            );
            let path = PathBuf::from(result["path"].as_str().expect("path"));
            assert!(
                path.starts_with(store),
                "{name}/{label}: installed in the agent's own store: {}",
                path.display()
            );
            let parsed = parse_back(&env, &mut log, name, &path);
            let (markers, _) = conversation_of(&parsed);
            assert_eq!(
                markers.first(),
                Some(&FIRST_MARKER),
                "{name}/{label}: {markers:?}"
            );
            assert!(
                markers.contains(&LAST_MARKER),
                "{name}/{label}: {markers:?}"
            );
            assert!(
                markers.contains(&TOOL_MARKER),
                "{name}/{label}: {markers:?}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// test_session_supervision_ahr_continuation_checkpoint_round_trip
// ---------------------------------------------------------------------------

#[test]
fn test_session_supervision_ahr_continuation_checkpoint_round_trip() {
    let env = Env::new();
    let mut log = FailureLog::new(SUITE, "checkpoint-round-trip");

    // The filesystem snapshot: the session's working directory, committed.
    git(&env.work, &["init", "-q", "--initial-branch=main"]);
    std::fs::write(env.work.join("README.md"), "checkpointed workspace\n").expect("write file");
    git(&env.work, &["add", "README.md"]);
    git(&env.work, &["commit", "-q", "-m", "checkpoint"]);
    let tree = git(&env.work, &["rev-parse", "HEAD^{tree}"]);

    // The immutable AHR prefix, read-only, and the checkpoint that binds it
    // to the snapshot (§7.4).
    let (ahr, native) = import_fixture(&env, &mut log);
    let ahr_bytes = std::fs::read(&ahr).expect("read AHR");
    std::fs::set_permissions(&ahr, std::fs::Permissions::from_mode(0o444)).expect("read-only");
    let events = agent_events(&ahr);
    let covered = u64::from(events.iter().map(|(idx, _)| *idx).max().expect("agent events"));
    let manifest = json!({
        "agent_events": events.len(),
        "covered_event_seq": covered,
        "filesystem_content_id": format!("git-tree:{tree}"),
    });
    let checkpoint = AhrContinuationCheckpoint {
        checkpoint_id: "ckpt-ahr-import-round-trip".into(),
        content_digest: sha256_address(&ahr_bytes),
        source_session_id: "source-session".into(),
        recording_id: "imported.ahr".into(),
        acknowledged_event_sequence: covered,
        session_moment_id: format!("moment-{covered}"),
        filesystem_content_id: format!("git-tree:{tree}"),
        source_profile_generation: 1,
        source_native_identity: Some(archived_session_fixture::NATIVE_SESSION.into()),
        source_executor_id: "local".into(),
        source_execution_epoch: 1,
        launch_capsule_revision: "capsule-r1".into(),
        coverage_manifest_digest: canonical_json::sha256_digest(&manifest)
            .expect("manifest digest"),
        operation_id: "op-ahr-import-round-trip".into(),
        initiator: Initiator {
            kind: InitiatorKind::Developer,
            principal_id: "developer".into(),
            session_id: None,
            granted_scope: "session:continue".into(),
            request_channel: "test".into(),
            causation_event_id: "event-1".into(),
        },
    };
    log.note(&serde_json::to_string(&checkpoint).expect("checkpoint JSON"));

    // The conversation the source session holds, through the production
    // reader of its own format.
    let source = parse_back(&env, &mut log, "claude-code", &native);
    let (source_markers, source_tools) = conversation_of(&source);
    assert_eq!(
        source_markers,
        [FIRST_MARKER, THINKING_MARKER, TOOL_MARKER, LAST_MARKER],
        "the fixture's conversation"
    );
    assert_eq!(source_tools, BTreeSet::from(["Bash".to_string()]));

    let out = env.root.join("exports");
    let mut mismatches = Vec::new();
    for (name, (agent, version)) in target_table() {
        let result = import_into(&env, &mut log, &ahr, &name, version, &out);
        assert_eq!(
            result["coverage"]["covered_event_seq"], checkpoint.acknowledged_event_sequence,
            "{name}: the import covers exactly the checkpointed prefix"
        );
        assert_eq!(
            result["cwd"],
            env.work.to_str().expect("utf-8"),
            "{name}: the session runs in the checkpointed workspace"
        );
        assert_eq!(
            result["capability"]["registry_revision"],
            ahr_import_capability(&agent).expect("capability").registry_revision,
            "{name}"
        );
        let path = PathBuf::from(result["path"].as_str().expect("path"));
        let written = std::fs::read(&path).expect("read the written session");
        assert_eq!(
            result["artifact_digest"],
            sha256_address(&written),
            "{name}: the artifact digest"
        );
        let parsed = parse_back(&env, &mut log, &name, &path);
        let (markers, tools) = conversation_of(&parsed);
        // The covered history, less what the writer declares it loses.
        let writer = production_writer_fidelity(&agent).expect("a target has a writer");
        let mut expected: Vec<&str> = source_markers
            .iter()
            .copied()
            .filter(|marker| {
                *marker != THINKING_MARKER || !writer.losses.contains(&WriterLoss::Thinking)
            })
            .collect();
        if writer.losses.contains(&WriterLoss::TextAfterToolResult) {
            // The closing text is merged into the turn's message, ahead of
            // the tool call and its output.
            expected.retain(|marker| *marker != LAST_MARKER);
            let tool_at = expected
                .iter()
                .position(|marker| *marker == TOOL_MARKER)
                .expect("the tool output");
            expected.insert(tool_at, LAST_MARKER);
        }
        let expected_tools: BTreeSet<String> =
            source_tools.iter().map(|tool| (writer.tool_name)(tool)).collect();
        if markers != expected || tools != expected_tools {
            mismatches.push(format!(
                "{name}: parsed {markers:?} {tools:?}, declared {expected:?} {expected_tools:?}"
            ));
        }
    }
    assert!(
        mismatches.is_empty(),
        "the written sessions parse back to the covered history less the declared losses: \
         {mismatches:#?}"
    );

    // The prefix and the snapshot are unchanged.
    assert_eq!(
        sha256_address(&std::fs::read(&ahr).expect("read AHR")),
        checkpoint.content_digest
    );
    assert_eq!(git(&env.work, &["rev-parse", "HEAD^{tree}"]), tree);
    assert_eq!(
        git(
            &env.work,
            &["status", "--porcelain", "--untracked-files=all"]
        ),
        "",
        "no export wrote into the checkpointed workspace"
    );
}
