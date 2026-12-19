// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use super::*;
use ah_config_types::manager::ManagerSeedWatch;
use ah_domain_types::manager_feed_launch::ManagerSandbox;
use ah_domain_types::manager_seed::{SeedCall, SeedHandoff, SeedScript, SeedStep};

const S: &str = "4b8d6c3e-2f1a-4c5d-9e7f-0a1b2c3d4e5f";
const F: &str = "0e9d7c6b-5a49-4382-a170-ffeeddccbbaa";

fn seed(watches: bool) -> SeedAssembly {
    SeedAssembly {
        script: SeedScript {
            version: 1,
            agent: "claude".into(),
            steps: vec![SeedStep {
                text: None,
                calls: vec![SeedCall {
                    name: "Read".into(),
                    input: serde_json::json!({"file_path": "/w/AGENTS.md"}),
                }],
            }],
            handoff: SeedHandoff {
                text: "Seeded.".into(),
            },
            watches: vec![],
        },
        system_prompt: "ROLE".into(),
        allowed_tools: vec!["Read".into()],
        watches: if watches {
            vec![ManagerSeedWatch {
                name: "fleet-events".into(),
                command: "ah agent notifications".into(),
                description: None,
            }]
        } else {
            vec![]
        },
        env: BTreeMap::from([("PATH".into(), "/tools/bin".into())]),
        operator_env: BTreeMap::from([("TMUX".into(), "/tmp/tmux-1/default,1,0".into())]),
        sandbox: ManagerSandbox::LocalWithNetwork,
        account: None,
        model: None,
        model_fallback: true,
    }
}

fn resume(conversation: &str) -> Result<Vec<String>> {
    Ok(vec!["--resume".into(), conversation.into()])
}

fn spec_of(args: &[String]) -> serde_json::Value {
    let at = args.iter().position(|a| a == "--manager-feed").expect("a feed spec");
    serde_json::from_str(&args[at + 1]).unwrap()
}

/// S starts non-interactively under its own id with the seed in its spec, the
/// fixed first turn, the system prompt file and the git-status switch; the
/// operator's variables are taken out of its environment.
#[test]
fn the_baseline_plays_the_seed_under_its_own_id() {
    let plan = plan(
        &seed(false),
        Path::new("/home/op/dotfiles"),
        Path::new("/state"),
        S,
        F,
        &resume,
    )
    .unwrap();
    let args = &plan.baseline.args;
    assert_eq!(args[0], "claude");
    assert!(args.contains(&"--non-interactive".to_string()));
    let spec = spec_of(args);
    assert_eq!(spec["role"], "baseline");
    assert_eq!(spec["baseline_conversation"], S);
    assert_eq!(spec["seed"]["steps"][0]["calls"][0]["name"], "Read");
    let tail: Vec<&str> = args.iter().skip_while(|a| *a != "--").map(String::as_str).collect();
    assert_eq!(
        tail,
        vec![
            "--",
            "--session-id",
            S,
            "--append-system-prompt-file",
            "/state/manager-seed/4b8d6c3e-2f1a-4c5d-9e7f-0a1b2c3d4e5f/system-prompt.md"
        ]
    );
    assert!(args.contains(&SEED_START_PROMPT.to_string()));
    assert_eq!(
        plan.baseline.env_set["CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS"],
        "1"
    );
    assert_eq!(plan.baseline.env_set[FORK_ROLE_ENV], "baseline");
    assert_eq!(plan.baseline.env_remove, vec!["TMUX".to_string()]);
    assert!(plan.baseline_ledger.ends_with("capture/baseline/synthesized-turns.jsonl"));
}

/// The operator's fork forks S under its own id, carries no seed, keeps the
/// operator's variables and its role, and shares S's launch configuration.
#[test]
fn the_operator_fork_forks_the_seeded_baseline() {
    let plan = plan(
        &seed(false),
        Path::new("/home/op/dotfiles"),
        Path::new("/state"),
        S,
        F,
        &resume,
    )
    .unwrap();
    let args = &plan.fork.args;
    assert!(!args.contains(&"--non-interactive".to_string()));
    let spec = spec_of(args);
    assert_eq!(spec["role"], "fork");
    assert_eq!(spec["fork_conversation"], F);
    assert!(spec.get("seed").is_none() || spec["seed"].is_null());
    let tail: Vec<&str> = args.iter().skip_while(|a| *a != "--").map(String::as_str).collect();
    assert_eq!(
        &tail[..6],
        &["--", "--resume", S, "--fork-session", "--session-id", F]
    );
    assert_eq!(plan.fork.env_set["TMUX"], "/tmp/tmux-1/default,1,0");
    assert_eq!(plan.fork.env_set[FORK_ROLE_ENV], "operator");
    assert_eq!(plan.fork.env_set["PATH"], "/tools/bin");
    let cwd_at = args.iter().position(|a| a == "--cwd").unwrap();
    assert_eq!(args[cwd_at + 1], "/home/op/dotfiles");
}

