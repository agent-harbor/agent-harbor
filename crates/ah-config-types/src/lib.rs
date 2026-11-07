// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Distributed, strongly-typed configuration structs for Agent Harbor modules.
//!
//! This crate provides the individual configuration types that are used by different
//! parts of the agent-harbor system. These types are designed to be extracted from
//! the final merged configuration JSON.
//!
//! The `UiRoot` struct gets flattened into the main schema, while other structs
//! like `RepoConfig` remain as nested sections.

pub mod account_limits;
pub mod account_policy;
pub mod ask;
pub mod branch;
pub mod breakage_reports;
pub mod bundles;
pub mod command_execution;
pub mod credential_storage;
pub mod custom_llm_providers;
pub mod data_sources;
pub mod duration;
pub mod execution_profiles;
pub mod experimental;
pub mod extensions;
pub mod fleetctl;
pub mod history;
pub mod import;
pub mod inbound_email;
pub mod inbox;
pub mod llm_policy;
pub mod llm_provider;
pub mod llm_proxy;
pub mod manager;
pub mod milestones;
pub mod monitoring;
pub mod network;
pub mod org;
pub mod plugin_host;
pub mod policy_floor;
pub mod project_materializers;
pub mod rendezvous;
pub mod repo;
pub mod repositories;
pub mod research;
pub mod sandbox;
pub mod sandbox_defaults;
pub mod sandbox_profiles;
pub mod screen_activity;
pub mod secret_shielding;
pub mod server;
pub mod session_trust;
pub mod sharing;
pub mod starting_point;
pub mod sudo;
pub mod telemetry;
pub mod ui;
pub mod upgrades;

