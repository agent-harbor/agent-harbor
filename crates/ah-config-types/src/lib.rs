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
pub mod active_proxy;
pub mod agent_config;
pub mod ask;
pub mod badges;
pub mod branch;
pub mod breakage_reports;
pub mod bundles;
pub mod capability_policy;
pub mod captcha_solver;
pub mod cloud;
pub mod command_execution;
pub mod credential_storage;
pub mod custom_llm_providers;
pub mod data_sources;
pub mod duration;
pub mod execution_profiles;
pub mod experimental;
pub mod extensions;
pub mod fleet_balance;
pub mod fleetctl;
pub mod history;
pub mod host_section;
pub mod import;
pub mod inbound_email;
pub mod inbound_policy;
pub mod inbox;
pub mod intents;
pub mod key_scopes;
pub mod llm_policy;
pub mod llm_provider;
pub mod llm_proxy;
pub mod manager;
pub mod milestones;
pub mod monitoring;
pub mod multiplexer_navigation;
pub mod network;
pub mod notifications;
pub mod org;
pub mod plugin_host;
pub mod policy_floor;
pub mod project_materializers;
pub mod rendezvous;
pub mod repo;
pub mod repositories;
pub mod repository_fetcher;
pub mod research;
pub mod sandbox;
pub mod sandbox_defaults;
pub mod sandbox_profiles;
pub mod screen_activity;
pub mod secret_files;
pub mod secret_shielding;
pub mod semantic_index;
pub mod server;
pub mod session_trust;
pub mod sharing;
pub mod spend;
pub mod starting_point;
pub mod starting_point_definitions;
pub mod status_bar_gutter;
pub mod status_bar_template;
pub mod sudo;
pub mod telemetry;
pub mod third_party_launch;
pub mod ui;
pub mod upgrades;
pub mod vcs_activity_metrics;
pub mod workspace_tools;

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
            defaults.manager_agent.campaign.manager_journal_retain_tokens,
            15_000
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
        assert_eq!(defaults.fleet_manager.manager_journal_retain_tokens, 20_000);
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
manager-journal-retain-tokens = 16000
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
manager-journal-retain-tokens = 21000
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
                manager_journal_retain_tokens: 16_000,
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
                manager_journal_retain_tokens: 21_000,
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

#[cfg(test)]
mod tests {
    use super::org::OrgConfig;
    use super::spend::{SpendPolicyConfig, SubscriptionAccountingMode, UnpricedModelPolicy};

    /// The `[spend]` fragment from `specs/Spend-Circuit-Breakers.md` (all five
    /// windows, both units, thresholds, and one department), plus the
    /// `[org.roles]` budget shape. Pure TOML parsing: no mocks.
    const VALID: &str = r#"
[spend]
daily_usd = 150.00
weekly_usd = 600.00
monthly_usd = 2000.00
daily_tokens = 25_000_000
weekly_tokens = 100_000_000
monthly_tokens = 400_000_000
per_campaign_usd = 50.00
per_campaign_tokens = 8_000_000
per_branch_usd = 15.00
per_branch_tokens = 2_500_000
soft_warn_percent = 80
hard_limit_percent = 100
subscription_accounting = "both"
subscription_window_max_percent = 90
unpriced_model_policy = "refuse"

[spend.departments.platform-engineering]
daily_usd = 100.00
monthly_usd = 1200.00
per_campaign_usd = 40.00
soft_warn_percent = 75
"#;

    const ROLE_VALID: &str = r#"
[[org.roles]]
id = "implementer"
grants = ["*"]

[org.roles.budget]
daily_usd = 80.00
per_campaign_usd = 25.00
per_branch_usd = 10.00
per_branch_tokens = 2_000_000
soft_warn_percent = 80
"#;

    fn parse_spend(toml_str: &str) -> Result<SpendPolicyConfig, toml::de::Error> {
        #[derive(serde::Deserialize)]
        struct Root {
            spend: SpendPolicyConfig,
        }
        toml::from_str::<Root>(toml_str).map(|root| root.spend)
    }

    fn parse_org(toml_str: &str) -> Result<OrgConfig, toml::de::Error> {
        #[derive(serde::Deserialize)]
        struct Root {
            org: OrgConfig,
        }
        toml::from_str::<Root>(toml_str).map(|root| root.org)
    }

