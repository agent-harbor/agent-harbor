// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An agent launched into an AH-managed home reuses the **developer's** build
//! caches, and in a branch its build writes land in the branch.
//!
//! `specs/Credentials-Management.md` § "Developer Caches In An AH-Managed Home":
//! the managed home isolates the agent's credentials, configuration and state —
//! not the developer's toolchain caches. Measured before the fix (2026-10-13):
//! `ah claude --branch …` set `HOME=$AH_HOME/agents/claude` and left
//! `XDG_CACHE_HOME` unset, so the repository dev shell, which keys
//! `CARGO_TARGET_DIR` on `${XDG_CACHE_HOME:-$HOME/.cache}`, built every agent
//! cold into `$AH_HOME/agents/claude/.cache` — live host state outside the
//! branch, shared by every concurrent branch (301 GB on the reporting host).
//!
//! The agent is a deterministic stand-in pinned through the production
//! `AH_CLAUDE_BINARY` seam: no LLM, no credentials, no network.

#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // tests print diagnostics (repo convention)

use ah_process_output::ReliableOutput;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

const SUITE: &str = "agent-launch-developer-caches";

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// Variables of the test runner's own environment that would decide the
/// answer: the dev shell exports its cache locations, and an ambient branch
/// context would send the launch somewhere else.
const AMBIENT: &[&str] = &[
    "XDG_CACHE_HOME",
    "CARGO_HOME",
    "CARGO_TARGET_DIR",
    "RUSTUP_HOME",
    "GOPATH",
    "RUSTC_WRAPPER",
    "RUSTC_WORKSPACE_WRAPPER",
    "IN_AGENT_SHELL",
    "AH_REMOTE_SERVER",
    "AH_REST_BASE_URL",
    "AH_API_BASE_URL",
    "AH_BRANCH_ID",
    "AH_BRANCH_PATH",
    "AH_BRANCH_EXEC_PATH",
    "AH_BRANCH_EXEC_INODE",
    "AH_BRANCH_PROVIDER",
    "AH_BRANCH_TASK_ID",
    "AH_SNAPSHOT_PROVIDER",
    "AH_SNAPSHOT_CLEANUP_TOKEN",
    "_AH_TEST_HOME",
];

fn insulate(command: &mut Command) {
    for name in AMBIENT {
        command.env_remove(name);
    }
}

/// A stand-in for the `claude` CLI that answers the catalog's `--version`
/// probe and otherwise runs `body` with its output redirected to `observed`.
fn fake_agent(dir: &Path, observed: &Path, body: &str) -> PathBuf {
    let script = dir.join("fake-claude");
    ah_test_process_tree::write_executable(
        &script,
        format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"--version\" ]; then echo '1.2.3 (Claude Code)'; exit 0; fi\n\
             {{\n\
             {body}\n\
             }} > \"{}\" 2>&1\n\
             exit 0\n",
            observed.display()
        ),
    )
    .expect("write the fake agent");
    script
}

/// `key=value` lines into a lookup.
fn observations(path: &Path) -> HashMap<String, String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).to_string()
}

fn init_git_repo(path: &Path) {
    std::fs::create_dir_all(path).expect("create repo");
    let run = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(path)
            .reliable_output()
            .unwrap_or_else(|error| panic!("git {args:?} in {}: {error}", path.display()));
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["init", "-q"]);
    run(&["config", "user.email", "test@example.invalid"]);
    run(&["config", "user.name", "Test"]);
    run(&["config", "commit.gpgsign", "false"]);
    std::fs::write(path.join("README.md"), "scratch\n").expect("write readme");
    run(&["add", "."]);
    run(&["commit", "-q", "-m", "init"]);
}

/// The environment an isolated `ah claude` launch gives its agent, observed by
/// the agent. The launcher's `HOME` is a developer home with
/// `XDG_CACHE_HOME` unset (the measured case) and an explicit `CARGO_HOME`
/// (what the dev shell exports); `AH_HOME` is elsewhere, so the managed home
/// and the developer's home are distinguishable.
struct Launched {
    _root: TempDir,
    seen: HashMap<String, String>,
    developer_home: PathBuf,
    ah_home: PathBuf,
    cargo_home: PathBuf,
}