#[cfg(test)]
mod manager_config_tests {
    use std::io::Write;
    struct TestLog {
        file: std::fs::File,
        path: std::path::PathBuf,
    }
    impl TestLog {
        fn new() -> Self {
            let root =
                std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.result/fm1-tests");
            std::fs::create_dir_all(&root).unwrap();
            let (file, path) = tempfile::Builder::new()
                .prefix("manager-config-")
                .suffix(".log")
                .tempfile_in(root)
                .unwrap()
                .keep()
                .unwrap();
            Self { file, path }
        }
        fn record(&mut self, value: impl std::fmt::Debug) {
            writeln!(self.file, "{value:#?}").unwrap();
        }
    }
    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let _ = writeln!(
                    std::io::stderr(),
                    "FM1 config test log: {} ({} bytes)",
                    self.path.display(),
                    self.file.metadata().map(|m| m.len()).unwrap_or(0)
                );
            }
        }
    }

    // No mocks: real TOML deserialization of the shared configuration types.
    use crate::manager::*;
    use serde::Deserialize;

    #[test]
    fn test_manager_config_sections_deserialization_and_defaults() {
        let mut log = TestLog::new();
        #[derive(Debug, Deserialize)]
        struct Root {
            #[serde(default)]
            manager_agent: ManagerAgentConfig,
            #[serde(default)]
            fleet_manager: FleetManagerConfig,
        }
        let defaults: Root = toml::from_str("").unwrap();
        log.record(&defaults);
        assert_eq!(
            defaults.manager_agent.context.workspace_index_path,
            ".ah/workspace-index.md"
        );
        assert_eq!(
            defaults.manager_agent.context.manager_journal_dir,
            ".ah/manager-journal"
        );
        assert_eq!(
            defaults.manager_agent.context.manager_behavior_paths,
            ["AGENTS.md", ".ah/manager"]
        );
        assert_eq!(
            defaults.manager_agent.autonomy.autonomy_doc_path,
            ".ah/autonomy.md"
        );
        assert!(defaults.manager_agent.autonomy.track_operator_response_latency);
        assert!(defaults.manager_agent.autonomy.track_concurrent_sessions);
        assert_eq!(
            defaults.manager_agent.campaign.context_token_budget,
            150_000
        );
        assert_eq!(
            defaults.manager_agent.campaign.manager_journal_window_tokens,
            30_000
        );
        assert_eq!(
            defaults.manager_agent.campaign.conversation_stickiness_secs,
            1_800
        );
        assert_eq!(
            defaults.manager_agent.distillation.mode,
            DistillationMode::Both
        );
        assert_eq!(
            defaults.manager_agent.distillation.approval,
            DistillationApproval::PostHocReview
        );
        assert!(!defaults.fleet_manager.enabled);
        assert_eq!(defaults.fleet_manager.workspaces, ["*"]);
        assert_eq!(defaults.fleet_manager.manager_journal_dir, None);
        assert_eq!(
            defaults.fleet_manager.journal_dir(&defaults.manager_agent.context),
            ".ah/manager-journal"
        );
        assert_eq!(defaults.fleet_manager.context_token_budget, 200_000);
        assert_eq!(defaults.fleet_manager.manager_journal_window_tokens, 40_000);
        assert_eq!(defaults.fleet_manager.conversation_stickiness_secs, 1_800);
        assert_eq!(defaults.fleet_manager.agent, "claude");
        assert_eq!(defaults.fleet_manager.model, "opus");
        let custom: Root = toml::from_str(
            r#"
[manager_agent.context]
workspace-index-path = "context/index.md"
manager-journal-dir = "journal"
manager-behavior-paths = ["OPERATIONS.md"]
[manager_agent.autonomy]
autonomy-doc-path = "AUTONOMY.md"
track-operator-response-latency = false
track-concurrent-sessions = false
[manager_agent.campaign]
context-token-budget = 160000
manager-journal-window-tokens = 31000
conversation-stickiness-secs = 1900
[manager_agent.distillation]
mode = "inline"
approval = "require-approval"
[fleet_manager]
enabled = true
workspaces = ["work"]
manager-journal-dir = "fleet-journal"
context-token-budget = 210000
manager-journal-window-tokens = 41000
conversation-stickiness-secs = 2000
agent = "codex"
model = "custom"
"#,
        )
        .unwrap();
        log.record(&custom);
        assert_eq!(
            custom.manager_agent.context.workspace_index_path,
            "context/index.md"
        );
        assert_eq!(custom.manager_agent.context.manager_journal_dir, "journal");
        assert_eq!(
            custom.manager_agent.context.manager_behavior_paths,
            ["OPERATIONS.md"]
        );
        assert_eq!(
            custom.manager_agent.autonomy.autonomy_doc_path,
            "AUTONOMY.md"
        );
        assert!(!custom.manager_agent.autonomy.track_operator_response_latency);
        assert!(!custom.manager_agent.autonomy.track_concurrent_sessions);
        assert_eq!(
            custom.manager_agent.campaign,
            CampaignManagerConfig {
                context_token_budget: 160_000,
                manager_journal_window_tokens: 31_000,
                conversation_stickiness_secs: 1_900
            }
        );
        assert_eq!(
            custom.manager_agent.distillation.mode,
            DistillationMode::Inline
        );
        assert_eq!(
            custom.manager_agent.distillation.approval,
            DistillationApproval::RequireApproval
        );
        assert_eq!(
            custom.fleet_manager,
            FleetManagerConfig {
                enabled: true,
                workspaces: vec!["work".into()],
                manager_journal_dir: Some("fleet-journal".into()),
                context_token_budget: 210_000,
                manager_journal_window_tokens: 41_000,
                conversation_stickiness_secs: 2_000,
                agent: "codex".into(),
                model: "custom".into()
            }
        );
        assert_eq!(
            custom.fleet_manager.journal_dir(&custom.manager_agent.context),
            "fleet-journal"
        );
        assert_eq!(
            FleetManagerConfig::default().journal_dir(&custom.manager_agent.context),
            "journal"
        );
        let retained: Root = toml::from_str(
            r#"
[manager_agent]
enabled = true
heartbeat_interval_secs = 14400
[manager_agent.heartbeat]
completion_notify = true
[manager_agent.routing]
always_cite_specs = true
[manager_agent.llm-policy]
triage-mode = "manifest-only"
allowed-providers = ["anthropic"]
allowed-accounts = ["work"]
"#,
        )
        .unwrap();
        log.record(&retained);
        let policy = retained.manager_agent.llm_policy.unwrap();
        assert_eq!(policy.triage_mode, Some(TriageMode::ManifestOnly));
        assert_eq!(policy.allowed_providers, Some(vec!["anthropic".into()]));
        assert_eq!(policy.allowed_accounts, Some(vec!["work".into()]));
        for section in [
            "context",
            "autonomy",
            "campaign",
            "distillation",
            "llm-policy",
        ] {
            let input = format!("[manager_agent.{section}]\nmisspelled-path = 'bad'");
            let error = toml::from_str::<Root>(&input).unwrap_err();
            log.record(&error);
            assert!(error.to_string().contains("unknown field"), "{error}");
        }
        let error = toml::from_str::<Root>("[fleet_manager]\nunknown = true").unwrap_err();
        log.record(&error);
        assert!(error.to_string().contains("unknown field"), "{error}");
        for mode in ["fork", "inline", "both", "off"] {
            let parsed: ManagerDistillationConfig =
                toml::from_str(&format!("mode = {mode:?}")).unwrap();
            assert_eq!(serde_json::to_value(parsed.mode).unwrap(), mode);
        }
        for invalid in ["mode = 'unknown'", "approval = 'unknown'"] {
            let error = toml::from_str::<ManagerDistillationConfig>(invalid).unwrap_err();
            log.record(&error);
            assert!(error.to_string().contains("unknown variant"), "{error}");
        }
    }
}
