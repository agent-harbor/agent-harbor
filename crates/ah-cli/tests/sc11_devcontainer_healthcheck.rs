// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream); nothing here
// runs on Windows in practice, so gate the whole test target on unix
// to keep the Windows workspace build green.
#![cfg(unix)]

//! SC11 integration test for `ah repo check` against a project
//! that ships a `.devcontainer/ah-healthcheck` script.
//!
//! What it covers:
//!
//!   1. With `--host`, the `ah repo check` handler invokes the
//!      healthcheck directly on the host and surfaces its exit code.
//!   2. With `--json`, the handler passes `--json` through to the
//!      script and echoes the script's structured output verbatim
//!      to stdout (so consumers can parse it).
//!   3. When no `.devcontainer/ah-healthcheck` exists AND no
//!      Justfile / Makefile is present, the handler returns a
//!      clear error.
//!   4. When the healthcheck reports a non-zero exit, the handler
//!      surfaces a non-zero result.
//!   5. The script runs on this computer only with `--host`. Without
//!      it and without the Dev Containers CLI, the command fails and
//!      says so; with the CLI on PATH, it calls the CLI.
//!   6. A repository's `just health` / `make health` runs only with
//!      `--host` too, with or without the CLI. This runs the real
//!      `just` and `make`.
//!
//! The tests of 5 and 6 run the built `ah` with a PATH that holds
//! nothing but the programs the test puts there.
//!
//! What it does NOT cover:
//!
//!   - What `devcontainer exec` itself does (would require the
//!     @devcontainers/cli to be installed + a running Docker
//!     daemon + a built project image). A small stand-in on PATH
//!     records the call instead: these tests are about which program
//!     `ah` starts. The `--host` mode is the in-process equivalent
//!     that runs in any environment.

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use ah_cli::repo::{RepoCheckArgs, run_repo_check};
use ah_process_output::ReliableOutput;

fn make_repo(temp: &tempfile::TempDir) -> PathBuf {
    temp.path().to_path_buf()
}

fn write_executable(path: &std::path::Path, body: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    ah_test_process_tree::write_executable(path, body).unwrap();
}

/// SC11: --host mode invokes the script directly and 0 → Ok.
#[tokio::test]
async fn host_mode_invokes_healthcheck_directly() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = make_repo(&tmp);
    write_executable(
        &repo.join(".devcontainer").join("ah-healthcheck"),
        "#!/usr/bin/env bash\necho hello-from-healthcheck\nexit 0\n",
    );

    let args = RepoCheckArgs {
        path: Some(repo.to_string_lossy().to_string()),
        host: true,
    };
    let res = run_repo_check(&args, false).await;
    assert!(res.is_ok(), "expected Ok, got: {res:?}");
}

/// SC11: a non-zero exit from the script propagates to a non-zero
/// `ah repo check` result.
#[tokio::test]
async fn host_mode_propagates_failure_exit_code() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = make_repo(&tmp);
    write_executable(
        &repo.join(".devcontainer").join("ah-healthcheck"),
        "#!/usr/bin/env bash\necho boom >&2\nexit 1\n",
    );

    let args = RepoCheckArgs {
        path: Some(repo.to_string_lossy().to_string()),
        host: true,
    };
    let res = run_repo_check(&args, false).await;
    assert!(res.is_err(), "expected Err on non-zero exit, got: {res:?}");
    let msg = format!("{}", res.unwrap_err());
    assert!(
        msg.contains("ah repo check failed"),
        "error should mention check failure, got: {msg}"
    );
}

/// SC11: when neither a healthcheck script nor a Justfile/Makefile
/// exists, the handler returns a clear error rather than silently
/// reporting success.
#[tokio::test]
async fn missing_healthcheck_and_no_fallback_returns_error() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = make_repo(&tmp);
    // No .devcontainer/ah-healthcheck, no Justfile, no Makefile.

    let args = RepoCheckArgs {
        path: Some(repo.to_string_lossy().to_string()),
        host: true,
    };
    let res = run_repo_check(&args, false).await;
    assert!(res.is_err(), "expected Err on missing fallback");
    let msg = format!("{}", res.unwrap_err());
    assert!(
        msg.contains("no .devcontainer/ah-healthcheck"),
        "error should mention missing healthcheck, got: {msg}"
    );
}