/// With watches, the fork's first message names each and says to re-arm it;
/// without, the fork waits for the operator.
#[test]
fn watches_are_armed_through_the_forks_first_message() {
    let with = plan(
        &seed(true),
        Path::new("/w"),
        Path::new("/state"),
        S,
        F,
        &resume,
    )
    .unwrap();
    let message = watches_message(&seed(true)).unwrap();
    assert!(message.contains("`ah agent notifications`") && message.contains("re-arm"));
    assert!(with.fork.args.contains(&message));
    let without = plan(
        &seed(false),
        Path::new("/w"),
        Path::new("/state"),
        S,
        F,
        &resume,
    )
    .unwrap();
    assert!(watches_message(&seed(false)).is_none());
    assert!(!without.fork.args.iter().any(|a| a.contains("Monitor")));
}

/// The registration names S, its feed state, the workspace and the shared
/// launch configuration (no operator variables, no role).
#[test]
fn the_registration_carries_the_shared_launch_configuration() {
    let plan = plan(
        &seed(false),
        Path::new("/home/op/dotfiles"),
        Path::new("/state"),
        S,
        F,
        &resume,
    )
    .unwrap();
    let body = registration(&plan, Path::new("/home/op/m/manager"));
    assert_eq!(body["conversation"], S);
    assert_eq!(body["workspaceRoot"], "/home/op/m/manager");
    assert!(body["stateDir"].as_str().unwrap().ends_with("/feed"));
    let config = &body["launchConfig"];
    assert_eq!(config["workdir"], "/home/op/dotfiles");
    assert_eq!(config["env"]["CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS"], "1");
    assert!(config["env"].get("TMUX").is_none());
    assert!(config["env"].get(FORK_ROLE_ENV).is_none());
    assert!(ManagerLaunchConfig::from_value(config).is_ok());
}

/// S and the operator's fork state their sandbox before the agent's own
/// arguments, and the registration carries it so the event forks match:
/// the local sandbox with the network allowed by default, none when the
/// launch turns it off (operator ruling 2026-12-04).
#[test]
fn every_process_states_the_sandbox() {
    let launcher_part = |args: &[String]| -> Vec<String> {
        args.iter().take_while(|a| *a != "--").cloned().collect()
    };
    let with = |sandbox: ManagerSandbox| {
        let mut seed = seed(false);
        seed.sandbox = sandbox;
        plan(
            &seed,
            Path::new("/home/op/dotfiles"),
            Path::new("/state"),
            S,
            F,
            &resume,
        )
        .unwrap()
    };
    let local = with(ManagerSandbox::LocalWithNetwork);
    for args in [&local.baseline.args, &local.fork.args] {
        let ours = launcher_part(args);
        let at = ours.iter().position(|a| a == "--allow-network").expect("network allowed");
        assert_eq!(ours[at + 1], "true");
        assert!(ours.windows(2).any(|w| w == ["--sandbox-profile", "local"]));
        assert!(
            !ours.contains(&"--sandbox-type".to_string()),
            "the deprecated spelling"
        );
        assert!(!ours.contains(&"--no-sandbox".to_string()));
    }
    assert_eq!(
        registration(&local, Path::new("/home/op/m/manager"))["launchConfig"]["sandbox"],
        "local"
    );
    let off = with(ManagerSandbox::Disabled);
    for args in [&off.baseline.args, &off.fork.args] {
        let ours = launcher_part(args);
        assert!(ours.contains(&"--no-sandbox".to_string()));
        assert!(!ours.contains(&"--allow-network".to_string()));
    }
    assert_eq!(
        registration(&off, Path::new("/home/op/m/manager"))["launchConfig"]["sandbox"],
        "none"
    );
}

