// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Manager configuration through the real file loader, CLI typed view and `ah`
//! executable. Temporary user, repo, repo-user and explicit CLI files contend
//! for individual nested keys. No mocks: typed extraction uses `Config`, the
//! command uses the production startup loader, and rejection twins change one
//! nested key in the otherwise valid explicit file. Each test keeps a unique
//! full log and prints its path and size only on failure.

use ah_process_output::ReliableOutput;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct TestLog {
    file: std::fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new() -> Self {
        let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.result/fm1-tests");
        std::fs::create_dir_all(&directory).unwrap();
        let (file, path) = tempfile::Builder::new()
            .prefix("manager-cli-")
            .suffix(".log")
            .tempfile_in(directory)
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
                "Manager CLI test log: {} ({} bytes)",
                self.path.display(),
                self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0)
            );
        }
    }
}

fn run(home: &Path, repo: &Path, config: &Path, key: &str, log: &mut TestLog) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
    // Inherited AH_* values must not insert a higher-precedence test-runner
    // setting, credentials, or a workspace enrollment into this fixture.
    for (key, _) in std::env::vars_os().filter(|(key, _)| key.to_string_lossy().starts_with("AH_"))
    {
        command.env_remove(key);
    }
    let output = command
        .current_dir(repo)
        .env("AH_HOME", home)
        .env("AH_LOG_LEVEL", "error")
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("XDG_CONFIG_HOME", home.join("xdg"))
        .env("ProgramData", home.join("program-data"))
        .env_remove("TMUX")
        .args(["--config", config.to_str().unwrap(), "config", "get", key])
        .reliable_output()
        .unwrap();
    log.record((
        &command,
        &output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    ));
    output
}

