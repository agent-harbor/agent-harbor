// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An `ah agent start` sandbox hides Agent Harbor's managed state
//! root whole, with `AH_HOME` unset (`~/.agent-harbor`) and set (`$AH_HOME`),
//! while the session's own managed home (`<root>/agents/claude`) stays
//! readable and writable (`specs/Sandboxing/Local-Sandboxing-on-Linux.md`
//! §5.2). Run with
//! `just test-rust-package-focused ah-cli the_managed_state_root`.
//!
//! A stand-in `claude` (`AH_CLAUDE_BINARY`, a shell script) reports from
//! inside the sandbox: its `HOME`, a seed file the test put in its managed
//! home, a write to that home, another agent's file (`<root>/agents/codex`)
//! and a sentinel directly in the root. Positive controls: the seed reads and
//! the write lands on the host, so an empty answer elsewhere is the hiding.
//! What the launch delivers to the agent under the root stays readable: a
//! configured command makes it hand the agent its own agent-config session
//! directory as `--add-dir` (the stand-in reports a Claude Code version that
//! takes one), and the test requires that directory to be handed and non-empty,
//! while a sibling agent's home and another session's agent-config directory
//! under the same root stay refused.
//! A relative `AH_HOME` gives the same result. In a root the launch grants
//! whole, the same directories are readable and refused. A launch whose managed home is a
//! symbolic link, or whose state root cannot be resolved, is refused before the
//! agent runs.
//! Vacuity guards: the stand-in ran, and its `HOME` is the managed home.
//! Nothing is mocked but the agent; the `ah` binary and its sandbox are real.

#![cfg(target_os = "linux")]

mod owner_death_support;

use owner_death_support::*;
use std::path::Path;
use std::process::{Command, Stdio};

/// Where a launch's managed state root is, and what is wrong with it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Root {
    /// `AH_HOME` unset: `~/.agent-harbor`.
    Default,
    /// `AH_HOME` names it.
    AhHome,
    /// `AH_HOME` names it relative to the directory the launch starts in.
    RelativeAhHome,
    /// `AH_HOME` names it, and the launch grants it whole (`--mount-rw`), so it
    /// is not hidden whole: the root is readable, the directories of other
    /// agents and sessions in it are not.
    Granted,
    /// [`Self::Granted`], with `AH_HOME` relative and through `..`.
    RelativeGranted,
    /// `AH_HOME` names it, and the agent's managed home in it is a symbolic
    /// link to another agent's: refused.
    LinkedHome,
    /// A relative `AH_HOME`, in a launch directory that no longer exists:
    /// refused. A host-home launch, which needs no managed home.
    Unresolvable,
}

/// The names in `dir`, sorted.
fn names_in(dir: &Path) -> Vec<std::ffi::OsString> {
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .expect("read dir")
        .map(|entry| entry.expect("entry").file_name())
        .collect();
    names.sort();
    names
}

