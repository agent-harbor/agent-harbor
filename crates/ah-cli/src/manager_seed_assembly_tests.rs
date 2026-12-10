// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use super::*;

struct Fixture {
    _dir: tempfile::TempDir,
    workspace: PathBuf,
    home: PathBuf,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("w");
    let home = dir.path().join("home");
    std::fs::create_dir_all(workspace.join(".ah/manager-journal/2026/11")).unwrap();
    std::fs::create_dir_all(workspace.join(".ah/manager")).unwrap();
    std::fs::create_dir_all(home.join("dotfiles/docs")).unwrap();
    std::fs::write(workspace.join("AGENTS.md"), "agents\n").unwrap();
    std::fs::write(workspace.join(".ah/manager/b.md"), "b\n").unwrap();
    std::fs::write(workspace.join(".ah/manager/a.md"), "a\n").unwrap();
    std::fs::write(workspace.join(".ah/manager/.hidden"), "x\n").unwrap();
    std::fs::write(workspace.join(".ah/workspace-index.md"), "index\n").unwrap();
    std::fs::write(
        workspace.join(".ah/manager-journal/standing-state.org"),
        "* state\n",
    )
    .unwrap();
    std::fs::write(home.join("dotfiles/docs/bridge.md"), "bridge\n").unwrap();
    std::fs::write(home.join("dotfiles/docs/prompt.md"), "Fleet prompt.\n").unwrap();
    Fixture {
        _dir: dir,
        workspace,
        home,
    }
}

fn env(name: &str) -> Option<String> {
    match name {
        "PATH" => Some("/tools/bin:/usr/bin".into()),
        "SSH_AUTH_SOCK" => Some("/run/agent.sock".into()),
        "GITHUB_TOKEN" => Some("secret".into()),
        "EXTRA" => Some("yes".into()),
        "TMUX" => Some("/tmp/tmux-1/default,1,0".into()),
        _ => None,
    }
}

fn ctx(f: &Fixture) -> LaunchContext<'_> {
    LaunchContext {
        workspace: &f.workspace,
        home: &f.home,
        role_prompt: "ROLE PROMPT\n",
        env: &env,
    }
}

fn config() -> ManagerAgentConfig {
    let mut config = ManagerAgentConfig::default();
    config.context.manager_behavior_paths = vec![
        "~/dotfiles/docs/bridge.md".into(),
        "AGENTS.md".into(),
        ".ah/manager".into(),
        "AGENTS.md".into(),
    ];
    config.seed.system_prompt_path = Some("~/dotfiles/docs/prompt.md".into());
    config.seed.watches = vec![ManagerSeedWatch {
        name: "fleet-events".into(),
        command: "ah agent notifications".into(),
        description: None,
    }];
    config.seed.inherit_env = vec!["EXTRA".into()];
    config.seed.operator_env = vec!["TMUX".into(), "TMUX_PANE".into()];
    config
}

fn read_paths(step: &SeedStep) -> Vec<String> {
    step.calls
        .iter()
        .filter(|c| c.name == "Read")
        .map(|c| c.input["file_path"].as_str().unwrap().to_string())
        .collect()
}

/// The behaviour files are read in configured order (~ expanded, a directory
/// as its visible files by path, a repeat once), then the standing state and
/// the journal window, then the index; the system prompt carries the role
/// prompt, the workspace's file and where things are.
#[test]
fn the_seed_reads_the_workspace_in_the_specs_order() {
    let f = fixture();
    let a = assemble(&config(), &ctx(&f)).unwrap();
    let steps = &a.script.steps;
    assert_eq!(steps.len(), 3);
    let w = |p: &str| f.workspace.join(p).to_string_lossy().to_string();
    assert_eq!(
        read_paths(&steps[0]),
        vec![
            f.home.join("dotfiles/docs/bridge.md").to_string_lossy().to_string(),
            w("AGENTS.md"),
            w(".ah/manager/a.md"),
            w(".ah/manager/b.md"),
        ]
    );
    assert_eq!(
        read_paths(&steps[1]),
        vec![w(".ah/manager-journal/standing-state.org")]
    );
    let bash = &steps[1].calls[1];
    assert_eq!(bash.name, "Bash");
    let journal = journal_command(&f.workspace);
    assert_eq!(bash.input["command"], journal.as_str());
    assert_eq!(read_paths(&steps[2]), vec![w(".ah/workspace-index.md")]);
    assert!(a.script.watches.is_empty(), "version 1 plays no watches");
    assert!(a.script.handoff.text.contains("fleet-events"));
    assert!(a.system_prompt.starts_with("ROLE PROMPT\n\nFleet prompt."));
    assert!(a.system_prompt.contains("ah agent notifications"));
    assert!(a.allowed_tools.contains(&format!("Bash({journal})")));
}