fn launch_and_observe(sandboxed: bool, log: &mut FailureLog) -> Launched {
    let root = TempDir::new().expect("temp root");
    let base = root.path().canonicalize().expect("canonical root");
    let developer_home = base.join("developer-home");
    let ah_home = base.join("ah-home");
    let cargo_home = developer_home.join(".cache/ah/cargo-home");
    let repo = base.join("repo");
    for dir in [&developer_home, &ah_home, &cargo_home] {
        std::fs::create_dir_all(dir).expect("create fixture dir");
    }
    std::fs::write(ah_home.join("config.toml"), "").expect("empty AH config");
    init_git_repo(&repo);
    // In the working copy: the one directory a sandboxed agent can write to.
    let observed = repo.join("observed-env.txt");
    let agent = fake_agent(
        &base,
        &observed,
        r#"echo "home=$HOME"
echo "xdg_cache_home=${XDG_CACHE_HOME:-<unset>}"
echo "cargo_home=${CARGO_HOME:-<unset>}"
echo "rustup_home=${RUSTUP_HOME:-<unset>}""#,
    );

    let mut command = Command::new(ah_bin());
    insulate(&mut command);
    command.args(["claude", "--no-record", "--non-interactive"]);
    if !sandboxed {
        command.arg("--no-sandbox");
    }
    command
        .args(["--working-copy", "in-place", "--cwd"])
        .arg(&repo)
        .arg("report your environment")
        .current_dir(&repo)
        .env("HOME", &developer_home)
        .env("AH_HOME", &ah_home)
        .env("AH_CACHE_HOME", ah_home.join("cache"))
        .env("CARGO_HOME", &cargo_home)
        .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
        .env("AH_CLAUDE_BINARY", &agent)
        .env("AH_LOG_LEVEL", "error");
    let out = command.reliable_output().expect("run ah claude");
    log.output(
        if sandboxed {
            "sandboxed launch"
        } else {
            "unsandboxed launch"
        },
        &out,
    );
    let seen = observations(&observed);
    log.note(&format!("observed: {seen:?}"));
    assert!(
        out.status.success() && !seen.is_empty(),
        "the launch failed or the agent never ran (observed {seen:?}):\n{}",
        stderr_of(&out)
    );
    Launched {
        _root: root,
        seen,
        developer_home,
        ah_home,
        cargo_home,
    }
}

fn assert_developer_caches(launched: &Launched) {
    let Launched {
        _root: _,
        seen,
        developer_home,
        ah_home,
        cargo_home,
    } = launched;
    let managed_home = ah_home.join("agents/claude");
    assert_eq!(
        seen.get("home").map(PathBuf::from),
        Some(managed_home.clone()),
        "precondition: the agent runs in its AH-managed home ({seen:?})"
    );
    assert_eq!(
        seen.get("xdg_cache_home").map(PathBuf::from),
        Some(developer_home.join(".cache")),
        "the agent's XDG_CACHE_HOME is the developer's $HOME/.cache, not the managed home's \
         {} ({seen:?})",
        managed_home.join(".cache").display()
    );
    assert_eq!(
        seen.get("cargo_home").map(PathBuf::from),
        Some(cargo_home.clone()),
        "the launcher's explicit CARGO_HOME reaches the agent ({seen:?})"
    );
    assert_eq!(
        seen.get("rustup_home").map(String::as_str),
        Some("<unset>"),
        "a tool-specific location the launcher left unset is not invented ({seen:?})"
    );
}

/// `ah claude --no-sandbox`: the managed home keeps the developer's caches.
///
/// Fails before the fix: `xdg_cache_home=<unset>`, so `$HOME/.cache` is the
/// managed home's.
///
/// @tag ah-cli
/// @tag integration
#[test]
fn an_unsandboxed_isolated_launch_keeps_the_developers_cache_dirs() {
    let mut log = FailureLog::new(SUITE, "unsandboxed-launch-env");
    let launched = launch_and_observe(false, &mut log);
    assert_developer_caches(&launched);
}

