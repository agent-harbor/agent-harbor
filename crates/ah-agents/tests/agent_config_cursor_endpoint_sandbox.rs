// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Cursor CLI launcher's own sandbox choice yields to
//! `agent-config.agent-sandbox` (`specs/Shared-Agent-Configuration/Agent-Sandbox.md`:
//! "With the table absent, each launcher keeps its current choice").
//!
//! On its endpoint path (an LLM endpoint or a mock server) the launcher
//! seeds `cli-config.json` in the managed home with `sandbox.mode =
//! "disabled"`, and that key is Cursor's other source of the mode besides
//! `--sandbox enabled|disabled` (`docs/research/Agent-Configuration-Survey-2026-12/Agent-Specific-Concepts.md`
//! § Cursor CLI; no measurement of which of the two wins is recorded).
//! When the table sets the sandbox, the seeded mode must agree with the
//! `--sandbox` argument the launch carries rather than contradict it
//! (`issues/2026-12-10-the-cursor-cli-and-minimax-code-launchers-drop-the-agent-config-launch-arguments-the-report-calls-delivered.org`).
//!
//! The endpoint path copies Cursor's files from the real user home, so this
//! test points the real home at an empty directory (`_AH_TEST_HOME`): it is
//! the only test of this binary, so changing the process environment races
//! with nothing.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use ah_agents::AgentExecutor as _;
use ah_agents::agent_config::delivery::{AgentHome, DeliveryContext};
use ah_agents::agent_config::{AgentConfigInputs, LaunchFacts, TargetAgent, plan_for_launch};
use ah_config_types::agent_config::{NoConsent, resolve_agent_config};
use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef, SessionPolicy};
use ah_config_types::sandbox_profiles::ConfigLayerView;
use ah_domain_types::AgentSoftware;
use serde_json::Value;

/// The Cursor CLI version the agent-sandbox record holds from.
const CURSOR_VERSION: &str = "2026.10.22-27dcf5f";

/// A per-test log under `.result/agent-config-cursor-tests/`, named on
/// failure only.
struct TestLog {
    file: fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let root =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.result/agent-config-cursor-tests");
        fs::create_dir_all(&root).expect("create the log directory");
        let (file, path) = tempfile::Builder::new()
            .prefix(&format!("{name}-"))
            .suffix(".log")
            .tempfile_in(root)
            .expect("create the log")
            .keep()
            .expect("keep the log");
        Self { file, path }
    }

    fn record(&mut self, label: &str, value: impl std::fmt::Debug) {
        let _ = writeln!(self.file, "== {label}\n{value:#?}");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = self.file.metadata().map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "agent-config Cursor test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// The agent-config launch arguments `ah` hands the Cursor CLI launcher for
/// one user-layer `[agent-config]` document, planned by the real translator
/// for a launch in `home` and `workspace`.
fn planned_launch_args(toml_text: &str, home: &Path, workspace: &Path) -> Vec<String> {
    let document: Value =
        serde_json::to_value(toml::from_str::<toml::Value>(toml_text).expect("valid TOML"))
            .expect("TOML as JSON");
    let layer = ConfigLayerView {
        scope: ScopeRef::new("user", ConfigScopeTier::Configured),
        origin: None,
        document,
    };
    let resolution = resolve_agent_config(
        std::slice::from_ref(&layer),
        SessionPolicy::UNRESTRICTED,
        &NoConsent,
    );
    assert!(resolution.faults.is_empty(), "{:?}", resolution.faults);
    let inputs = AgentConfigInputs {
        resolution: &resolution,
        extensions: Vec::new(),
        consent: &NoConsent,
        hook_runtime: Default::default(),
    };
    let context = DeliveryContext {
        session_dir: home.with_file_name("session"),
        home: AgentHome::Managed(home.to_path_buf()),
        workspace: workspace.to_path_buf(),
        first_turn: true,
    };
    let plan = plan_for_launch(
        &inputs,
        &TargetAgent::new(AgentSoftware::CursorCli, Some(CURSOR_VERSION.to_string())),
        &context,
        &LaunchFacts {
            non_interactive: Some(true),
            ..LaunchFacts::default()
        },
    );
    plan.launch_args().to_vec()
}

/// The seeded `cli-config.json` agrees with the table's `--sandbox`, and with
/// no table keeps the launcher's own choice; the network stays the
/// launcher's (`allow_all`, the Cursor CLI row of Agent-Sandbox.md).
#[tokio::test]
async fn agent_config_sandbox_decides_the_cursor_cli_endpoint_seeded_mode() {
    let mut log = TestLog::new("agent_config_sandbox_decides_the_cursor_cli_endpoint_seeded_mode");
    let root = tempfile::tempdir().expect("tempdir");
    let real_home = root.path().join("real-home");
    fs::create_dir_all(&real_home).expect("create the real home");
    // SAFETY (process environment): this is the only test of this binary, and
    // it sets the variable before any launcher reads it.
    unsafe { std::env::set_var("_AH_TEST_HOME", &real_home) };

    for (table, mode) in [
        ("[agent-config.agent-sandbox]\nenabled = true\n", "enabled"),
        (
            "[agent-config.agent-sandbox]\nenabled = false\n",
            "disabled",
        ),
        ("", "disabled"),
    ] {
        let launch = root.path().join(format!("launch-{mode}-{}", table.len()));
        let home = launch.join("home");
        let workspace = launch.join("workspace");
        fs::create_dir_all(&home).expect("create the managed home");
        fs::create_dir_all(&workspace).expect("create the workspace");
        let planned = planned_launch_args(table, &home, &workspace);
        log.record(&format!("{table:?}: planned"), &planned);
        assert_eq!(
            planned.windows(2).any(|pair| pair[0] == "--sandbox"),
            !table.is_empty(),
            "{planned:?}"
        );

        // The endpoint path: credentials are copied into the managed home and
        // the launch is routed to an LLM endpoint.
        let mut config = ah_agents::AgentLaunchConfig::new(&home)
            .working_dir(&workspace)
            .interactive(false)
            .copy_credentials(true)
            .api_server("http://127.0.0.1:9")
            .api_key("not-a-real-key")
            .prompt("fix the failing test");
        config.agent_config_args = planned.clone();
        let command = ah_agents::cursor::CursorAgent::new()
            .prepare_launch(config)
            .await
            .expect("prepare the Cursor CLI launch");
        let argv: Vec<String> = command
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        log.record(&format!("{table:?}: argv"), &argv);
        assert!(
            argv.windows(2).any(|pair| pair[0] == "--endpoint"),
            "the launch takes the endpoint path: {argv:?}"
        );
        assert_eq!(
            argv.windows(2).any(|pair| pair[0] == "--sandbox" && pair[1] == mode),
            !table.is_empty(),
            "{argv:?}"
        );

        for file in [".cursor/cli-config.json", ".config/cursor/cli-config.json"] {
            let seeded: Value = serde_json::from_str(
                &fs::read_to_string(home.join(file)).expect("the seeded cli-config.json"),
            )
            .expect("JSON");
            log.record(&format!("{table:?}: {file}"), &seeded);
            assert_eq!(seeded["sandbox"]["mode"], mode, "{file}: {seeded}");
            assert_eq!(
                seeded["sandbox"]["networkAccess"], "allow_all",
                "{file}: {seeded}"
            );
        }
    }
}