/// Only PATH, SSH_AUTH_SOCK and the named variables are inherited: a
/// credential in the launching shell is not.
#[test]
fn only_the_named_environment_is_inherited() {
    let f = fixture();
    let a = assemble(&config(), &ctx(&f)).unwrap();
    assert_eq!(
        a.env.keys().map(String::as_str).collect::<Vec<_>>(),
        vec!["EXTRA", "PATH", "SSH_AUTH_SOCK"]
    );
}

/// The operator's own variables are kept apart from the shared ones, so
/// the baseline and the event forks never get them; one that is unset is
/// left out.
#[test]
fn operator_variables_reach_the_operator_fork_only() {
    let f = fixture();
    let a = assemble(&config(), &ctx(&f)).unwrap();
    assert!(!a.env.contains_key("TMUX"));
    assert_eq!(
        a.operator_env.keys().map(String::as_str).collect::<Vec<_>>(),
        vec!["TMUX"]
    );
}

/// The baseline and its forks run in the local sandbox with the network
/// allowed unless the workspace says `sandbox = "none"` (operator ruling
/// 2026-12-04).
#[test]
fn the_sandbox_is_local_with_the_network_unless_turned_off() {
    let f = fixture();
    let a = assemble(&config(), &ctx(&f)).unwrap();
    assert_eq!(a.sandbox, ManagerSandbox::LocalWithNetwork);
    let mut off = config();
    off.seed.sandbox = Some(ah_config_types::manager::ManagerSeedSandbox::None);
    assert_eq!(
        assemble(&off, &ctx(&f)).unwrap().sandbox,
        ManagerSandbox::Disabled
    );
}

/// The same files give the same script, byte for byte.
#[test]
fn the_same_files_give_the_same_script() {
    let f = fixture();
    let one = serde_json::to_string(&assemble(&config(), &ctx(&f)).unwrap().script).unwrap();
    let two = serde_json::to_string(&assemble(&config(), &ctx(&f)).unwrap().script).unwrap();
    assert_eq!(one, two);
}

/// A behaviour path that does not exist fails the launch, naming it.
#[test]
fn a_missing_behaviour_file_is_an_error() {
    let f = fixture();
    let mut config = config();
    config.context.manager_behavior_paths.push("missing.md".into());
    let error = assemble(&config, &ctx(&f)).unwrap_err();
    assert!(format!("{error:#}").contains("missing.md"), "{error:#}");
}

/// A large file is read in consecutive line ranges, each under the caps,
/// covering every line once.
#[test]
fn a_large_file_is_read_in_ranges() {
    let text: String = (0..5000).map(|i| format!("line {i:05} {}\n", "x".repeat(40))).collect();
    let calls = read_calls(Path::new("/f.md"), &text);
    assert!(calls.len() > 1);
    let mut next = 1;
    for call in &calls {
        let offset = call.input["offset"].as_u64().unwrap() as usize;
        let limit = call.input["limit"].as_u64().unwrap() as usize;
        assert_eq!(offset, next);
        assert!(limit <= READ_MAX_LINES);
        next += limit;
    }
    assert_eq!(next, 5001);
    let small = read_calls(Path::new("/f.md"), "short\n");
    assert_eq!(small.len(), 1);
    assert!(small[0].input.get("offset").is_none());
}