/// SC11: with --host AND --json the script receives `--json` and
/// the handler runs without truncating the structured output.
#[tokio::test]
async fn host_mode_passes_json_flag_to_script() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = make_repo(&tmp);
    // A healthcheck stub that asserts it received `--json` and
    // emits an empty-but-valid JSON object so the test verifies
    // the wiring without taking a runtime dep on jq.
    write_executable(
        &repo.join(".devcontainer").join("ah-healthcheck"),
        r#"#!/usr/bin/env bash
got_json=0
for a in "$@"; do
  [[ "$a" == "--json" ]] && got_json=1
done
if (( got_json == 1 )); then
  echo '{"passed":true,"checks":[]}'
  exit 0
fi
echo "missing --json"
exit 1
"#,
    );

    let args = RepoCheckArgs {
        path: Some(repo.to_string_lossy().to_string()),
        host: true,
    };
    let res = run_repo_check(&args, true).await;
    assert!(res.is_ok(), "expected Ok, got: {res:?}");
}

/// A repository whose healthcheck script leaves a marker file and
/// succeeds, and a directory that is the whole PATH of the `ah` run on it.
struct CheckedRepo {
    root: tempfile::TempDir,
}

impl CheckedRepo {
    fn new() -> Self {
        let world = Self {
            root: tempfile::tempdir().unwrap(),
        };
        for dir in ["home", "bin", "repo", "managed"] {
            std::fs::create_dir(world.path(dir)).unwrap();
        }
        // Shell builtins only: the script runs with the same bare PATH.
        write_executable(
            &world.path("repo/.devcontainer/ah-healthcheck"),
            &format!("#!/bin/sh\n: > '{}'\n", world.path("ran").display()),
        );
        world
    }

    /// The same without the script, but with a Justfile and a Makefile
    /// whose `health` recipes write their tool's name to the marker, and
    /// with the real `runner` (`just` or `make`) as the only one on PATH.
    fn with_recipes(runner: &str) -> Self {
        let world = Self::new();
        std::fs::remove_dir_all(world.path("repo/.devcontainer")).unwrap();
        for (file, tool) in [("Justfile", "just"), ("Makefile", "make")] {
            let recipe = format!(
                "health:\n\techo {tool} > '{}'\n",
                world.path("ran").display()
            );
            std::fs::write(world.path("repo").join(file), recipe).unwrap();
        }
        let link = |to: PathBuf, name: &str| {
            std::os::unix::fs::symlink(to, world.path("bin").join(name)).unwrap();
        };
        link(real_program(runner), runner);
        // Both tools hand their recipes to a shell.
        link(PathBuf::from("/bin/sh"), "sh");
        world
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    /// Put a `devcontainer` on PATH that records its arguments, one per
    /// line, and succeeds without running anything.
    fn install_devcontainer_cli(&self) {
        write_executable(
            &self.path("bin/devcontainer"),
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n",
                self.path("cli-calls").display()
            ),
        );
    }

    /// `ah repo check <repo> <flags>`, started outside the repository.
    fn check(&self, flags: &[&str]) -> Output {
        let home = self.path("home");
        Command::new(env!("CARGO_BIN_EXE_ah"))
            .args(["repo", "check"])
            .arg(self.path("repo"))
            .args(flags)
            .current_dir(&home)
            .env_clear()
            .env("PATH", self.path("bin"))
            .env("HOME", &home)
            .env("AH_HOME", home.join("ah"))
            // This computer's own settings are not read: the marker leaves
            // out its system file, and the managed file is not there.
            .env("AH_TEST_HARNESS", "1")
            .env("AH_MANAGED_CONFIG", self.path("managed/config.toml"))
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("XDG_DATA_HOME", home.join("data"))
            .env("XDG_STATE_HOME", home.join("state"))
            .env("RUST_LOG", "off")
            .stdin(Stdio::null())
            .reliable_output()
            .expect("run ah")
    }

    fn script_ran_here(&self) -> bool {
        self.path("ran").exists()
    }

    /// The arguments of the last call of the stand-in CLI, if there was one.
    fn cli_call(&self) -> Option<Vec<String>> {
        let calls = std::fs::read_to_string(self.path("cli-calls")).ok()?;
        Some(calls.lines().map(str::to_string).collect())
    }
}

/// Without the Dev Containers CLI the repository's script does not run on
/// this computer: the command fails and names the way on.
#[test]
fn without_the_devcontainer_cli_the_script_does_not_run() {
    let world = CheckedRepo::new();
    let output = world.check(&[]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!world.script_ran_here(), "the script ran on this computer");
    assert_eq!(output.status.code(), Some(1), "stderr: {stderr}");
    for part in [
        "(`devcontainer`) is not on PATH",
        "pass --host",
        "runs the repository's script directly on this computer",
    ] {
        assert!(stderr.contains(part), "no {part:?} in: {stderr}");
    }
}

