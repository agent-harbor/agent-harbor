// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Production registration of agent session writers for [`SessionForker`].
//!
//! Call [`register_production_session_writers`] when constructing a
//! [`SessionForker`] on REST/time-travel launch paths so all supported agents
//! can generate forked session files.

use ah_core::{AgentType, SessionForker};
use ah_fs_snapshots_traits::FsSnapshotProvider;
use std::sync::Arc;

use crate::claude_code::ClaudeCodeSessionWriter;
use crate::codex_session::CodexSessionWriter;
use crate::gemini_session::GeminiSessionWriter;
use crate::goose::GooseSessionWriter;
use crate::opencode_session::OpenCodeSessionWriter;
use crate::qwen_session::QwenSessionWriter;

#[cfg(feature = "grok-build")]
use crate::grok_session::GrokSessionWriter;

/// Register all production session writers on the given [`SessionForker`].
///
/// This is the canonical registration site for REST/time-travel session
/// branching. Each supported [`AgentType`] gets an [`ah_core::AgentSessionWriter`]
/// implementation used to synthesize trimmed `chat_history.jsonl` (or equivalent)
/// files at snapshot boundaries.
pub fn register_production_session_writers(forker: &mut SessionForker) {
    forker.register_writer(
        AgentType::ClaudeCode,
        Arc::new(ClaudeCodeSessionWriter::default()),
    );
    forker.register_writer(
        AgentType::Codex,
        Arc::new(CodexSessionWriter::new("0.1.0".to_string())),
    );
    forker.register_writer(AgentType::Goose, Arc::new(GooseSessionWriter::new()));
    forker.register_writer(AgentType::OpenCode, Arc::new(OpenCodeSessionWriter::new()));
    forker.register_writer(AgentType::Gemini, Arc::new(GeminiSessionWriter::new()));
    forker.register_writer(AgentType::Qwen, Arc::new(QwenSessionWriter::new()));

    #[cfg(feature = "grok-build")]
    forker.register_writer(AgentType::Grok, Arc::new(GrokSessionWriter::new()));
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

    struct RegistryTestProvider;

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
                exec_path: PathBuf::from("/tmp/registry-test"),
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

    #[test]
    fn register_production_session_writers_includes_grok() {
        let provider = Arc::new(RegistryTestProvider);
        let mut forker = SessionForker::new(provider);
        register_production_session_writers(&mut forker);

        assert!(forker.has_writer(&AgentType::ClaudeCode));
        assert!(forker.has_writer(&AgentType::Codex));
        assert!(forker.has_writer(&AgentType::Goose));
        assert!(forker.has_writer(&AgentType::OpenCode));
        assert!(forker.has_writer(&AgentType::Gemini));
        assert!(forker.has_writer(&AgentType::Qwen));

        #[cfg(feature = "grok-build")]
        {
            assert!(forker.has_writer(&AgentType::Grok));
            let writer = forker.get_writer(&AgentType::Grok).expect("grok writer");
            assert_eq!(writer.agent_type(), AgentType::Grok);
            assert_eq!(writer.file_extension(), "jsonl");
        }
    }

    #[test]
    fn production_session_forker_includes_grok() {
        let provider = Arc::new(RegistryTestProvider);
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
}