/// S and the operator's fork run on the launch's one account (`--account`,
/// before the agent's own arguments), and the registration pins the event
/// forks to it: Claude Code's native fork works only on one account
/// (Manager-Agent.md). Without one, no process names an account.
#[test]
fn every_process_runs_on_the_launchs_one_account() {
    let launcher_part = |args: &[String]| -> Vec<String> {
        args.iter().take_while(|a| *a != "--").cloned().collect()
    };
    let with = |account: Option<&str>| {
        let mut seed = seed(false);
        seed.account = account.map(String::from);
        plan(
            &seed,
            Path::new("/home/op/dotfiles"),
            Path::new("/state"),
            S,
            F,
            &resume,
        )
        .unwrap()
    };
    let pinned = with(Some("work_a"));
    for args in [&pinned.baseline.args, &pinned.fork.args] {
        let ours = launcher_part(args);
        assert!(
            ours.windows(2).any(|w| w == ["--account", "work_a"]),
            "{ours:?}"
        );
    }
    assert_eq!(pinned.launch_config.account.as_deref(), Some("work_a"));
    assert_eq!(
        registration(&pinned, Path::new("/home/op/m/manager"))["launchConfig"]["account"],
        "work_a"
    );
    let unpinned = with(None);
    for args in [&unpinned.baseline.args, &unpinned.fork.args] {
        assert!(!launcher_part(args).contains(&"--account".to_string()));
    }
    assert!(
        registration(&unpinned, Path::new("/home/op/m/manager"))["launchConfig"]
            .get("account")
            .is_none()
    );
}

