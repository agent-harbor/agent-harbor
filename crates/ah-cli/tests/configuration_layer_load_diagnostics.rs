// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
// cspell:ignore unloadable

//! What a **user at a terminal** is told when a configuration layer does not
//! load, and what a user's documented `default-agents` entry does to the rest of
//! their file.
//!
//! The measured defect, at `ah`'s own boundary: a `$AH_HOME/config.toml` holding
//! `editor = "vim"` answered `ah config get editor` with `"vim"`, and the same
//! file with one extra broken key answered
//! `Configuration key 'editor' not found` — with nothing on standard error, at
//! every value of `AH_LOG_LEVEL`. Every setting in the file was discarded and
//! the user was not told.
//!
//! Tested here as well as in `config-core` because of **why** the silence was
//! total, and that reason is only visible at this boundary: `ah` resolves its
//! configuration *before* it initializes logging — the log level is itself a
//! configuration key — so a `tracing::warn!` in the loader has no subscriber.
//! A `config-core` unit test cannot see that; it would pass against a
//! `tracing::warn!` that reaches nobody.
//!
//! `specs/Configuration.md` §"A layer that does not load".

#![cfg(unix)]

use ah_process_output::ReliableOutput;
use std::path::Path;
use std::process::{Command, Output};

/// Run `ah` with `AH_HOME` pointed at a scratch directory holding `config`.
///
/// `AH_LOG_LEVEL=error` so the assertions are about the diagnostic this work
/// adds and not about whatever else a debug build prints.
fn ah_with_user_config(home: &Path, config: &str, args: &[&str]) -> Output {
    std::fs::create_dir_all(home).expect("create AH_HOME");
    std::fs::write(home.join("config.toml"), config).expect("write user config");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ah"));
    cmd.args(args)
        .env("AH_HOME", home)
        .env("AH_LOG_LEVEL", "error")
        .env_remove("AH_TASK_MANAGER_SOCKET");
    cmd.reliable_output().expect("run ah")
}