#[test]
fn test_manager_configuration_layered_loading_and_cli() {
    use ah_config_types::manager::{DistillationApproval, DistillationMode, TriageMode};
    let mut log = TestLog::new();
    let scratch = tempfile::tempdir().unwrap();
    let home = scratch.path().join("home");
    let repo = scratch.path().join("repo");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(repo.join(".agents")).unwrap();
    // The repository marker is enough for real configuration discovery; no Git
    // operations or agent processes participate in `ah config get`.
    std::fs::create_dir(repo.join(".git")).unwrap();
    let system = scratch.path().join("system.toml");
    std::fs::write(&system, "").unwrap();
    std::fs::write(
        home.join("config.toml"),
        r#"
[manager_agent]
enabled = true
heartbeat_interval_secs = 14400
[manager_agent.heartbeat]
completion_notify = true
[manager_agent.llm-policy]
triage-mode = "manifest-only"
allowed-providers = ["anthropic"]
allowed-accounts = ["work"]
[manager_agent.context]
manager-journal-dir = "user/journal"
[manager_agent.campaign]
context-token-budget = 151000
[fleet_manager]
enabled = true
context-token-budget = 201000
"#,
    )
    .unwrap();
    let repo_file = repo.join(".agents/config.toml");
    std::fs::write(
        &repo_file,
        r#"
[manager_agent.context]
manager-journal-dir = "repo/journal"
workspace-index-path = "repo/index.md"
[manager_agent.campaign]
context-token-budget = 152000
[fleet_manager]
context-token-budget = 202000
"#,
    )
    .unwrap();
    let repo_user = repo.join(".agents/config.user.toml");
    std::fs::write(
        &repo_user,
        r#"
[manager_agent.context]
manager-journal-dir = "repo-user/journal"
[manager_agent.campaign]
context-token-budget = 153000
[fleet_manager]
context-token-budget = 203000
"#,
    )
    .unwrap();
    let explicit = scratch.path().join("explicit.toml");
    let explicit_body = r#"
[manager_agent.context]
manager-journal-dir = "explicit/journal"
[manager_agent.autonomy]
track-concurrent-sessions = false
[manager_agent.campaign]
context-token-budget = 154000
[manager_agent.distillation]
mode = "inline"
approval = "require-approval"
[fleet_manager]
context-token-budget = 204000
"#;
    std::fs::write(&explicit, explicit_body).unwrap();
    let paths = config_core::paths::Paths {
        system,
        user: home.join("config.toml"),
        repo: Some(repo_file),
        repo_user: Some(repo_user),
        cli_config: Some(explicit.clone()),
    };
    // Observe each file scope winning before adding the next one. Otherwise
    // an ignored repo-user layer could be hidden by the later explicit file.
    for (include_repo, include_repo_user, campaign_budget, fleet_budget, journal) in [
        (false, false, 151_000, 201_000, "user/journal"),
        (true, false, 152_000, 202_000, "repo/journal"),
        (true, true, 153_000, 203_000, "repo-user/journal"),
    ] {
        let mut stage = paths.clone();
        stage.cli_config = None;
        if !include_repo {
            stage.repo = None;
        }
        if !include_repo_user {
            stage.repo_user = None;
        }
        let resolved = config_core::load_all(&stage, None).unwrap();
        log.record((&stage, &resolved.json, &resolved.layer_errors));
        assert!(resolved.layer_errors.is_empty());
        let config: ah_cli::config::Config = serde_json::from_value(resolved.json).unwrap();
        let manager = config.manager_agent().unwrap();
        let fleet = config.fleet_manager().unwrap();
        assert_eq!(manager.campaign.context_token_budget, campaign_budget);
        assert_eq!(fleet.context_token_budget, fleet_budget);
        assert_eq!(manager.context.manager_journal_dir, journal);
        assert_eq!(fleet.journal_dir(&manager.context), journal);
    }
    // Ordinary file loading followed by exactly the CLI's production typed
    // extraction. Partial higher layers must not inject defaults over values
    // contributed by lower layers.
    let resolved = config_core::load_all(&paths, None).unwrap();
    log.record(&resolved.json);
    assert!(
        resolved.layer_errors.is_empty(),
        "{:?}",
        resolved.layer_errors
    );
    let config: ah_cli::config::Config = serde_json::from_value(resolved.json.clone()).unwrap();
    log.record(&config);
    let manager = config.manager_agent().unwrap();
    let fleet = config.fleet_manager().unwrap();
    assert_eq!(manager.context.workspace_index_path, "repo/index.md");
    assert_eq!(manager.context.manager_journal_dir, "explicit/journal");
    assert_eq!(
        manager.context.manager_behavior_paths,
        ["AGENTS.md", ".ah/manager"]
    );
    assert_eq!(manager.campaign.context_token_budget, 154_000);
    assert_eq!(manager.campaign.manager_journal_window_tokens, 30_000);
    assert!(!manager.autonomy.track_concurrent_sessions);
    assert!(manager.autonomy.track_operator_response_latency);
    assert_eq!(manager.distillation.mode, DistillationMode::Inline);
    assert_eq!(
        manager.distillation.approval,
        DistillationApproval::RequireApproval
    );
    let policy = manager.llm_policy.as_ref().unwrap();
    assert_eq!(policy.triage_mode, Some(TriageMode::ManifestOnly));
    assert_eq!(policy.allowed_providers, Some(vec!["anthropic".into()]));
    assert_eq!(policy.allowed_accounts, Some(vec!["work".into()]));
    assert!(fleet.enabled);
    assert_eq!(fleet.context_token_budget, 204_000);
    assert_eq!(fleet.manager_journal_window_tokens, 40_000);
    assert_eq!(fleet.journal_dir(&manager.context), "explicit/journal");
    assert_eq!(resolved.json["manager_agent"]["enabled"], true);
    assert_eq!(
        resolved.json["manager_agent"]["heartbeat_interval_secs"],
        14400
    );
    assert_eq!(
        resolved.json["manager_agent"]["heartbeat"]["completion_notify"],
        true
    );
    for (key, expected) in [
        (
            "manager_agent.context.manager-journal-dir",
            "explicit/journal",
        ),
        (
            "manager_agent.context.workspace-index-path",
            "repo/index.md",
        ),
        ("manager_agent.campaign.context-token-budget", "154000"),
        ("fleet_manager.context-token-budget", "204000"),
        ("manager_agent.heartbeat_interval_secs", "14400"),
        ("manager_agent.llm-policy.triage-mode", "manifest-only"),
    ] {
        let output = run(&home, &repo, &explicit, key, &mut log);
        assert!(output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stdout).contains(expected),
            "{key}: see log"
        );
    }
    // Flags use the same merger above the explicit file, while unrelated nested
    // keys from that file and the repo remain intact in the typed view.
    let flags = serde_json::json!({"fleet_manager":{"context-token-budget": 205000}});
    let flagged = config_core::load_all(&paths, Some(&flags)).unwrap();
    log.record(&flagged.json);
    let config: ah_cli::config::Config = serde_json::from_value(flagged.json).unwrap();
    assert_eq!(config.fleet_manager.unwrap().context_token_budget, 205_000);
    assert_eq!(
        config.manager_agent.unwrap().context.manager_journal_dir,
        "explicit/journal"
    );

    // The production merger keeps the lower value when an overlay supplies
    // null. Accepted optional parents must retain this existing no-op policy.
    let null_parents = serde_json::json!({"manager_agent": null, "fleet_manager": null});
    let resolved = config_core::load_all(&paths, Some(&null_parents)).unwrap();
    log.record(&resolved.json);
    let config: ah_cli::config::Config = serde_json::from_value(resolved.json).unwrap();
    assert_eq!(
        config.manager_agent().unwrap().context.manager_journal_dir,
        "explicit/journal"
    );
    assert_eq!(
        config.manager_agent().unwrap().campaign.context_token_budget,
        154_000
    );
    assert_eq!(
        config.fleet_manager().unwrap().context_token_budget,
        204_000
    );
    let mut db_paths = paths.clone();
    db_paths.repo_user = None;
    db_paths.cli_config = None;
    let fragments = [config_core::InjectedLayer::new(
        config_core::Scope::DbRepo,
        null_parents.clone(),
    )];
    let resolved = config_core::load_all_with_injected(&db_paths, None, &fragments).unwrap();
    log.record(&resolved.json);
    let config: ah_cli::config::Config = serde_json::from_value(resolved.json).unwrap();
    assert_eq!(
        config.manager_agent().unwrap().context.manager_journal_dir,
        "repo/journal"
    );
    assert_eq!(
        config.manager_agent().unwrap().campaign.context_token_budget,
        152_000
    );
    assert_eq!(
        config.fleet_manager().unwrap().context_token_budget,
        202_000
    );

    // With no lower table, the same real JSON flag/fragment boundaries produce
    // None in the CLI's optional typed view. No environment globals are changed.
    let empty_paths = config_core::paths::Paths {
        system: scratch.path().join("absent-system.toml"),
        user: scratch.path().join("absent-user.toml"),
        repo: None,
        repo_user: None,
        cli_config: None,
    };
    for resolved in [
        config_core::load_all(&empty_paths, Some(&null_parents)).unwrap(),
        config_core::load_all_with_injected(&empty_paths, None, &fragments).unwrap(),
    ] {
        log.record(&resolved.json);
        assert!(resolved.layer_errors.is_empty());
        config_core::loader::validate_against_schema(&resolved.json).unwrap();
        let config: ah_cli::config::Config = serde_json::from_value(resolved.json).unwrap();
        assert!(config.manager_agent().is_none());
        assert!(config.fleet_manager().is_none());
    }

    for (from, to, diagnostic) in [
        (
            "manager-journal-dir =",
            "misspelled-path =",
            "manager_agent.context",
        ),
        (
            "mode = \"inline\"",
            "mode = \"invalid\"",
            "manager_agent.distillation.mode",
        ),
        (
            "approval = \"require-approval\"",
            "approval = \"invalid\"",
            "manager_agent.distillation.approval",
        ),
    ] {
        std::fs::write(&explicit, explicit_body.replacen(from, to, 1)).unwrap();
        let output = run(
            &home,
            &repo,
            &explicit,
            "fleet_manager.context-token-budget",
            &mut log,
        );
        assert!(
            !output.status.success(),
            "invalid explicit config was accepted"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(explicit.to_str().unwrap()) && stderr.contains(diagnostic),
            "see log"
        );
        if diagnostic == "manager_agent.context" {
            assert!(stderr.contains("misspelled-path"), "see log");
        }
    }
}