/// The ledger decides: a hand-off for S, a failure with its reason, or
/// neither; records of other conversations are ignored.
#[test]
fn the_ledger_says_whether_the_seed_handed_off() {
    let turn = format!(r#"{{"kind":"manager_seed_turn","conversation":"{S}","step":1}}"#);
    let handoff = format!(r#"{{"kind":"manager_seed_handoff","conversation":"{S}","steps":1}}"#);
    let failed = format!(
        r#"{{"kind":"manager_seed_failed","conversation":"{S}","step":1,"call":1,"tool":"Read","reason":"tool_error","error":"File does not exist."}}"#
    );
    let other = format!(r#"{{"kind":"manager_seed_handoff","conversation":"{F}"}}"#);
    assert_eq!(
        seed_outcome(&format!("{turn}\n{handoff}\n"), S),
        SeedOutcome::HandedOff
    );
    assert_eq!(
        seed_outcome(&format!("{turn}\n{failed}\n"), S),
        SeedOutcome::Failed("step 1 call 1 (Read): tool_error: File does not exist.".into())
    );
    assert_eq!(
        seed_outcome(&format!("{turn}\n{other}\n"), S),
        SeedOutcome::Unfinished
    );
    assert_eq!(seed_outcome("", S), SeedOutcome::Unfinished);
}

/// S and the operator's fork run this `ah` all the way down. A recorded launch
/// re-runs itself as `$AH_BIN` when that is set, so an `AH_BIN` the
/// launching shell inherited (on m4, a tmux global naming 0.6.17) made S's
/// inner launch an older `ah` whose feed spec drops the seed script: S's
/// first turn got the feed's fixed reply and S exited without a hand-off
/// (smokes 4 and 5, 2026-12-05).
#[test]
fn every_process_runs_this_ah_whatever_ah_bin_says() {
    let plan = plan(
        &seed(false),
        Path::new("/home/op/dotfiles"),
        Path::new("/state"),
        S,
        F,
        &resume,
    )
    .unwrap();
    let ah = Path::new("/nix/store/new-ah/bin/ah");
    for launch in [&plan.baseline, &plan.fork] {
        let command = command(ah, launch);
        let ah_bin = command
            .get_envs()
            .find(|(name, _)| *name == std::ffi::OsStr::new("AH_BIN"))
            .and_then(|(_, value)| value);
        assert_eq!(ah_bin, Some(ah.as_os_str()), "{:?}", launch.args.first());
    }
}

/// Under a Nix package the running executable is `.ah-wrapped` and the
/// package's `ah` is its wrapper: S and its fork run the wrapper. Without
/// one, the running executable.
#[test]
fn this_build_ah_is_the_package_wrapper_when_there_is_one() {
    let dir = tempfile::tempdir().unwrap();
    let wrapped = dir.path().join(".ah-wrapped");
    std::fs::write(&wrapped, b"").unwrap();
    assert_eq!(this_build_ah(&wrapped), wrapped);
    let wrapper = dir.path().join(if cfg!(windows) { "ah.exe" } else { "ah" });
    std::fs::write(&wrapper, b"").unwrap();
    assert_eq!(this_build_ah(&wrapped), wrapper);
}

/// `ah manager tui` takes the Manager's one account, or the strategy that
/// chooses it, but not both.
#[test]
fn the_tui_takes_an_account_or_a_strategy() {
    use clap::Parser as _;
    #[derive(clap::Parser)]
    struct Tui {
        #[command(flatten)]
        args: crate::manager::ManagerTuiArgs,
    }
    let tui = Tui::try_parse_from(["tui", "--workspace", "/w", "--account", "work_a"]).unwrap();
    assert_eq!(tui.args.account.as_deref(), Some("work_a"));
    let tui = Tui::try_parse_from([
        "tui",
        "--workspace",
        "/w",
        "--accounts-strategy",
        "balanced",
    ])
    .unwrap();
    assert!(tui.args.accounts_strategy.is_some());
    assert!(
        Tui::try_parse_from([
            "tui",
            "--workspace",
            "/w",
            "--account",
            "a",
            "--accounts-strategy",
            "balanced",
        ])
        .is_err()
    );
}

/// S and the operator's fork run the launch's one model (`--model`, before the
/// agent's own arguments), the registration names it so the host runs every
/// event fork on it, and `--print-seed` shows it (Manager-Agent.md § The seed
/// script, "One model"). Without one, no process names a model, and each runs
/// the agent's default.
#[test]
fn every_process_runs_the_launchs_one_model() {
    let launcher_part = |args: &[String]| -> Vec<String> {
        args.iter().take_while(|a| *a != "--").cloned().collect()
    };
    let with = |model: Option<&str>| {
        let mut seed = seed(false);
        seed.model = model.map(String::from);
        let launch = plan(
            &seed,
            Path::new("/home/op/dotfiles"),
            Path::new("/state"),
            S,
            F,
            &resume,
        )
        .unwrap();
        (seed, launch)
    };
    let (seed, named) = with(Some("opus"));
    for args in [&named.baseline.args, &named.fork.args] {
        let ours = launcher_part(args);
        assert!(
            ours.windows(2).any(|w| w == ["--model", "opus"]),
            "{ours:?}"
        );
    }
    assert_eq!(named.launch_config.model.as_deref(), Some("opus"));
    assert_eq!(
        registration(&named, Path::new("/home/op/m/manager"))["launchConfig"]["model"],
        "opus"
    );
    assert_eq!(printed_seed(&seed)["model"], "opus");
    let (seed, unnamed) = with(None);
    for args in [&unnamed.baseline.args, &unnamed.fork.args] {
        assert!(!args.contains(&"--model".to_string()), "{args:?}");
    }
    assert!(
        registration(&unnamed, Path::new("/home/op/m/manager"))["launchConfig"]
            .get("model")
            .is_none()
    );
    assert!(printed_seed(&seed)["model"].is_null());
}

/// The launch reads `manager.model` from the workspace's own configuration
/// (`<workspace>/.agents/config.toml`, `[manager] model`), as `ah config show
/// manager.model` run there does, and finds none in a workspace that sets
/// none. Fleet smoke on m4, 2026-12-10: `[manager] model = "opus"` in the
/// workspace left the seeded launch without `--model`.
#[test]
#[serial_test::serial(env)]
fn the_launch_reads_the_workspaces_manager_model() {
    let _env = crate::test_env::EnvSnapshot::take();
    let home = tempfile::tempdir().expect("tempdir");
    for (var, value) in [
        ("HOME", home.path().as_os_str()),
        ("AH_HOME", home.path().join("ah").as_os_str()),
        ("XDG_CONFIG_HOME", home.path().join("config").as_os_str()),
    ] {
        unsafe { std::env::set_var(var, value) };
    }
    for var in [
        crate::manager_session_agent::MANAGER_MODEL_ENV_VAR,
        ah_rest_server::task_config::TASK_CONFIG_ENV,
    ] {
        unsafe { std::env::remove_var(var) };
    }
    let workspace = |config: &str| {
        let root = tempfile::tempdir_in(home.path()).expect("workspace");
        std::fs::create_dir_all(root.path().join(".git")).expect(".git");
        std::fs::create_dir_all(root.path().join(".agents")).expect(".agents");
        std::fs::write(root.path().join(".agents/config.toml"), config).expect("config");
        root
    };
    let pinned = workspace("[manager]\nmodel = \"opus\"\n");
    assert_eq!(
        workspace_manager_model(pinned.path()).expect("resolves").as_deref(),
        Some("opus")
    );
    let unset = workspace("");
    assert_eq!(
        workspace_manager_model(unset.path()).expect("resolves"),
        None
    );
}

/// With `manager.model-fallback = false`, S, the operator's fork and the
/// registered launch configuration (so every event fork) carry
/// `CLAUDE_CODE_NO_MODEL_FALLBACK=1`, and `--print-seed` says so; with the
/// default, none of them does (Manager-Agent.md § The seed script, "When the
/// model is refused").
#[test]
fn a_seeded_manager_without_model_fallback_holds_every_process_to_its_model() {
    let with = |model_fallback: bool| {
        let mut seed = seed(false);
        seed.model = Some("opus".into());
        seed.model_fallback = model_fallback;
        let launch = plan(
            &seed,
            Path::new("/home/op/dotfiles"),
            Path::new("/state"),
            S,
            F,
            &resume,
        )
        .unwrap();
        (seed, launch)
    };
    let (seed, held) = with(false);
    assert_eq!(
        held.baseline.env_set.get("CLAUDE_CODE_NO_MODEL_FALLBACK").map(String::as_str),
        Some("1")
    );
    assert_eq!(
        held.fork.env_set.get("CLAUDE_CODE_NO_MODEL_FALLBACK").map(String::as_str),
        Some("1")
    );
    assert_eq!(
        registration(&held, Path::new("/home/op/m/manager"))["launchConfig"]["env"]["CLAUDE_CODE_NO_MODEL_FALLBACK"],
        "1"
    );
    assert_eq!(printed_seed(&seed)["modelFallback"], false);
    let (seed, free) = with(true);
    assert!(!free.baseline.env_set.contains_key("CLAUDE_CODE_NO_MODEL_FALLBACK"));
    assert!(!free.fork.env_set.contains_key("CLAUDE_CODE_NO_MODEL_FALLBACK"));
    assert!(
        registration(&free, Path::new("/home/op/m/manager"))["launchConfig"]
            .get("env")
            .and_then(|env| env.get("CLAUDE_CODE_NO_MODEL_FALLBACK"))
            .is_none()
    );
    assert_eq!(printed_seed(&seed)["modelFallback"], true);
}

/// The launch reads `manager.model-fallback` from the workspace's own
/// configuration, `true` when it sets none, and refuses a value that is not a
/// boolean, naming its layer.
#[test]
#[serial_test::serial(env)]
fn the_launch_reads_the_workspaces_model_fallback() {
    let _env = crate::test_env::EnvSnapshot::take();
    let home = tempfile::tempdir().expect("tempdir");
    for (var, value) in [
        ("HOME", home.path().as_os_str()),
        ("AH_HOME", home.path().join("ah").as_os_str()),
        ("XDG_CONFIG_HOME", home.path().join("config").as_os_str()),
    ] {
        unsafe { std::env::set_var(var, value) };
    }
    for var in [
        crate::manager_session_agent::MANAGER_MODEL_FALLBACK_ENV_VAR,
        ah_rest_server::task_config::TASK_CONFIG_ENV,
    ] {
        unsafe { std::env::remove_var(var) };
    }
    let workspace = |config: &str| {
        let root = tempfile::tempdir_in(home.path()).expect("workspace");
        std::fs::create_dir_all(root.path().join(".git")).expect(".git");
        std::fs::create_dir_all(root.path().join(".agents")).expect(".agents");
        std::fs::write(root.path().join(".agents/config.toml"), config).expect("config");
        root
    };
    let held = workspace("[manager]\nmodel-fallback = false\n");
    assert!(!workspace_model_fallback(held.path()).expect("resolves"));
    let unset = workspace("");
    assert!(workspace_model_fallback(unset.path()).expect("resolves"));
    let bad = workspace("[manager]\nmodel-fallback = \"maybe\"\n");
    let error = format!(
        "{:#}",
        workspace_model_fallback(bad.path()).expect_err("refused")
    );
    assert!(error.contains("[manager] model-fallback"), "{error}");
}
