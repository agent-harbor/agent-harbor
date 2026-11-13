// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Production registration of agent session writers for [`SessionForker`].
//!
//! Call [`register_production_session_writers`] when constructing a
//! [`SessionForker`] on REST/time-travel launch paths so all supported agents
//! can generate forked session files.

use ah_core::{
    AgentSessionWriter, AgentType, ObservedEventKind, ObservedEventTimeline, SessionForker,
};
use ah_fs_snapshots_traits::FsSnapshotProvider;
use serde::Serialize;
use std::collections::BTreeMap;
use std::sync::Arc;

use crate::agy_session::AntiGravitySessionWriter;
use crate::claude_code::ClaudeCodeSessionWriter;
use crate::codex_session::CodexSessionWriter;
use crate::gemini_session::{GeminiSessionWriter, map_tool_name_to_gemini};
use crate::goose::{GooseSessionWriter, map_tool_name_to_goose};
use crate::opencode_session::{OpenCodeSessionWriter, map_tool_name_to_opencode};
use crate::qwen_session::QwenSessionWriter;

#[cfg(feature = "grok-build")]
use crate::grok_session::GrokSessionWriter;

/// What a session writer loses of the history it is given, as the target
/// model will receive it (`specs/Agent-Session-Supervision.md` §7.3: a result
/// that omits or changes the semantics of recorded context is lossy). Each
/// production writer declares its losses beside the code that causes them
/// (`HISTORY_LOSSES`); [`production_writer_losses`] reads them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WriterLoss {
    /// Assistant thinking (`AgentMessage { is_thinking: true }`) is left out.
    Thinking,
    /// A file modification observed outside a tool call is left out.
    FileModification,
    /// A terminal command observed outside a tool call is left out.
    TerminalCommand,
    /// A sub-agent's start or end marker is left out.
    SubAgentBoundary,
    /// A captured LLM request is left out.
    LlmRequest,
    /// Assistant text that follows a tool result in the same turn is merged
    /// into the turn's one model message, ahead of its tool calls, so the
    /// target sees it before the tool output it answered.
    TextAfterToolResult,
}

impl WriterLoss {
    /// The stable snake-case name, as serialized.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Thinking => "thinking",
            Self::FileModification => "file_modification",
            Self::TerminalCommand => "terminal_command",
            Self::SubAgentBoundary => "sub_agent_boundary",
            Self::LlmRequest => "llm_request",
            Self::TextAfterToolResult => "text_after_tool_result",
        }
    }

    /// Each event of `timeline` that a writer with `losses` loses, by loss.
    /// A turn starts at a user message; within it, assistant text after a
    /// tool call (whose result the call carries) is
    /// [`Self::TextAfterToolResult`].
    pub fn count_in(
        losses: &[WriterLoss],
        timeline: &ObservedEventTimeline,
    ) -> BTreeMap<WriterLoss, usize> {
        let mut counted = BTreeMap::new();
        let mut after_tool_result = false;
        for event in &timeline.events {
            let loss = match &event.kind {
                ObservedEventKind::AgentMessage {
                    is_thinking: true, ..
                } => Some(Self::Thinking),
                ObservedEventKind::AgentMessage { .. } => {
                    after_tool_result.then_some(Self::TextAfterToolResult)
                }
                ObservedEventKind::UserMessage { .. } => {
                    after_tool_result = false;
                    None
                }
                ObservedEventKind::ToolExecution { .. } => {
                    after_tool_result = true;
                    None
                }
                ObservedEventKind::FileModification { .. } => Some(Self::FileModification),
                ObservedEventKind::TerminalCommand { .. } => Some(Self::TerminalCommand),
                ObservedEventKind::SubAgentStart { .. } | ObservedEventKind::SubAgentEnd { .. } => {
                    Some(Self::SubAgentBoundary)
                }
                ObservedEventKind::LlmRequest { .. } => Some(Self::LlmRequest),
                ObservedEventKind::SessionInfo { .. } => None,
            };
            if let Some(loss) = loss.filter(|loss| losses.contains(loss)) {
                *counted.entry(loss).or_default() += 1;
            }
        }
        counted
    }
}