/// The workspace config is read from .agents/config.toml; a missing file
/// is the defaults.
#[test]
fn the_workspace_config_is_read_from_its_repo_layer() {
    let f = fixture();
    assert_eq!(
        read_workspace_config(&f.workspace).unwrap(),
        ManagerAgentConfig::default()
    );
    std::fs::create_dir_all(f.workspace.join(".agents")).unwrap();
    std::fs::write(
        f.workspace.join(WORKSPACE_CONFIG),
        r#"
[manager_agent.context]
manager-behavior-paths = ["~/dotfiles/docs/bridge.md"]

[manager_agent.seed]
system-prompt-path = "~/dotfiles/docs/prompt.md"
watches = [ { name = "hb", command = "while :; do sleep 1800; echo tick; done" } ]
"#,
    )
    .unwrap();
    let config = read_workspace_config(&f.workspace).unwrap();
    assert_eq!(config.seed.watches[0].name, "hb");
    assert_eq!(
        config.context.manager_behavior_paths,
        vec!["~/dotfiles/docs/bridge.md".to_string()]
    );
}

fn git(dir: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .current_dir(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

/// The window keeps the newest entries that fit, in history order, then the
/// uncommitted ones, and states the cut.
#[test]
fn the_journal_window_states_its_cut() {
    let f = fixture();
    let w = &f.workspace;
    git(w, &["init", "-q"]);
    let month = w.join(".ah/manager-journal/2026/11");
    for (i, name) in [
        "2026-11-01T00-00-00Z-a.org",
        "2026-11-02T00-00-00Z-b.org",
        "2026-11-03T00-00-00Z-c.org",
    ]
    .iter()
    .enumerate()
    {
        std::fs::write(
            month.join(name),
            format!("* entry {i}\n{}\n", "x".repeat(200)),
        )
        .unwrap();
        git(w, &["add", "-A"]);
        git(w, &["commit", "-q", "-m", name]);
    }
    std::fs::write(month.join("2026-11-04T00-00-00Z-d.org"), "* entry 3\n").unwrap();

    let config = ManagerAgentConfig::default();
    let all = journal_window(w, &config, 100_000).unwrap();
    assert!(
        all.starts_with("Manager Journal window: all 4 entries"),
        "{all}"
    );
    let order: Vec<usize> = ["entry 0", "entry 1", "entry 2", "entry 3"]
        .iter()
        .map(|e| all.find(e).unwrap())
        .collect();
    assert!(order.windows(2).all(|p| p[0] < p[1]), "{all}");
    assert!(all.contains("2026-11-04T00-00-00Z-d.org (uncommitted)"));

    let cut = journal_window(w, &config, 120).unwrap();
    assert!(
        cut.starts_with("Manager Journal window: the last 2 of 4 entries"),
        "{cut}"
    );
    assert!(cut.contains("The 2 older entries are files under"), "{cut}");
    assert!(!cut.contains("entry 1") && cut.contains("entry 2") && cut.contains("entry 3"));

    let tiny = journal_window(w, &config, 1).unwrap();
    assert!(
        tiny.starts_with("Manager Journal window: the last 1 of 4"),
        "{tiny}"
    );
}

/// A dense file near the Read cap is split by a conservative estimate: no
/// range may exceed 20,000 tokens counted as bytes / 2 plus one per line (the
/// line-number prefix). Claude Code counted 27,461 tokens for the 59,952
/// bytes in 574 lines of a fleet document (2.18 bytes a token; step-0 smoke
/// 7, 2026-12-08), which a bytes / 4 estimate read as 15,000 and asked for in
/// one Read, past the 25,000-token cap.
#[test]
fn a_dense_file_near_the_read_cap_is_split_conservatively() {
    let text: String = (0..574)
        .map(|i| {
            format!(
                "| `host-{i:03}` | 10.0.{}.{} | ok | {} |\n",
                i / 256,
                i % 256,
                "ab cd ".repeat(14)
            )
        })
        .collect();
    assert!(text.len() > 55_000 && text.len() < 70_000, "{}", text.len());
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let calls = read_calls(Path::new("/dense.md"), &text);
    assert!(calls.len() >= 2, "one Read for {} bytes", text.len());
    let mut next = 1;
    for call in &calls {
        let offset = call.input["offset"].as_u64().unwrap() as usize;
        let limit = call.input["limit"].as_u64().unwrap() as usize;
        assert_eq!(offset, next);
        let bytes: usize = lines[offset - 1..offset - 1 + limit].iter().map(|l| l.len()).sum();
        assert!(
            bytes.div_ceil(2) + limit <= 20_000,
            "range {offset}+{limit}: {bytes} bytes"
        );
        next += limit;
    }
    assert_eq!(next, lines.len() + 1);
}