/// Whether `ah sandbox` can run here (it needs user namespaces and a delegated
/// cgroup). Probed with the real tool.
fn sandbox_available() -> Result<(), String> {
    let mut command = Command::new(ah_bin());
    insulate(&mut command);
    // Probed in an empty scratch directory with its own cache root: from
    // the test's working directory (inside the agent-harbor checkout) the
    // probe prepared a Git worktree of the checkout in the developer's
    // `~/.cache/ah/git-worktrees`, which a killed probe left behind.
    let scratch = tempfile::tempdir().map_err(|error| format!("scratch directory: {error}"))?;
    let out = command
        .args(["sandbox", "--", "true"])
        .current_dir(scratch.path())
        .env("AH_CACHE_HOME", scratch.path().join("cache"))
        .env("XDG_CACHE_HOME", scratch.path().join("cache"))
        .reliable_output()
        .map_err(|error| format!("`ah sandbox` cannot be run: {error}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(stderr_of(&out).lines().last().unwrap_or_default().to_string())
    }
}

/// `ah claude` (the local sandbox is the default): the sandbox's bounded
/// environment carries the developer's cache locations, not only the
/// unsandboxed inherit-everything path.
///
/// Fails before the fix: `xdg_cache_home=<unset>`, and the sandbox allowlist
/// drops the launcher's `CARGO_HOME`.
///
/// @tag ah-cli
/// @tag integration
/// @tag sandbox
#[test]
fn a_sandboxed_isolated_launch_keeps_the_developers_cache_dirs() -> anyhow::Result<()> {
    if let Err(reason) = sandbox_available() {
        let reason = format!(
            "the local sandbox cannot start on this host ({reason}). Runs on a Linux host \
             with unprivileged user namespaces and a delegated cgroup."
        );
        ci_skip_tracker::skip!(reason.as_str());
    }
    let mut log = FailureLog::new(SUITE, "sandboxed-launch-env");
    let launched = launch_and_observe(true, &mut log);
    assert_developer_caches(&launched);
    Ok(())
}

/// Whether this host can build the unprivileged user + mount namespace the
/// branch cell stages its two "datasets" in. Probed with the real tool.
fn unshare_available() -> Result<(), String> {
    let probe = Command::new("unshare")
        .args(["-Urm", "--propagation", "private", "true"])
        .reliable_output()
        .map_err(|error| format!("`unshare` cannot be run: {error}"))?;
    if probe.status.success() {
        Ok(())
    } else {
        Err(stderr_of(&probe))
    }
}

/// The repository dev shell's cache rule (`nix/devshell.nix`, `mkDevShellHook`),
/// reduced to what decides reuse: the target directory is keyed on the
/// checkout's canonical path under `${XDG_CACHE_HOME:-$HOME/.cache}`. `dev_build`
/// runs `cargo build -v` with it and prints the counts the cell asserts on.
const DEV_SHELL_BUILD: &str = r#"
dev_build() {
  cache="${XDG_CACHE_HOME:-$HOME/.cache}"
  id="$(pwd -P | sha256sum | cut -c1-16)"
  export CARGO_TARGET_DIR="$cache/ah/cargo-target/$id"
  export CARGO_HOME="${CARGO_HOME:-$cache/ah/cargo-home}"
  mkdir -p "$CARGO_TARGET_DIR" "$CARGO_HOME"
  mkdir -p "$CARGO_TARGET_DIR" "$CARGO_HOME"
  cargo build --offline -v > "$CARGO_TARGET_DIR.log" 2>&1 || echo "build_failed=$(tail -3 "$CARGO_TARGET_DIR.log" | tr '\n' ' ')"
  echo "target=$CARGO_TARGET_DIR"
  echo "fresh=$(grep -c '^ *Fresh ' "$CARGO_TARGET_DIR.log")"
  echo "compiling=$(grep -c '^ *Compiling ' "$CARGO_TARGET_DIR.log")"
  echo "compiled=$(grep '^ *Compiling ' "$CARGO_TARGET_DIR.log" | awk '{print $2}' | sort | tr '\n' ',')"
}
"#;

/// Inside `unshare -Urm`, two tmpfs filesystems play a ZFS dataset and its
/// clone, the shape of the reporting host (the dataset holds `/home`): the
/// source holds the developer's home (`$BASE/src/home`), the workspace
/// (`$BASE/src/ws/repo`, a two-crate cargo workspace) and Agent Harbor's state
/// (`$BASE/src/state`, carried across the view as host state). The developer
/// builds once before the branch is taken, so the clone starts warm, exactly as
/// a ZFS clone of a warm checkout does.
///
/// `launch ARGS…` runs `ah claude --no-record --no-sandbox ARGS…` with the
/// branch's variables set — a launch outside the view, which enters it.
const STAGE_WARM_BRANCH: &str = r#"
set -eu
mkdir -p "$BASE/src" "$BASE/clone" "$BASE/sockets"
mount -t tmpfs source-dataset "$BASE/src"
mount -t tmpfs clone-dataset "$BASE/clone"
ws="$BASE/src/ws"
export HOME="$BASE/src/home"
mkdir -p "$HOME" "$BASE/src/state" "$ws/repo/dep/src" "$ws/repo/app/src"
echo '' > "$BASE/src/state/config.toml"
cd "$ws/repo"
cat > Cargo.toml <<'EOF'
[workspace]
members = ["dep", "app"]
resolver = "2"
EOF
printf '[package]\nname = "dep"\nversion = "0.1.0"\nedition = "2021"\n' > dep/Cargo.toml
echo 'pub fn answer() -> u32 { 42 }' > dep/src/lib.rs
printf '[package]\nname = "app"\nversion = "0.1.0"\nedition = "2021"\n[dependencies]\ndep = { path = "../dep" }\n' > app/Cargo.toml
echo 'fn main() { println!("{}", dep::answer()); }' > app/src/main.rs
git init -q .
git -c user.name=t -c user.email=t@example.invalid add -A
git -c user.name=t -c user.email=t@example.invalid commit -q -m initial
dev_build > "$BASE/developer.txt"
cp -a "$BASE/src/." "$BASE/clone/"

launch() {
  env \
  AH_BRANCH_ID=cache-probe \
  AH_BRANCH_PATH="$ws/repo" \
  AH_BRANCH_EXEC_PATH="$BASE/clone/ws/repo" \
  AH_HOME="$BASE/src/state" HOME="$HOME" \
  AH_CACHE_HOME="$BASE/src/state/cache" \
  AH_SOCKET_DIR="$BASE/sockets" \
  AH_DAEMON_PID_FILE="$BASE/src/state/server.pid" \
  AH_DAEMON_CONTROL_SOCK="$BASE/src/state/control.sock" \
  ANTHROPIC_API_KEY=sk-ant-not-a-real-key \
  AH_CLAUDE_BINARY="$AGENT" \
    "$AH" claude --no-record --no-sandbox "$@"
}
"#;

/// **Two agent launches in one branch reuse the developer's warm build, and
/// the builds' writes land in the branch.**
///
/// Launch 1 edits `app` and builds: `dep` must be Fresh (the developer's build
/// is reused) and only `app` compiles. Launch 2 builds again: everything is
/// Fresh (launch 1's incremental state persisted in the branch). Both builds
/// use the developer's target directory path, and launch 1's artifacts are in
/// the clone's copy of it — the source home's target directory is untouched,
/// and nothing lands in the managed home.
///
/// Fails before the fix: the agent's `$HOME/.cache` is the managed home's
/// (`$BASE/src/state/agents/claude/.cache`, host state), so launch 1 compiles
/// both crates cold and writes outside the branch.
///
/// @tag ah-cli
/// @tag integration
#[test]
fn agent_launches_in_a_branch_reuse_the_developers_warm_build() -> anyhow::Result<()> {
    if let Err(reason) = unshare_available() {
        let reason = format!(
            "unprivileged user and mount namespaces are unavailable ({reason}); the cell \
             stages its source and clone filesystems inside one. Runs on any Linux host \
             with unprivileged user namespaces."
        );
        ci_skip_tracker::skip!(reason.as_str());
    }
    if which::which("cargo").is_err() {
        ci_skip_tracker::skip!("`cargo` is not on PATH; the cell builds a two-crate workspace.");
    }
    let mut log = FailureLog::new(SUITE, "warm-build-in-branch");
    let root = TempDir::new().expect("temp root");
    let base = root.path().canonicalize().expect("canonical root");
    let agent = fake_agent(
        &base,
        &base.join("agent-$AH_LAUNCH.txt"),
        &format!(
            r#"{DEV_SHELL_BUILD}
echo "home=$HOME"
if [ "$AH_LAUNCH" = 1 ]; then echo '// edited by the agent' >> app/src/main.rs; fi
dev_build
touch "$CARGO_TARGET_DIR/written-by-launch-$AH_LAUNCH""#
        ),
    );
    let mut command = Command::new("unshare");
    insulate(&mut command);
    let out = command
        .args(["-Urm", "--propagation", "private", "sh", "-c"])
        .arg(format!(
            "{DEV_SHELL_BUILD}\n{STAGE_WARM_BRANCH}\n{}",
            r#"
status=0
AH_LAUNCH=1 launch --non-interactive "edit and build" || status=$?
AH_LAUNCH=2 launch --non-interactive "build again" || status=$?
target="$(sed -n 's/^target=//p' "$BASE/developer.txt")"
rel="${target#$BASE/src/}"
{
  echo "ah_status=$status"
  echo "source_edit=$(grep -c 'edited by the agent' "$ws/repo/app/src/main.rs")"
  echo "managed_cache=$(test -e "$BASE/src/state/agents/claude/.cache/ah/cargo-target" && echo yes || echo no)"
  echo "in_clone=$(test -e "$BASE/clone/$rel/written-by-launch-1" && echo yes || echo no)"
  echo "in_source=$(test -e "$BASE/src/$rel/written-by-launch-1" && echo yes || echo no)"
} > "$BASE/after.txt"
"#
        ))
        .env("BASE", &base)
        .env("AH", ah_bin())
        .env("AGENT", &agent)
        .reliable_output()
        .expect("run the staged launches");
    log.output("staged launches", &out);
    let developer = observations(&base.join("developer.txt"));
    let first = observations(&base.join("agent-1.txt"));
    let second = observations(&base.join("agent-2.txt"));
    let after = observations(&base.join("after.txt"));
    log.note(&format!(
        "developer={developer:?}\nlaunch1={first:?}\nlaunch2={second:?}\nafter={after:?}"
    ));
    assert!(
        out.status.success() && after.get("ah_status").map(String::as_str) == Some("0"),
        "the staged launches failed (after={after:?}, launch1={first:?}):\n{}",
        stderr_of(&out)
    );
    assert_eq!(
        developer.get("compiling").map(String::as_str),
        Some("2"),
        "precondition: the developer's build compiles both crates ({developer:?})"
    );

    let managed_home = base.join("src/state/agents/claude");
    assert_eq!(
        first.get("home").map(PathBuf::from),
        Some(managed_home),
        "precondition: the agent runs in its AH-managed home ({first:?})"
    );
    assert_eq!(
        first.get("target"),
        developer.get("target"),
        "the agent's dev shell resolves the developer's target directory ({first:?})"
    );
    assert_eq!(
        (
            first.get("compiled").map(String::as_str),
            first.get("fresh").map(String::as_str)
        ),
        (Some("app,"), Some("1")),
        "WARM: launch 1 reuses the developer's build — only the edited crate compiles \
         ({first:?})"
    );
    assert_eq!(
        (
            second.get("compiling").map(String::as_str),
            second.get("fresh").map(String::as_str)
        ),
        (Some("0"), Some("2")),
        "launch 2 in the same branch is Fresh ({second:?})"
    );
    assert_eq!(
        after.get("source_edit").map(String::as_str),
        Some("0"),
        "precondition: the agent's edit is in the branch, not the source ({after:?})"
    );
    assert_eq!(
        (
            after.get("in_clone").map(String::as_str),
            after.get("in_source").map(String::as_str)
        ),
        (Some("yes"), Some("no")),
        "ISOLATION: launch 1's write to its target directory lands in the clone's copy of \
         the developer's cache, never in the source's ({after:?})"
    );
    assert_eq!(
        after.get("managed_cache").map(String::as_str),
        Some("no"),
        "ISOLATION: no build output lands in the managed home, which is host state \
         ({after:?})"
    );
    Ok(())
}