fn run(test: &str, case: Root) {
    let mut h = Harness::new(test);
    let home = h.scratch.path().join("home");
    let root = if case == Root::Default {
        home.join(".agent-harbor")
    } else {
        h.scratch.path().join("ah-root")
    };
    let default_sentinel = home.join(".agent-harbor").join(".hidden-root-default");
    let own = root.join("agents").join("claude");
    let other = root.join("agents").join("codex");
    // Another session's agent-config directory beside the one this launch
    // delivers into: only the launch's own session directory is granted.
    let sibling = root.join("agent-config").join("sessions").join("hidden-root-sibling");
    for (path, content) in [
        (own.join(".hidden-root-own-seed"), "OWN-SEED"),
        (other.join(".hidden-root-other"), "OTHER-AGENT"),
        (root.join(".hidden-root-sentinel"), "ROOT-SENTINEL"),
        (sibling.join(".hidden-root-sibling"), "SIBLING-SESSION"),
        // A sensitive entry, hidden in a root that is not hidden whole too.
        (root.join("vault").join("file"), "VAULT"),
        // The default root is hidden wherever `AH_HOME` points.
        (default_sentinel.clone(), "DEFAULT-ROOT"),
    ] {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("fixture dir");
        std::fs::write(&path, content).expect("fixture file");
    }
    if case == Root::LinkedHome {
        std::fs::remove_dir_all(&own).expect("drop the real managed home");
        std::os::unix::fs::symlink(&other, &own).expect("link the managed home");
    }
    let other_before = names_in(&other);
    let ws = h.ws();
    std::fs::write(ws.join("AGENTS.md"), "# fixture instructions\n").expect("AGENTS.md");
    for args in [
        vec!["init", "-q"],
        vec!["add", "-A"],
        vec![
            "-c",
            "user.name=T",
            "-c",
            "user.email=test-user",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "x",
        ],
    ] {
        let status = Command::new("git").args(&args).current_dir(&ws).status().expect("git");
        assert!(status.success(), "git {args:?}");
    }
    let bin = h.scratch.path().join("bin");
    std::fs::create_dir_all(&bin).expect("bin dir");
    let agent = bin.join("claude");
    let q = |path: &Path| path.display().to_string();
    std::fs::write(
        &agent,
        format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"--version\" ]; then echo '2.1.322 (Claude Code)'; exit 0; fi\n\
             {{\n\
             echo \"argv=$*\"\n\
             prev=\n\
             for a in \"$@\"; do\n\
               if [ \"$prev\" = --add-dir ]; then echo \"add_dir=$a|$(ls -A \"$a\" 2>/dev/null | tr '\\n' ,)\"; if {{ echo x > \"$a/.hidden-root-write\"; }} 2>/dev/null; then echo \"add_dir_written=$a\"; fi; fi\n\
               prev=$a\n\
             done\n\
             echo \"home=$HOME\"\n\
             echo \"own_read=$(cat '{seed}' 2>/dev/null)\"\n\
             echo probe > \"$HOME/.hidden-root-own-write\" 2>/dev/null\n\
             echo \"own_write=$(cat \"$HOME/.hidden-root-own-write\" 2>/dev/null)\"\n\
             echo \"other=$(cat '{other_file}' 2>/dev/null)\"\n\
             echo \"other_ls=$(ls -A '{other}' 2>/dev/null | tr '\\n' ,)\"\n\
             echo \"sentinel=$(cat '{sentinel}' 2>/dev/null)\"\n\
             echo \"vault=$(cat '{vault}' 2>/dev/null)\"\n\
             echo \"default_root=$(cat '{default_sentinel}' 2>/dev/null)\"\n\
             echo \"sibling=$(cat '{sibling_file}' 2>/dev/null)\"\n\
             echo \"sibling_ls=$(ls -A '{sibling}' 2>/dev/null | tr '\\n' ,)\"\n\
             echo \"root_ls=$(ls -A '{root}' 2>/dev/null | tr '\\n' ,)\"\n\
             }} > report 2>&1\n\
             touch started\n",
            seed = q(&own.join(".hidden-root-own-seed")),
            other_file = q(&other.join(".hidden-root-other")),
            other = q(&other),
            sentinel = q(&root.join(".hidden-root-sentinel")),
            vault = q(&root.join("vault").join("file")),
            default_sentinel = q(&default_sentinel),
            sibling_file = q(&sibling.join(".hidden-root-sibling")),
            sibling = q(&sibling),
            root = q(&root),
        ),
    )
    .expect("stand-in agent");
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    // A configured command, which the launch delivers into the session's own
    // agent-config directory and hands the agent as `--add-dir`. Written where
    // the user configuration is read with and without `AH_HOME`.
    let command_config = "[agent-config.commands.review]\n\
                          description = \"Review a file\"\n\
                          prompt = \"Review $ARGUMENTS.\"\n";
    for dir in [home.join(".config").join("agent-harbor"), root.clone()] {
        std::fs::create_dir_all(&dir).expect("configuration dir");
        std::fs::write(dir.join("config.toml"), command_config).expect("user configuration");
    }
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let relative = matches!(case, Root::RelativeAhHome | Root::RelativeGranted);
    let mut command = if case == Root::Unresolvable {
        let gone = h.scratch.path().join("gone");
        std::fs::create_dir(&gone).expect("launch dir");
        let mut shell = Command::new("sh");
        shell
            .args(["-c", "rmdir \"$1\" && shift && exec \"$@\"", "sh"])
            .arg(&gone)
            .arg(AH)
            .current_dir(&gone);
        shell
    } else {
        let mut ah = Command::new(AH);
        ah.current_dir(if case == Root::RelativeAhHome {
            h.scratch.path()
        } else {
            ws.as_path()
        });
        ah
    };
    command
        .args([
            "agent",
            "start",
            "--agent",
            "claude",
            "--sandbox",
            "--non-interactive",
            "--no-record",
            "--working-copy",
            "in-place",
            "--prompt",
            "hi",
            "--cwd",
        ])
        .arg(&ws)
        .env("HOME", &home)
        // A host-home launch would otherwise use the passwd entry's home.
        .env("_AH_TEST_HOME", &home)
        .env("PATH", &path)
        .env("RUST_LOG", "warn")
        .env("AH_LEAK_GC_ENABLED", "0")
        .env("AH_CLAUDE_BINARY", &agent)
        .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key");
    // Every Agent Harbor directory resolves inside the scratch tree.
    for key in [
        "AH_HOME",
        "AH_DAEMON_DB_PATH",
        "AH_USER_CONFIG_LOCATION",
        "XDG_CONFIG_HOME",
        "XDG_STATE_HOME",
        "XDG_DATA_HOME",
        "AH_TASK_MANAGER_SOCKET",
        "AH_RECORDER_IPC_SOCKET",
        "AH_NOTIFICATION_SOCKET",
        "AH_BRANCH_ID",
        "AH_BRANCH_PATH",
        "IN_AGENT_SHELL",
    ] {
        command.env_remove(key);
    }
    match case {
        Root::Default => {}
        Root::AhHome | Root::LinkedHome => {
            command.env("AH_HOME", &root);
        }
        Root::Granted => {
            command.env("AH_HOME", &root).arg("--mount-rw").arg(&root);
        }
        Root::RelativeAhHome => {
            command.env("AH_HOME", "ah-root");
        }
        Root::RelativeGranted => {
            command.env("AH_HOME", "../ah-root").arg("--mount-rw").arg(&root);
        }
        Root::Unresolvable => {
            command.env("AH_HOME", "ah-root").args(["--home-isolation", "host"]);
        }
    }
    let log = h.log.try_clone().expect("log handle");
    let log_err = h.log.try_clone().expect("log handle");
    let status = command
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err))
        .status()
        .expect("ah agent start");
    h.note(format!("ah agent start ({case:?}) ended: {status}"));
    if matches!(case, Root::LinkedHome | Root::Unresolvable) {
        if ws.join("started").exists() {
            let report = std::fs::read_to_string(ws.join("report")).unwrap_or_default();
            h.fail(format!(
                "{case:?}: the launch was not refused; the agent ran:\n{report}"
            ));
        }
        let printed = std::fs::read_to_string(&h.log_path).unwrap_or_default();
        if status.success() || !printed.contains("refusing to start the agent") {
            h.fail(format!(
                "{case:?}: no refusal message ({status}):\n{printed}"
            ));
        }
        let other_file = std::fs::read_to_string(other.join(".hidden-root-other"));
        if names_in(&other) != other_before || other_file.ok().as_deref() != Some("OTHER-AGENT") {
            h.fail(format!(
                "{case:?}: the refused launch wrote to another agent's home"
            ));
        }
        return;
    }
    if relative && !status.success() {
        h.fail(format!("a launch with a relative AH_HOME failed: {status}"));
    }
    if !ws.join("started").exists() {
        h.fail("vacuity: the stand-in agent never ran in the sandbox");
    }
    let report = std::fs::read_to_string(ws.join("report")).unwrap_or_default();
    h.note(format!("report:\n{report}"));
    let value = |key: &str| {
        report
            .lines()
            .find_map(|l| l.strip_prefix(&format!("{key}=")))
            .unwrap_or("<missing>")
            .to_string()
    };
    if value("home") != own.display().to_string() {
        h.fail(format!(
            "vacuity: the agent's HOME is {:?}, not its managed home {}",
            value("home"),
            own.display()
        ));
    }
    let sentinel_want = match case {
        Root::Granted | Root::RelativeGranted => "ROOT-SENTINEL",
        _ => "",
    };
    let expected = [
        ("own_read", "OWN-SEED"),
        ("own_write", "probe"),
        ("other", ""),
        ("other_ls", ""),
        ("sentinel", sentinel_want),
        ("vault", ""),
        ("default_root", ""),
        ("sibling", ""),
        ("sibling_ls", ""),
    ];
    let wrong: Vec<String> = expected
        .iter()
        .filter(|(key, want)| value(key) != *want)
        .map(|(key, want)| format!("{key}: want {want:?}, got {:?}", value(key)))
        .collect();
    // Delivered under the root and handed to the agent: still readable.
    let add_dirs: Vec<(String, String)> = report
        .lines()
        .filter_map(|l| l.strip_prefix("add_dir="))
        .filter_map(|l| l.split_once('|'))
        .map(|(dir, ls)| (dir.to_string(), ls.to_string()))
        .collect();
    h.note(format!("--add-dir handed to the agent: {add_dirs:?}"));
    let under_root: Vec<&(String, String)> =
        add_dirs.iter().filter(|(dir, _)| Path::new(dir).starts_with(&root)).collect();
    if under_root.is_empty() {
        h.fail(format!(
            "vacuity: the launch handed the agent no --add-dir under the root: {add_dirs:?}"
        ));
    }
    // Granted read-only.
    let written: Vec<&str> = report
        .lines()
        .filter_map(|l| l.strip_prefix("add_dir_written="))
        .filter(|dir| Path::new(dir).starts_with(&root))
        .collect();
    if !written.is_empty() {
        h.fail(format!(
            "the agent wrote to its agent-config directory: {written:?}"
        ));
    }
    let unreadable: Vec<&&(String, String)> =
        under_root.iter().filter(|(_, ls)| ls.is_empty()).collect();
    if !unreadable.is_empty() {
        h.fail(format!(
            "a directory the launch delivered under the root is unreadable in the sandbox: {unreadable:?}"
        ));
    }
    if sentinel_want.is_empty() && value("root_ls").contains(".hidden-root-sentinel") {
        h.fail(format!(
            "the managed state root lists {:?}",
            value("root_ls")
        ));
    }
    if !wrong.is_empty() {
        h.fail(format!(
            "managed state root ({case:?}):\n- {}\nreport:\n{report}",
            wrong.join("\n- ")
        ));
    }
    // The positive control reached the host: the managed home is the real one.
    let landed = std::fs::read_to_string(own.join(".hidden-root-own-write")).unwrap_or_default();
    if landed.trim() != "probe" {
        h.fail(format!(
            "the write to the managed home did not reach the host: {landed:?}"
        ));
    }
}