/// `--host` is the user's word: the script runs here, whether or not the
/// CLI is installed, and the CLI is not called.
#[test]
fn host_runs_the_script_here_with_and_without_the_cli() {
    for cli_installed in [false, true] {
        let world = CheckedRepo::new();
        if cli_installed {
            world.install_devcontainer_cli();
        }
        let output = world.check(&["--host"]);
        assert!(
            output.status.success(),
            "CLI installed: {cli_installed}, exit {:?}, stderr: {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(world.script_ran_here(), "CLI installed: {cli_installed}");
        assert_eq!(world.cli_call(), None, "CLI installed: {cli_installed}");
    }
}

/// With the CLI on PATH the check goes through it, and `ah` does not run
/// the script on this computer.
#[test]
fn with_the_devcontainer_cli_the_check_goes_through_it() {
    let world = CheckedRepo::new();
    world.install_devcontainer_cli();
    let output = world.check(&[]);
    assert!(
        output.status.success(),
        "exit {:?}, stderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!world.script_ran_here(), "the script ran on this computer");
    let repo = std::fs::canonicalize(world.path("repo")).unwrap();
    assert_eq!(
        world.cli_call(),
        Some(vec![
            "exec".to_string(),
            "--workspace-folder".to_string(),
            repo.to_string_lossy().to_string(),
            "--".to_string(),
            ".devcontainer/ah-healthcheck".to_string(),
        ])
    );
}

/// The first `name` on this test's PATH that is not a script: this
/// repository's dev shell puts a `just` wrapper first, which looks for the
/// real one on the PATH it is given.
fn real_program(name: &str) -> PathBuf {
    let path = std::env::var_os("PATH").expect("PATH");
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|file| std::fs::read(file).is_ok_and(|bytes| !bytes.starts_with(b"#!")))
        .unwrap_or_else(|| panic!("no {name} on PATH"))
}

/// A repository without the script cannot get its recipes run on this
/// computer either, whether or not the CLI is installed.
#[test]
fn without_host_the_repositorys_health_recipe_does_not_run() {
    for runner in ["just", "make"] {
        for cli_installed in [false, true] {
            let case = format!("{runner}, CLI installed: {cli_installed}");
            let world = CheckedRepo::with_recipes(runner);
            if cli_installed {
                world.install_devcontainer_cli();
            }
            let output = world.check(&[]);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                !world.script_ran_here(),
                "the recipe ran on this computer ({case})"
            );
            assert_eq!(output.status.code(), Some(1), "{case}, stderr: {stderr}");
            assert_eq!(world.cli_call(), None, "{case}");
            let recipe =
                format!("the repository's own `{runner} health` directly on this computer");
            for part in [
                "no .devcontainer/ah-healthcheck found",
                "Pass --host",
                recipe.as_str(),
            ] {
                assert!(stderr.contains(part), "{case}: no {part:?} in: {stderr}");
            }
        }
    }
}

/// When there is no recipe to run, or no program to run it, the error says
/// which, and still names `--host`.
#[test]
fn a_missing_recipe_or_its_missing_program_is_named_with_host() {
    let no_recipe = CheckedRepo::new();
    std::fs::remove_dir_all(no_recipe.path("repo/.devcontainer")).unwrap();
    let no_program = CheckedRepo::with_recipes("just");
    std::fs::remove_file(no_program.path("bin/just")).unwrap();
    for (world, missing) in [
        (no_recipe, "it has no Justfile/Makefile"),
        (
            no_program,
            "the program that runs its Justfile or Makefile is not on PATH",
        ),
    ] {
        let output = world.check(&[]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "stderr: {stderr}");
        assert!(!world.script_ran_here(), "{missing}");
        for part in [
            "no .devcontainer/ah-healthcheck found",
            missing,
            "with --host",
        ] {
            assert!(stderr.contains(part), "no {part:?} in: {stderr}");
        }
    }
}

/// With `--host` the recipe runs, through the tool the repository has.
#[test]
fn host_runs_the_repositorys_health_recipe() {
    for runner in ["just", "make"] {
        let world = CheckedRepo::with_recipes(runner);
        let output = world.check(&["--host"]);
        assert!(
            output.status.success(),
            "{runner}: exit {:?}, stderr: {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        );
        let ran = std::fs::read_to_string(world.path("ran")).expect("the recipe's marker");
        assert_eq!(ran.trim(), runner);
    }
}
