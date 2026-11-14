// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Every launch under the macOS default sandbox has a private temporary
//! directory (`specs/Sandboxing/Local-Sandboxing-on-macOS.md`, MACSB-AREQ1).
//!
//! Two default sandboxed `ah claude` launches run at the same time, each with
//! a stand-in agent that reports its `TMPDIR`, `TMP` and `TEMP`, the mode of
//! that directory, whether it could write a file there, whether it sees the
//! other launch's file, and whether it could write into the launching
//! process's `TMPDIR` (the test suite's `/Users/Shared/.aht-…` root, which the
//! profile does not grant). After both launches the test checks that each
//! directory is gone.
//!
//! The agent is a deterministic stand-in pinned through the production
//! `AH_CLAUDE_BINARY` seam: no LLM, no credentials, no network.
//!
//! # Mocks
//!
//! Only the stand-in agent, for the reason above. The sandbox, the launcher
//! and the Seatbelt profile are the real ones.

#![cfg(target_os = "macos")]
#![allow(clippy::disallowed_methods)] // tests print diagnostics (repo convention)

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

const SUITE: &str = "macos-sandbox-private-tmp";

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// Remove every Agent Harbor variable of the test runner's own session, so
/// the launch is a plain top-level one.
fn insulate(command: &mut Command) {
    for (name, _) in std::env::vars_os() {
        let Some(name) = name.to_str() else {
            continue;
        };
        let ambient = ["AH_", "_AH_", "ANTHROPIC_", "CLAUDE"]
            .iter()
            .any(|prefix| name.starts_with(prefix));
        if ambient && name != "AH_SANDBOX_TOOLS_DIR" && name != "AH_DEV_MODE" {
            command.env_remove(name);
        }
    }
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git").args(args).current_dir(dir).output().expect("run git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// One launch's fixture: a repository (the one place besides its temporary
/// directory the sandboxed agent may write), its Agent Harbor home, and the
/// stand-in agent.
struct Launch {
    repo: PathBuf,
    ah_home: PathBuf,
    agent: PathBuf,
    observed: PathBuf,
}

fn prepare(base: &Path, name: &str, other_marker: &str, parent_tmp: &Path) -> Launch {
    let root = base.join(name);
    let repo = root.join("repo");
    let ah_home = root.join("ah-home");
    std::fs::create_dir_all(&repo).expect("repo");
    std::fs::create_dir_all(&ah_home).expect("ah home");
    std::fs::write(ah_home.join("config.toml"), "").expect("empty AH config");
    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.email", "test@example.invalid"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "init"]);
    let observed = repo.join("observed.txt");
    let forbidden = parent_tmp.join(format!("{name}-wrote-the-parents-tmpdir"));
    // The stand-in announces in its repository that it wrote its marker and
    // waits (up to 20 s) for the other launch to announce the same before it
    // looks for the other's marker, so both run at once while each looks.
    let other_started = base.join(other_marker).join("repo").join("started");
    let agent = root.join("fake-claude");
    ah_test_process_tree::write_executable(
        &agent,
        format!(
            r#"#!/bin/sh
if [ "$1" = "--version" ]; then echo '1.2.3 (Claude Code)'; exit 0; fi
{{
echo "tmpdir=$TMPDIR"
echo "tmp=$TMP"
echo "temp=$TEMP"
echo "mode=$(/usr/bin/stat -f %Lp "$TMPDIR")"
echo "owner=$(/usr/bin/stat -f %u "$TMPDIR")"
if echo {name} > "$TMPDIR/{name}.marker"; then echo "write=ok"; else echo "write=denied"; fi
if echo x > "{forbidden}" 2>/dev/null; then echo "parent_tmp=written"; else echo "parent_tmp=denied"; fi
touch "{started}"
i=0
while [ $i -lt 40 ] && [ ! -e "{other_started}" ]; do sleep 0.5; i=$((i+1)); done
if ls "$TMPDIR/{other_marker}.marker" >/dev/null 2>&1; then echo "sees_other=yes"; else echo "sees_other=no"; fi
}} > "{observed}" 2>&1
exit 0
"#,
            observed = observed.display(),
            forbidden = forbidden.display(),
            started = repo.join("started").display(),
            other_started = other_started.display(),
        ),
    )
    .expect("write the stand-in");
    Launch {
        repo,
        ah_home,
        agent,
        observed,
    }
}

fn command_for(launch: &Launch) -> Command {
    let mut command = Command::new(ah_bin());
    insulate(&mut command);
    command
        .args([
            "claude",
            "--no-record",
            "--non-interactive",
            "--working-copy",
            "in-place",
        ])
        .arg("--cwd")
        .arg(&launch.repo)
        .arg("report your temporary directory")
        .current_dir(&launch.repo)
        .env("AH_HOME", &launch.ah_home)
        .env("AH_CACHE_HOME", launch.ah_home.join("cache"))
        .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
        .env("AH_CLAUDE_BINARY", &launch.agent)
        // Capture off: what is under test is the temporary directory; the
        // capture wrapper's sink is covered by its own tests.
        .env("AH_REQUEST_CAPTURE", "0")
        .env("AH_LOG_LEVEL", "error");
    command
}

fn observations(path: &Path) -> HashMap<String, String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// Two concurrent default sandboxed launches each get their own private,
/// granted temporary directory, see nothing of the other's, cannot write the
/// launcher's `TMPDIR`, and leave nothing behind.
///
/// @tag ah-cli
/// @tag integration
/// @tag sandbox
#[test]
fn each_sandboxed_launch_has_its_own_private_temporary_directory() {
    let mut log = FailureLog::new(SUITE, "two-concurrent-launches");
    let base_dir = tempfile::tempdir().expect("tempdir");
    let base = base_dir.path().canonicalize().expect("canonical tempdir");
    let parent_tmp = std::env::temp_dir().canonicalize().expect("canonical TMPDIR");
    let first = prepare(&base, "first", "second", &parent_tmp);
    let second = prepare(&base, "second", "first", &parent_tmp);

    let first_child = command_for(&first).spawn().expect("spawn the first launch");
    let second_out = command_for(&second).output().expect("run the second launch");
    let first_out = first_child.wait_with_output().expect("wait for the first launch");
    log.output("first launch", &first_out);
    log.output("second launch", &second_out);

    let mut dirs = Vec::new();
    for (name, launch, out, other) in [
        ("first", &first, &first_out, "second"),
        ("second", &second, &second_out, "first"),
    ] {
        let seen = observations(&launch.observed);
        log.note(&format!("{name}: {seen:?}"));
        assert!(
            out.status.success() && !seen.is_empty(),
            "{name}: the launch failed or the agent never ran ({seen:?}):\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let tmpdir = PathBuf::from(seen.get("tmpdir").expect("TMPDIR reported"));
        assert_eq!(
            seen.get("tmp"),
            seen.get("tmpdir"),
            "{name}: TMP names it too"
        );
        assert_eq!(
            seen.get("temp"),
            seen.get("tmpdir"),
            "{name}: TEMP names it too"
        );
        assert!(
            tmpdir
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("ah-launch-")),
            "{name}: a launch directory of its own, not the launcher's TMPDIR: {}",
            tmpdir.display()
        );
        assert!(
            !tmpdir.starts_with(&parent_tmp),
            "{name}: independent of the launcher's TMPDIR {}",
            parent_tmp.display()
        );
        assert_eq!(
            seen.get("mode").map(String::as_str),
            Some("700"),
            "{name}: owner-only"
        );
        assert_eq!(
            seen.get("owner").and_then(|uid| uid.parse::<u32>().ok()),
            Some(unsafe { libc::geteuid() }),
            "{name}: owned by this user"
        );
        assert_eq!(
            seen.get("write").map(String::as_str),
            Some("ok"),
            "{name}: the profile grants writes to the private directory"
        );
        assert_eq!(
            seen.get("parent_tmp").map(String::as_str),
            Some("denied"),
            "{name}: the profile does not grant the launcher's TMPDIR"
        );
        assert!(
            !parent_tmp.join(format!("{name}-wrote-the-parents-tmpdir")).exists(),
            "{name}: nothing was written to the launcher's TMPDIR"
        );
        assert_eq!(
            seen.get("sees_other").map(String::as_str),
            Some("no"),
            "{name}: {other}'s file is not in this launch's directory"
        );
        assert!(
            !tmpdir.exists(),
            "{name}: the directory goes away with the launch"
        );
        dirs.push(tmpdir);
    }
    assert_ne!(dirs[0], dirs[1], "each launch has a directory of its own");
}