/// How a production writer names the tool calls it writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolNameMapping {
    /// Every tool call keeps the source agent's tool name.
    Identity,
    /// Known tool names are renamed to the target agent's own tools (Gemini
    /// CLI and Qwen Code: `map_tool_name_to_gemini`; goose:
    /// `map_tool_name_to_goose`; opencode: `map_tool_name_to_opencode`);
    /// others are kept.
    TargetTools,
}

/// The fidelity of one production writer: what it loses and how it names
/// tools.
#[derive(Debug, Clone, Copy)]
pub struct WriterFidelity {
    /// The losses the writer declares.
    pub losses: &'static [WriterLoss],
    /// How it names tools.
    pub tool_names: ToolNameMapping,
    /// The tool name it writes for a source tool name.
    pub tool_name: fn(&str) -> String,
}

impl WriterFidelity {
    /// The source tool names of `timeline` that this writer renames, with
    /// the name it writes for each.
    pub fn renamed_tools(&self, timeline: &ObservedEventTimeline) -> BTreeMap<String, String> {
        timeline
            .events
            .iter()
            .filter_map(|event| match &event.kind {
                ObservedEventKind::ToolExecution { tool_name, .. } => Some(tool_name),
                _ => None,
            })
            .filter_map(|source| {
                let written = (self.tool_name)(source);
                (written != *source).then(|| (source.clone(), written))
            })
            .collect()
    }
}

fn same_tool_name(name: &str) -> String {
    name.to_string()
}

/// The fidelity of the production writer of `agent`, or `None` when it has
/// no production writer in this build.
pub fn production_writer_fidelity(agent_type: &AgentType) -> Option<WriterFidelity> {
    let kept = |losses: &'static [WriterLoss]| WriterFidelity {
        losses,
        tool_names: ToolNameMapping::Identity,
        tool_name: same_tool_name,
    };
    let renamed = |losses: &'static [WriterLoss], tool_name: fn(&str) -> String| WriterFidelity {
        losses,
        tool_names: ToolNameMapping::TargetTools,
        tool_name,
    };
    Some(match agent_type {
        AgentType::ClaudeCode => kept(ClaudeCodeSessionWriter::HISTORY_LOSSES),
        AgentType::Codex => kept(CodexSessionWriter::HISTORY_LOSSES),
        AgentType::AntiGravity => kept(AntiGravitySessionWriter::HISTORY_LOSSES),
        #[cfg(feature = "grok-build")]
        AgentType::Grok => kept(GrokSessionWriter::HISTORY_LOSSES),
        AgentType::Goose => renamed(GooseSessionWriter::HISTORY_LOSSES, map_tool_name_to_goose),
        AgentType::OpenCode => renamed(
            OpenCodeSessionWriter::HISTORY_LOSSES,
            map_tool_name_to_opencode,
        ),
        AgentType::Gemini => renamed(GeminiSessionWriter::HISTORY_LOSSES, map_tool_name_to_gemini),
        AgentType::Qwen => renamed(QwenSessionWriter::HISTORY_LOSSES, map_tool_name_to_gemini),
        _ => return None,
    })
}

/// The losses the production writer of `agent` declares, or `None` when it
/// has no production writer in this build.
pub fn production_writer_losses(agent_type: &AgentType) -> Option<&'static [WriterLoss]> {
    production_writer_fidelity(agent_type).map(|fidelity| fidelity.losses)
}

/// The production session writers, one per [`AgentType`]: the single list
/// [`register_production_session_writers`] registers and
/// [`has_production_session_writer`] answers from.
fn production_session_writers() -> Vec<(AgentType, Arc<dyn AgentSessionWriter>)> {
    // A fork is stamped with the forked session's Claude Code version (Codex
    // `cli_version`), else the installed one; never a placeholder.
    #[cfg_attr(not(feature = "grok-build"), allow(unused_mut))]
    let mut writers: Vec<(AgentType, Arc<dyn AgentSessionWriter>)> = vec![
        (
            AgentType::ClaudeCode,
            Arc::new(ClaudeCodeSessionWriter::for_forks()),
        ),
        (AgentType::Codex, Arc::new(CodexSessionWriter::for_forks())),
        (AgentType::Goose, Arc::new(GooseSessionWriter::new())),
        (AgentType::OpenCode, Arc::new(OpenCodeSessionWriter::new())),
        (AgentType::Gemini, Arc::new(GeminiSessionWriter::new())),
        (AgentType::Qwen, Arc::new(QwenSessionWriter::new())),
        // `agy` cannot resume a fork, so the forker restores it by prompt
        // replay (`ah_core::agent_restore_support`); the transcript it writes
        // keeps the history readable by Agent Harbor.
        (
            AgentType::AntiGravity,
            Arc::new(AntiGravitySessionWriter::new()),
        ),
    ];
    #[cfg(feature = "grok-build")]
    writers.push((AgentType::Grok, Arc::new(GrokSessionWriter::new())));
    writers
}