#[test]
fn test_agent_start_hides_the_managed_state_root_without_ah_home() {
    run(
        "test_agent_start_hides_the_managed_state_root_without_ah_home",
        Root::Default,
    );
}

#[test]
fn test_agent_start_hides_the_managed_state_root_with_ah_home() {
    run(
        "test_agent_start_hides_the_managed_state_root_with_ah_home",
        Root::AhHome,
    );
}

#[test]
fn test_agent_start_hides_the_managed_state_root_with_a_relative_ah_home() {
    run(
        "test_agent_start_hides_the_managed_state_root_with_a_relative_ah_home",
        Root::RelativeAhHome,
    );
}

#[test]
fn test_agent_start_keeps_its_own_directories_in_the_managed_state_root_it_is_granted() {
    run(
        "test_agent_start_keeps_its_own_directories_in_the_managed_state_root_it_is_granted",
        Root::Granted,
    );
}

#[test]
fn test_agent_start_with_a_relative_ah_home_hides_the_vault_in_the_managed_state_root() {
    run(
        "test_agent_start_with_a_relative_ah_home_hides_the_vault_in_the_managed_state_root",
        Root::RelativeGranted,
    );
}

#[test]
fn test_agent_start_refuses_a_linked_home_in_the_managed_state_root() {
    run(
        "test_agent_start_refuses_a_linked_home_in_the_managed_state_root",
        Root::LinkedHome,
    );
}

#[test]
fn test_agent_start_refuses_when_the_managed_state_root_is_unresolvable() {
    run(
        "test_agent_start_refuses_when_the_managed_state_root_is_unresolvable",
        Root::Unresolvable,
    );
}