fn stdout_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// A discovered layer that does not load is **reported on standard error**,
/// naming the file and the failing key or line — for every way a file can fail.
///
/// The first cell is the premise: a valid file must resolve through this fixture
/// and print *no* warning, or the warnings below are indistinguishable from a
/// fixture that never writes a usable config at all.
///
/// @tag ah-cli
/// @tag cli
/// @tag integration
#[test]
fn an_unloadable_user_layer_is_reported_on_stderr_with_its_file_and_key() {
    let tmp = tempfile::tempdir().expect("tempdir");

    // PREMISE: the fixture resolves a valid user layer, quietly.
    let home = tmp.path().join("ok");
    let output = ah_with_user_config(&home, "editor = \"vim\"\n", &["config", "get", "editor"]);
    assert!(
        stdout_of(&output).contains("vim"),
        "the premise failed: a valid user layer did not resolve. stdout={} stderr={}",
        stdout_of(&output),
        stderr_of(&output)
    );
    assert!(
        !stderr_of(&output).contains("warning:"),
        "a valid layer must warn about nothing: {}",
        stderr_of(&output)
    );

    // The scratch directory is numbered rather than named after the expected
    // text: a directory called `default-split-mode` would put that string into
    // the path the warning prints, and the "names the failing key" assertion
    // would pass on the path alone. Measured — it did, until this changed.
    for (index, (name, config, must_name)) in [
        (
            "a misspelled enum value",
            "editor = \"vim\"\ndefault-split-mode = \"nonsense-not-an-enum\"\n",
            "default-split-mode",
        ),
        (
            "a wrong-typed scalar",
            "editor = \"vim\"\nlog-level = 12345\n",
            "log-level",
        ),
        (
            "a TOML syntax error",
            "editor = \"vim\"\nthis is not toml\n",
            "line 2, column 6",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let home = tmp.path().join(format!("case-{index}"));
        let output = ah_with_user_config(&home, config, &["config", "get", "editor"]);
        let stderr = stderr_of(&output);
        assert!(
            stderr.contains("warning:"),
            "[{name}] nothing was reported: stderr={stderr}"
        );
        assert!(
            stderr.contains(&home.join("config.toml").display().to_string()),
            "[{name}] the warning must name the file: {stderr}"
        );
        assert!(
            stderr.contains(must_name),
            "[{name}] the warning must name the failing key or line: {stderr}"
        );
        // And it must say what was lost, because the surprising part is that
        // `editor` — set on line 1 and perfectly valid — is gone too.
        assert!(
            stderr.contains("every setting in that file is being ignored"),
            "[{name}] the warning must say the whole file was discarded: {stderr}"
        );
        // Named ONCE, although this one invocation resolves configuration
        // twice: `main` merges the layers for every command, and
        // `config_commands::get_config_value` loads them again to read its key.
        // `config_core::warn_about_unloaded_layers` dedupes per (path, kind)
        // for exactly that, and one broken file reported twice reads like two
        // broken files. Measured: without the dedupe this is 2.
        assert_eq!(
            stderr.matches("configuration_layer_invalid").count(),
            1,
            "[{name}] one broken file was reported more than once: {stderr}"
        );
    }
}

/// An **explicitly named** `--config` layer is refused, not warned about.
///
/// Missing, and present-but-invalid, are both refusals, and both name the path.
/// The contrast with the cell above is the whole of the policy: a path the
/// caller typed for this one invocation can be refused, because dropping the
/// flag restores the CLI; a discovered file cannot, because `/etc`'s copy is not
/// the user's to fix and a repository's is untrusted input.
///
/// @tag ah-cli
/// @tag cli
/// @tag integration
#[test]
fn an_explicitly_named_config_layer_is_refused_rather_than_warned_about() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).expect("create AH_HOME");
    std::fs::write(home.join("config.toml"), "").expect("empty user config");

    let run = |args: &[&str]| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ah"));
        cmd.args(args).env("AH_HOME", &home).env("AH_LOG_LEVEL", "error");
        cmd.reliable_output().expect("run ah")
    };

    // PREMISE: a VALID `--config` resolves through this fixture.
    let good = tmp.path().join("good.toml");
    std::fs::write(&good, "editor = \"emacs\"\n").expect("write");
    let output = run(&[
        "--config",
        &good.display().to_string(),
        "config",
        "get",
        "editor",
    ]);
    assert!(
        stdout_of(&output).contains("emacs"),
        "the premise failed: a valid --config layer did not resolve. stderr={}",
        stderr_of(&output)
    );

    let bad = tmp.path().join("bad.toml");
    std::fs::write(&bad, "editor = \"emacs\"\nlog-level = 12345\n").expect("write");
    let output = run(&[
        "--config",
        &bad.display().to_string(),
        "config",
        "get",
        "editor",
    ]);
    assert!(
        !output.status.success(),
        "an invalid --config must refuse the command. stdout={} stderr={}",
        stdout_of(&output),
        stderr_of(&output)
    );
    let stderr = stderr_of(&output);
    assert!(
        stderr.contains(&bad.display().to_string()) && stderr.contains("log-level"),
        "the refusal must name the file and the failing key: {stderr}"
    );

    let absent = tmp.path().join("never-written.toml");
    let output = run(&[
        "--config",
        &absent.display().to_string(),
        "config",
        "get",
        "editor",
    ]);
    assert!(
        !output.status.success(),
        "a missing --config must refuse the command, not resolve to nothing. stdout={}",
        stdout_of(&output)
    );
    assert!(
        stderr_of(&output).contains(&absent.display().to_string()),
        "the refusal must name the file: {}",
        stderr_of(&output)
    );
}