/// Register all production session writers on the given [`SessionForker`].
///
/// This is the canonical registration site for REST/time-travel session
/// branching and dormant-session resume. Each supported [`AgentType`] gets an
/// [`ah_core::AgentSessionWriter`] implementation used to synthesize trimmed
/// `chat_history.jsonl` (or equivalent) files at snapshot boundaries.
pub fn register_production_session_writers(forker: &mut SessionForker) {
    for (agent_type, writer) in production_session_writers() {
        forker.register_writer(agent_type, writer);
    }
}

/// Whether [`register_production_session_writers`] registers a writer for
/// `agent_type` in this build (Grok's only with the `grok-build` feature).
pub fn has_production_session_writer(agent_type: &AgentType) -> bool {
    production_session_writers()
        .iter()
        .any(|(registered, _)| registered == agent_type)
}

/// Construct a production [`SessionForker`] with every supported writer registered.
///
/// REST/time-travel/session-branching paths should use this constructor instead
/// of calling [`SessionForker::new`] directly, so new agent writers such as
/// Grok cannot be accidentally omitted from production forking.
pub fn production_session_forker(snapshot_provider: Arc<dyn FsSnapshotProvider>) -> SessionForker {
    let mut forker = SessionForker::new(snapshot_provider);
    register_production_session_writers(&mut forker);
    forker
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_fs_snapshots_traits::{
        FsSnapshotProvider, PreparedWorkspace, ProviderCapabilities, SnapshotInfo,
        SnapshotProviderKind, SnapshotRef, WorkingCopyMode,
    };
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};

    /// Branches every snapshot into `workspace` (by default a path nothing
    /// writes to, for the tests that only inspect the registry).
    struct RegistryTestProvider {
        workspace: PathBuf,
    }

    impl RegistryTestProvider {
        fn new() -> Self {
            Self {
                workspace: PathBuf::from("/tmp/registry-test"),
            }
        }
    }

    impl FsSnapshotProvider for RegistryTestProvider {
        fn kind(&self) -> SnapshotProviderKind {
            SnapshotProviderKind::AgentHarborFs
        }

        fn detect_capabilities(&self, _repo: &Path) -> ProviderCapabilities {
            ProviderCapabilities {
                kind: SnapshotProviderKind::AgentHarborFs,
                score: 1,
                supports_cow_overlay: true,
                notes: vec!["registry test provider".to_string()],
                metadata: HashMap::new(),
            }
        }

        fn prepare_writable_workspace(
            &self,
            _repo: &Path,
            _mode: WorkingCopyMode,
        ) -> ah_fs_snapshots_traits::Result<PreparedWorkspace> {
            Ok(PreparedWorkspace {
                exec_path: self.workspace.clone(),
                working_copy: WorkingCopyMode::CowOverlay,
                provider: SnapshotProviderKind::AgentHarborFs,
                cleanup_token: "registry-test".to_string(),
            })
        }

        fn snapshot_now(
            &self,
            _ws: &PreparedWorkspace,
            _label: Option<&str>,
        ) -> ah_fs_snapshots_traits::Result<SnapshotRef> {
            Ok(SnapshotRef {
                id: "registry-test-snapshot".to_string(),
                label: None,
                provider: SnapshotProviderKind::AgentHarborFs,
                meta: HashMap::new(),
            })
        }

        fn mount_readonly(&self, _snap: &SnapshotRef) -> ah_fs_snapshots_traits::Result<PathBuf> {
            Ok(PathBuf::from("/tmp/registry-test-readonly"))
        }

        fn branch_from_snapshot(
            &self,
            _snap: &SnapshotRef,
            _mode: WorkingCopyMode,
        ) -> ah_fs_snapshots_traits::Result<PreparedWorkspace> {
            self.prepare_writable_workspace(Path::new("/tmp"), WorkingCopyMode::CowOverlay)
        }

        fn list_snapshots(
            &self,
            _directory: &Path,
        ) -> ah_fs_snapshots_traits::Result<Vec<SnapshotInfo>> {
            Ok(Vec::new())
        }

        fn cleanup(&self, _token: &str) -> ah_fs_snapshots_traits::Result<()> {
            Ok(())
        }
    }

    /// Text after a tool result in the same turn is counted as reordered
    /// only for a writer that declares it; a user message starts a new turn.
    /// A renaming writer reports the names it changes and an identity writer
    /// none.
    #[test]
    #[serial_test::parallel(env)]
    fn losses_and_tool_renames_are_counted_from_the_timeline() {
        use ah_core::{ObservedEvent, SessionMetadata, ToolResult};
        let mut timeline = ObservedEventTimeline::new(
            AgentType::Gemini,
            SessionMetadata::new("s".to_string(), PathBuf::from("/w")),
        );
        let tool = || ObservedEventKind::ToolExecution {
            tool_name: "Bash".to_string(),
            args: serde_json::json!({"command": "ls"}),
            result: ToolResult {
                content: "a.txt".to_string(),
                is_error: false,
            },
            duration_ms: 1,
        };
        let text = |content: &str| ObservedEventKind::AgentMessage {
            content: content.to_string(),
            is_thinking: false,
        };
        for (index, kind) in [
            ObservedEventKind::UserMessage {
                content: "go".to_string(),
            },
            text("looking"),
            tool(),
            text("done"),
            ObservedEventKind::UserMessage {
                content: "again".to_string(),
            },
            text("fresh turn"),
        ]
        .into_iter()
        .enumerate()
        {
            timeline.push_event(ObservedEvent::new(format!("e{index}"), kind, index as u64));
        }
        let gemini = production_writer_fidelity(&AgentType::Gemini).expect("gemini");
        assert_eq!(
            WriterLoss::count_in(gemini.losses, &timeline),
            BTreeMap::from([(WriterLoss::TextAfterToolResult, 1)])
        );
        assert_eq!(
            gemini.renamed_tools(&timeline),
            BTreeMap::from([("Bash".to_string(), "run_shell_command".to_string())])
        );
        let claude = production_writer_fidelity(&AgentType::ClaudeCode).expect("claude");
        assert!(WriterLoss::count_in(claude.losses, &timeline).is_empty());
        assert!(claude.renamed_tools(&timeline).is_empty());
        assert_eq!(claude.tool_names, ToolNameMapping::Identity);
        assert_eq!(gemini.tool_names, ToolNameMapping::TargetTools);
    }

    /// Every production writer declares what it omits, and only those do.
    #[test]
    #[serial_test::parallel(env)]
    fn every_production_writer_declares_its_omissions() {
        for (agent_type, _) in production_session_writers() {
            assert!(
                production_writer_losses(&agent_type).is_some(),
                "{agent_type:?}"
            );
        }
        for agent_type in [AgentType::Copilot, AgentType::Cursor, AgentType::Muse] {
            assert_eq!(production_writer_losses(&agent_type), None);
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn register_production_session_writers_includes_grok() {
        let provider = Arc::new(RegistryTestProvider::new());
        let mut forker = SessionForker::new(provider);
        register_production_session_writers(&mut forker);

        assert!(forker.has_writer(&AgentType::ClaudeCode));
        assert!(forker.has_writer(&AgentType::Codex));
        assert!(forker.has_writer(&AgentType::Goose));
        assert!(forker.has_writer(&AgentType::OpenCode));
        assert!(forker.has_writer(&AgentType::Gemini));
        assert!(forker.has_writer(&AgentType::Qwen));
        assert!(forker.has_writer(&AgentType::AntiGravity));

        #[cfg(feature = "grok-build")]
        {
            assert!(forker.has_writer(&AgentType::Grok));
            let writer = forker.get_writer(&AgentType::Grok).expect("grok writer");
            assert_eq!(writer.agent_type(), AgentType::Grok);
            assert_eq!(writer.file_extension(), "jsonl");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn production_session_forker_includes_grok() {
        let provider = Arc::new(RegistryTestProvider::new());
        let forker = production_session_forker(provider);

        assert!(forker.has_writer(&AgentType::ClaudeCode));
        assert!(forker.has_writer(&AgentType::Codex));
        assert!(forker.has_writer(&AgentType::Goose));
        assert!(forker.has_writer(&AgentType::OpenCode));
        assert!(forker.has_writer(&AgentType::Gemini));
        assert!(forker.has_writer(&AgentType::Qwen));

        #[cfg(feature = "grok-build")]
        assert!(forker.has_writer(&AgentType::Grok));
    }

    /// A Claude Code timeline with a user turn and a reply.
    fn claude_timeline(
        cwd: &Path,
        recorded_version: Option<&str>,
    ) -> ah_core::ObservedEventTimeline {
        use ah_core::{ObservedEvent, ObservedEventKind, SessionMetadata};
        let mut metadata = SessionMetadata::new("parent-session".to_string(), cwd.to_path_buf());
        metadata.agent_version = recorded_version.map(str::to_string);
        let mut timeline = ah_core::ObservedEventTimeline::new(AgentType::ClaudeCode, metadata);
        timeline.push_event(ObservedEvent::new(
            "e1".to_string(),
            ObservedEventKind::UserMessage {
                content: "fix the bug".to_string(),
            },
            0,
        ));
        timeline.push_event(ObservedEvent::new(
            "e2".to_string(),
            ObservedEventKind::AgentMessage {
                content: "fixed".to_string(),
                is_thinking: false,
            },
            10,
        ));
        timeline
    }

    fn file_versions(path: &Path) -> Vec<String> {
        std::fs::read_to_string(path)
            .expect("read the fork's session file")
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| {
                let value: serde_json::Value = serde_json::from_str(line).expect("JSONL line");
                value["version"].as_str().expect("version").to_string()
            })
            .collect()
    }

    /// The production registration stamps a fork with the version the forked
    /// session recorded, not a fixed placeholder (Native-Session-Migration
    /// R5). The recorded version makes this independent of whatever `claude`
    /// the machine has: the installed one is only asked when none is recorded.
    #[test]
    #[serial_test::parallel(env)]
    fn production_claude_writer_stamps_the_forked_sessions_version() {
        let forker = production_session_forker(Arc::new(RegistryTestProvider::new()));
        let writer = forker.get_writer(&AgentType::ClaudeCode).expect("claude writer");
        let timeline = claude_timeline(Path::new("/work"), Some("2.1.42"));
        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate");
        let text = String::from_utf8(content.bytes).expect("utf-8");
        let versions: Vec<_> = text
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap()["version"].clone())
            .collect();
        assert_eq!(versions.len(), 2);
        assert!(versions.iter().all(|v| v == "2.1.42"), "{versions:?}");
        assert!(!text.contains("\"1.0.0\""));
    }

    /// A Codex timeline whose source `session_meta` recorded
    /// `recorded_version` as `cli_version` (as the rollout hook reads it).
    fn codex_timeline(recorded_version: Option<&str>) -> ah_core::ObservedEventTimeline {
        let mut timeline = claude_timeline(Path::new("/work"), recorded_version);
        timeline.agent_type = AgentType::Codex;
        timeline
    }

    /// The `cli_version` of the forked rollout's `session_meta` header.
    fn rollout_cli_version(bytes: &[u8]) -> String {
        let text = std::str::from_utf8(bytes).expect("utf-8");
        let header: serde_json::Value =
            serde_json::from_str(text.lines().next().expect("a header")).expect("JSON header");
        assert_eq!(header["type"], "session_meta");
        header["payload"]["cli_version"].as_str().expect("cli_version").to_string()
    }

    /// The production registration keeps the forked Codex session's
    /// `cli_version` rather than the retired `0.1.0` placeholder (R5). The
    /// recorded version makes this independent of whatever `codex` the
    /// machine has.
    #[test]
    #[serial_test::parallel(env)]
    fn production_codex_writer_keeps_the_forked_sessions_cli_version() {
        let forker = production_session_forker(Arc::new(RegistryTestProvider::new()));
        let writer = forker.get_writer(&AgentType::Codex).expect("codex writer");
        let timeline = codex_timeline(Some("0.128.0"));
        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate");
        assert_eq!(rollout_cli_version(&content.bytes), "0.128.0");
        assert!(!String::from_utf8_lossy(&content.bytes).contains("\"0.1.0\""));
    }

    /// A Codex time-travel fork stamps the recorded `cli_version`, and the
    /// installed Codex's when the source records none.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn codex_forks_stamp_the_recorded_cli_version_else_the_installed_one() {
        let temp = tempfile::tempdir().expect("temp dir");
        let workspace = temp.path().join("fork-workspace");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let mut forker = SessionForker::new(Arc::new(RegistryTestProvider {
            workspace: workspace.clone(),
        }));
        forker.register_writer(
            AgentType::Codex,
            Arc::new(CodexSessionWriter::for_forks_with_installed_version(|| {
                Ok("0.131.0".to_string())
            })),
        );
        let snapshot = SnapshotRef {
            id: "snap".to_string(),
            label: None,
            provider: SnapshotProviderKind::AgentHarborFs,
            meta: HashMap::new(),
        };
        for (recorded, expected) in [(Some("0.128.0"), "0.128.0"), (None, "0.131.0")] {
            let timeline = codex_timeline(recorded);
            let forked = forker
                .fork_session_with_messages(
                    &snapshot,
                    &timeline,
                    timeline.len(),
                    &["queued turn".to_string()],
                    AgentType::Codex,
                )
                .await
                .expect("time-travel fork");
            let written = std::fs::read(&forked.session_file_path).expect("read fork");
            assert_eq!(rollout_cli_version(&written), expected, "{recorded:?}");
        }
    }

    /// A Codex time-travel fork through the production writer is a rollout
    /// `codex resume <uuid>` finds and loads: in the dated
    /// `rollout-<timestamp>-<uuid>.jsonl` layout under the fork's
    /// CODEX_HOME, with a flat `session_meta` header whose `id` is the UUID
    /// in the file name and whose `cwd` is the fork's directory, followed by
    /// `response_item`/`event_msg` lines; the launch resumes that UUID.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn codex_fork_is_a_rollout_codex_resume_finds() {
        let temp = tempfile::tempdir().expect("temp dir");
        let workspace = temp.path().join("fork-workspace");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let forker = production_session_forker(Arc::new(RegistryTestProvider {
            workspace: workspace.clone(),
        }));
        let snapshot = SnapshotRef {
            id: "snap".to_string(),
            label: None,
            provider: SnapshotProviderKind::AgentHarborFs,
            meta: HashMap::new(),
        };
        // The recorded session ID is an Agent Harbor ID, not a thread UUID.
        let timeline = codex_timeline(Some("0.162.1"));
        assert!(uuid::Uuid::parse_str(&timeline.session.session_id).is_err());
        let forked = forker
            .fork_session_with_messages(
                &snapshot,
                &timeline,
                timeline.len(),
                &["earlier queued turn".to_string(), "queued turn".to_string()],
                AgentType::Codex,
            )
            .await
            .expect("time-travel fork");

        let thread_id = forked.session_content.native_session_id.clone().expect("a thread id");
        uuid::Uuid::parse_str(&thread_id).expect("the thread id is a UUID");
        let codex_home = workspace.join(".codex");
        assert_eq!(
            forked.session_file_path,
            codex_home.join(ah_core::agent_paths::codex_rollout_relative_path(
                &thread_id,
                timeline.session.started_at,
            ))
        );

        let written = std::fs::read_to_string(&forked.session_file_path).expect("read fork");
        let lines: Vec<serde_json::Value> =
            written.lines().map(|line| serde_json::from_str(line).expect("JSON")).collect();
        let header = &lines[0];
        assert_eq!(header["type"], "session_meta");
        assert!(header["payload"].get("meta").is_none(), "{header}");
        assert_eq!(header["payload"]["id"], thread_id.as_str());
        assert_eq!(
            header["payload"]["cwd"],
            workspace.to_string_lossy().as_ref()
        );
        for line in &lines[1..] {
            let kind = line["type"].as_str().expect("a line type");
            assert!(
                matches!(kind, "response_item" | "event_msg"),
                "codex skips any other body line: {line}"
            );
        }
        let last_message = lines
            .iter()
            .rev()
            .find(|line| line["type"] == "response_item")
            .expect("a response item");
        assert_eq!(last_message["payload"]["role"], "user");
        assert_eq!(
            last_message["payload"]["content"][0]["text"],
            "earlier queued turn"
        );
        // The last queued turn is the prompt `codex resume <uuid>` is launched
        // with (`codex exec resume` refuses to start without one), so it is
        // not also a turn of the rollout.
        assert!(!written.contains("\"queued turn\""), "{written}");
        assert_eq!(
            forked.launch_config.launch_prompt().as_deref(),
            Some("queued turn")
        );

        let args = forked.launch_config.to_cli_args().unwrap();
        assert_eq!(args[..2], ["resume".to_string(), thread_id.clone()]);
        // The launcher carries the rollout into the CODEX_HOME Codex runs with
        // (`crate::resumed_session`); the launch names no home of its own.
        assert!(
            forked.launch_config.env_vars.is_empty(),
            "{:?}",
            forked.launch_config.env_vars
        );
    }

    /// The time-travel fork (snapshot branch + regenerated session + queued
    /// turn) and the in-place fork both stamp the recorded version, and fall
    /// back to the installed Claude Code's when the timeline records none.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn forks_stamp_the_recorded_version_else_the_installed_one() {
        let temp = tempfile::tempdir().expect("temp dir");
        let workspace = temp.path().join("fork-workspace");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let mut forker = SessionForker::new(Arc::new(RegistryTestProvider {
            workspace: workspace.clone(),
        }));
        forker.register_writer(
            AgentType::ClaudeCode,
            Arc::new(ClaudeCodeSessionWriter::for_forks_with_installed_version(
                || Ok("2.1.300".to_string()),
            )),
        );
        let snapshot = SnapshotRef {
            id: "snap".to_string(),
            label: None,
            provider: SnapshotProviderKind::AgentHarborFs,
            meta: HashMap::new(),
        };

        for (recorded, expected) in [(Some("2.1.42"), "2.1.42"), (None, "2.1.300")] {
            let timeline = claude_timeline(&workspace, recorded);
            let forked = forker
                .fork_session_with_messages(
                    &snapshot,
                    &timeline,
                    timeline.len(),
                    &["queued turn".to_string(), "launch prompt".to_string()],
                    AgentType::ClaudeCode,
                )
                .await
                .expect("time-travel fork");
            let versions = file_versions(&forked.session_file_path);
            assert_eq!(
                versions.len(),
                3,
                "two forked entries and the earlier queued turn (the last is the launch prompt)"
            );
            assert!(
                versions.iter().all(|v| v == expected),
                "{recorded:?}: {versions:?}"
            );

            let agent_home = temp.path().join(format!("home-{expected}"));
            let fork = forker
                .fork_session_in_place(
                    &timeline,
                    timeline.len(),
                    &[],
                    AgentType::ClaudeCode,
                    &ah_core::InPlaceForkTarget {
                        working_dir: workspace.clone(),
                        agent_home,
                    },
                )
                .expect("in-place fork");
            let versions = file_versions(&fork.session_file_path);
            assert_eq!(versions.len(), 2);
            assert!(
                versions.iter().all(|v| v == expected),
                "{recorded:?}: {versions:?}"
            );
        }
    }

    /// With no recorded version and no determinable installed Claude Code the
    /// fork fails before writing a session file, rather than guessing.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_fork_with_no_version_anywhere_fails_cleanly() {
        let temp = tempfile::tempdir().expect("temp dir");
        let mut forker = SessionForker::new(Arc::new(RegistryTestProvider {
            workspace: temp.path().to_path_buf(),
        }));
        forker.register_writer(
            AgentType::ClaudeCode,
            Arc::new(ClaudeCodeSessionWriter::for_forks_with_installed_version(
                || Err("`claude` was not found on PATH".to_string()),
            )),
        );
        let timeline = claude_timeline(temp.path(), None);
        let err = forker
            .fork_session_in_place(
                &timeline,
                timeline.len(),
                &[],
                AgentType::ClaudeCode,
                &ah_core::InPlaceForkTarget {
                    working_dir: temp.path().to_path_buf(),
                    agent_home: temp.path().join("home"),
                },
            )
            .expect_err("no version to stamp");
        assert!(err.to_string().contains("Claude Code version"), "{err}");
        assert!(
            !temp.path().join("home").join(".claude").exists(),
            "nothing written"
        );
    }
}