    #[test]
    fn test_spend_policy_config_parses_and_rejects_unknown_fields() {
        // Vacuity guard: exact microdollar and token ceilings for all five windows.
        let spend = parse_spend(VALID).expect("valid [spend] fragment must parse");
        let ceilings = spend.ceilings().expect("valid caps must normalise");
        assert_eq!(ceilings.daily.usd_microdollars, Some(150_000_000));
        assert_eq!(ceilings.daily.tokens, Some(25_000_000));
        assert_eq!(ceilings.weekly.usd_microdollars, Some(600_000_000));
        assert_eq!(ceilings.weekly.tokens, Some(100_000_000));
        assert_eq!(ceilings.monthly.usd_microdollars, Some(2_000_000_000));
        assert_eq!(ceilings.monthly.tokens, Some(400_000_000));
        assert_eq!(ceilings.per_campaign.usd_microdollars, Some(50_000_000));
        assert_eq!(ceilings.per_campaign.tokens, Some(8_000_000));
        assert_eq!(ceilings.per_branch.usd_microdollars, Some(15_000_000));
        assert_eq!(ceilings.per_branch.tokens, Some(2_500_000));
        assert_eq!(ceilings.soft_warn_percent, Some(80));
        assert_eq!(ceilings.hard_limit_percent, Some(100));
        assert_eq!(ceilings.subscription_window_max_percent, Some(90));
        assert_eq!(
            ceilings.subscription_accounting,
            Some(SubscriptionAccountingMode::Both)
        );
        assert_eq!(
            ceilings.unpriced_model_policy,
            Some(UnpricedModelPolicy::Refuse)
        );

        let dept = spend.departments.get("platform-engineering").expect("department parsed");
        let dept = dept.ceilings().expect("department caps must normalise");
        assert_eq!(dept.daily.usd_microdollars, Some(100_000_000));
        assert_eq!(dept.monthly.usd_microdollars, Some(1_200_000_000));
        assert_eq!(dept.per_campaign.usd_microdollars, Some(40_000_000));
        assert_eq!(dept.soft_warn_percent, Some(75));
        assert_eq!(
            dept.hard_limit_percent, None,
            "an unset key stays unset, not defaulted"
        );

        let org = parse_org(ROLE_VALID).expect("valid [org.roles.budget] must parse");
        let budget = org.roles[0].budget.as_ref().expect("role budget parsed");
        let role = budget.ceilings().expect("role caps must normalise");
        assert_eq!(role.daily.usd_microdollars, Some(80_000_000));
        assert_eq!(role.per_campaign.usd_microdollars, Some(25_000_000));
        assert_eq!(role.per_branch.usd_microdollars, Some(10_000_000));
        assert_eq!(role.per_branch.tokens, Some(2_000_000));
        assert_eq!(role.soft_warn_percent, Some(80));

        // Negative controls: misspelled keys are parse errors, not uncapped policies.
        let typo = parse_spend("[spend]\nper_campain_usd = 50.0\n")
            .expect_err("`per_campain_usd` must be rejected");
        assert!(
            typo.to_string().contains("per_campain_usd"),
            "error names the key: {typo}"
        );

        let typo =
            parse_spend("[spend]\ndaily_usdd = 10.0\n").expect_err("`daily_usdd` must be rejected");
        assert!(
            typo.to_string().contains("daily_usdd"),
            "error names the key: {typo}"
        );

        let typo = parse_spend("[spend.departments.security-research]\nper_campaign_usdd = 30.0\n")
            .expect_err("a misspelled department key must be rejected");
        assert!(
            typo.to_string().contains("per_campaign_usdd"),
            "error names the key: {typo}"
        );

        let typo = parse_org(
            "[[org.roles]]\nid = \"implementer\"\n\n[org.roles.budget]\ndaily_usdd = 1.0\n",
        )
        .expect_err("a misspelled role-budget key must be rejected");
        assert!(
            typo.to_string().contains("daily_usdd"),
            "error names the key: {typo}"
        );

        // Value-level refusals: negative, non-finite, out-of-range, and inverted thresholds.
        let negative = parse_spend("[spend]\ndaily_usd = -1.0\n").unwrap();
        assert!(
            negative.ceilings().is_err(),
            "a negative USD cap must not normalise"
        );
        let inverted =
            parse_spend("[spend]\nsoft_warn_percent = 95\nhard_limit_percent = 90\n").unwrap();
        assert!(
            inverted.ceilings().is_err(),
            "soft above hard must be refused"
        );
        let over = parse_spend("[spend]\nhard_limit_percent = 101\n").unwrap();
        assert!(
            over.ceilings().is_err(),
            "a percentage above 100 must be refused"
        );
    }
}