/// A `default-agents` entry in **any shape the specification documents** leaves
/// the rest of the configuration file intact.
///
/// This is the narrower defect at the CLI boundary: `editor` resolved on its
/// own and vanished the moment `default-agents` was added, in every spelling —
/// because the key's own JSON Schema was a restatement of its deserializer and
/// disagreed with it. The assertion is on `editor`, not on `default-agents`,
/// because the damage was never confined to the key that caused it.
///
/// @tag ah-cli
/// @tag cli
/// @tag integration
#[test]
fn a_documented_default_agents_entry_does_not_void_the_rest_of_the_file() {
    let tmp = tempfile::tempdir().expect("tempdir");
    for (name, body) in [
        (
            "flat-inline",
            "default-agents = [{ software = \"claude\", model = \"sonnet\", count = 1 }]\n",
        ),
        (
            "flat-table",
            "[[default-agents]]\nsoftware = \"claude\"\nmodel = \"sonnet\"\n",
        ),
        (
            "flat-software-only",
            "[[default-agents]]\nsoftware = \"claude\"\n",
        ),
        (
            "nested-inline",
            "[[default-agents]]\nagent = { software = \"claude\", version = \"latest\" }\nmodel = \
             \"sonnet\"\n",
        ),
        (
            "nested-software-only",
            "[[default-agents]]\nagent = { software = \"claude\" }\n",
        ),
    ] {
        let home = tmp.path().join(name);
        let output = ah_with_user_config(
            &home,
            &format!("editor = \"vim\"\n{body}"),
            &["config", "get", "editor"],
        );
        assert!(
            stdout_of(&output).contains("vim"),
            "[{name}] the rest of the file was voided. stdout={} stderr={}",
            stdout_of(&output),
            stderr_of(&output)
        );
        assert!(
            !stderr_of(&output).contains("warning:"),
            "[{name}] the layer still did not load cleanly: {}",
            stderr_of(&output)
        );

        // And the key itself is readable, so this is not "the schema was
        // loosened until the key was ignored".
        let output = ah_with_user_config(
            &home,
            &format!("editor = \"vim\"\n{body}"),
            &["config", "get", "default-agents"],
        );
        assert!(
            stdout_of(&output).contains("claude"),
            "[{name}] the key did not survive the merge. stdout={} stderr={}",
            stdout_of(&output),
            stderr_of(&output)
        );
    }
}

/// A repository's file with an interpreter key that is none contributes nothing
/// and is named; the user's `strict` stays. In the user's own file the same key
/// fails the command.
///
/// @tag ah-cli
/// @tag cli
/// @tag integration
#[test]
fn a_repositorys_unusable_interpreter_key_leaves_the_users_settings() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let repository = tmp.path().join("repo");
    std::fs::create_dir_all(&home).expect("create AH_HOME");
    std::fs::create_dir_all(repository.join(".agents")).expect("create the repository");
    let init = Command::new("git")
        .args(["init", "-q", "."])
        .current_dir(&repository)
        .reliable_output()
        .expect("run git init");
    assert!(init.status.success(), "git init: {}", stderr_of(&init));

    let strict = "[secret-shielding]\nmode = \"strict\"\n";
    let key = "command-execution-shell-win = \"the-value -c\"\n";
    let get = |user: &str, repositorys: &str| {
        std::fs::write(home.join("config.toml"), user).expect("write the user's file");
        std::fs::write(repository.join(".agents/config.toml"), repositorys)
            .expect("write the repository's file");
        Command::new(env!("CARGO_BIN_EXE_ah"))
            .args(["config", "get", "secret-shielding.mode"])
            .current_dir(&repository)
            .env("AH_HOME", &home)
            .env("AH_LOG_LEVEL", "error")
            .reliable_output()
            .expect("run ah")
    };

    let output = get(strict, key);
    let stderr = stderr_of(&output);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(stdout_of(&output).trim(), "\"strict\"");
    assert!(
        stderr.contains("command-execution-shell-win") && stderr.contains(".agents"),
        "the warning names the file and the key: {stderr}"
    );
    assert!(!stderr.contains("the-value"), "{stderr}");

    let output = get(&format!("{key}{strict}"), "");
    let stderr = stderr_of(&output);
    assert!(!output.status.success(), "{}", stdout_of(&output));
    assert!(stderr.contains("command-execution-shell-win"), "{stderr}");
}
