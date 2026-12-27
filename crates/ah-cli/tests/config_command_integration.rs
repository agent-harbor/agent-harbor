// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_process_output::ReliableOutput;
use std::process::{Command, Output};
use tempfile::TempDir;
use tracing::warn;

fn ah_cmd(home: &TempDir, test_name: &str) -> Command {
    let log_dir = home.path().join("logs");
    std::fs::create_dir_all(&log_dir).expect("create log dir");
    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("ah"));
    cmd.env("AH_HOME", home.path())
        .env("AH_LOG_FILE", log_dir.join(format!("{test_name}.log")));
    cmd
}

fn run_ah(home: &TempDir, test_name: &str, args: &[&str]) -> Output {
    let output = ah_cmd(home, test_name).args(args).reliable_output().expect("run ah command");
    let log_path = home.path().join("logs").join(format!("{test_name}.command.log"));
    let log_content = format!(
        "args: {:?}\nstatus: {}\n\nstdout:\n{}\n\nstderr:\n{}\n",
        args,
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    std::fs::write(&log_path, log_content).expect("write command log");

    if !output.status.success() {
        let size = std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);
        warn!(
            test_name,
            log = %log_path.display(),
            size_bytes = size,
            "ah config integration command failed; log available"
        );
    }

    output
}

fn assert_success_stdout_contains(output: Output, expected: &str) {
    assert!(
        output.status.success(),
        "command failed; see per-test command log"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(expected),
        "expected stdout to contain {expected:?}\nstdout:\n{stdout}"
    );
}

/// Verifies the accepted Git-like `ah config` forms at the CLI boundary:
/// set, get, show-origin, and delete all operate on the isolated user config.
///
/// @tag cli
/// @tag config
#[test]
fn config_positional_set_get_show_origin_and_delete() {
    let home = TempDir::new().expect("temp AH_HOME");

    assert_success_stdout_contains(
        run_ah(&home, "config_set", &["config", "ui", "webui"]),
        "Set ui=webui",
    );

    assert_success_stdout_contains(
        run_ah(&home, "config_get", &["config", "ui"]),
        "ui=\"webui\"",
    );

    assert_success_stdout_contains(
        run_ah(
            &home,
            "config_show_origin",
            &["config", "--show-origin", "ui"],
        ),
        "ui=\"webui\" (from user)",
    );

    assert_success_stdout_contains(
        run_ah(&home, "config_delete", &["config", "ui", "--delete"]),
        "Deleted ui from user scope",
    );

    assert_success_stdout_contains(
        run_ah(&home, "config_get_deleted", &["config", "ui"]),
        "Configuration key 'ui' not found",
    );
}

/// Runs `ah` with `cwd` as the working directory and the system scope isolated
/// too (`ProgramData` is the system config root on Windows; elsewhere it is
/// the fixed `/etc/agent-harbor`, which these tests never pin).
fn run_ah_in(home: &TempDir, test_name: &str, cwd: &std::path::Path, args: &[&str]) -> Output {
    let program_data = home.path().join("programdata");
    std::fs::create_dir_all(&program_data).expect("create isolated ProgramData");
    let output = ah_cmd(home, test_name)
        .env("ProgramData", &program_data)
        .current_dir(cwd)
        .args(args)
        .reliable_output()
        .expect("run ah command");
    let log_path = home.path().join("logs").join(format!("{test_name}.command.log"));
    let log_content = format!(
        "cwd: {}
args: {:?}
status: {}

stdout:
{}

stderr:
{}
",
        cwd.display(),
        args,
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    std::fs::write(&log_path, log_content).expect("write command log");
    output
}

/// Asserts `output` failed with `expected` in its stderr; on failure the panic
/// names only the command log.
fn assert_refused_with(home: &TempDir, test_name: &str, output: &Output, expected: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let log_path = home.path().join("logs").join(format!("{test_name}.command.log"));
    let size = std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0);
    assert!(
        !output.status.success() && stderr.contains(expected),
        "{test_name}: expected a refusal containing {expected:?}; full log: {} ({size} bytes)",
        log_path.display()
    );
}

/// X10 (slice 2a, review fix 2), through the real `ah` binary:
///
/// - an integer `[plugin-host]` key can be set (before the fix every value was
///   written and validated as a string, so no integer key could be set), reads
///   back as an integer, and is what `effective_policy` resolves;
/// - setting a `[plugin-host]` key into the repository scope is refused, and
///   nothing is written there;
/// - a write under a pin on a table containing the key is refused (before the
///   fix only an exact-key pin was).
///
/// @tag cli
/// @tag config
#[test]
fn config_set_types_plugin_host_values_and_refuses_repository_and_pinned_writes() {
    let home = TempDir::new().expect("temp AH_HOME");
    let work = home.path().join("work");
    std::fs::create_dir_all(&work).expect("create work dir");

    let output = run_ah_in(
        &home,
        "typed_set",
        &work,
        &["config", "plugin-host.memory-max-bytes", "67108864"],
    );
    assert_success_stdout_contains(output, "Set plugin-host.memory-max-bytes=67108864 in user");
    assert_success_stdout_contains(
        run_ah_in(
            &home,
            "typed_get",
            &work,
            &["config", "get", "plugin-host.memory-max-bytes"],
        ),
        "67108864",
    );
    let user_file = home.path().join("config.toml");
    let document: toml::Value = std::fs::read_to_string(&user_file)
        .expect("read the user config")
        .parse()
        .expect("parse the user config");
    assert_eq!(
        document.get("plugin-host").and_then(|table| table.get("memory-max-bytes")),
        Some(&toml::Value::Integer(67108864)),
        "the user config must hold an integer: {document}"
    );
    let paths = config_core::paths::Paths {
        system: home.path().join("programdata").join("no-system.toml"),
        user: user_file.clone(),
        repo: None,
        repo_user: None,
        cli_config: None,
    };
    let resolved = config_core::load_all(&paths, None).expect("resolve the written config");
    let policy =
        ah_plugin_host::config::effective_policy(&resolved).expect("effective plugin-host policy");
    assert_eq!(
        policy.get(ah_config_types::plugin_host::Knob::MemoryMaxBytes),
        67108864,
        "effective_policy must see the value `ah config set` wrote"
    );

    // A repository scope may not set [plugin-host]. (A repository is a
    // version-control root, so the fixture has a `.git`.)
    let repo = home.path().join("repo");
    std::fs::create_dir_all(repo.join(".git")).expect("create the repository");
    std::fs::create_dir_all(repo.join(".agents")).expect("create the repository");
    let output = run_ah_in(
        &home,
        "repo_set_refused",
        &repo,
        &[
            "config",
            "set",
            "plugin-host.memory-max-bytes",
            "67108864",
            "--scope",
            "repo",
        ],
    );
    assert_refused_with(
        &home,
        "repo_set_refused",
        &output,
        "Cannot set 'plugin-host.memory-max-bytes' in repo scope: [plugin-host] is trusted \
         configuration",
    );
    assert!(
        !repo.join(".agents").join("config.toml").exists(),
        "nothing may be written to the repository config"
    );

    // A user pin on the `ui_broker` table refuses a --config write beneath it.
    std::fs::write(
        &user_file,
        "enforced = [\"ui_broker\"]
",
    )
    .expect("pin the table");
    let cli_file = home.path().join("cli.toml");
    std::fs::write(&cli_file, "").expect("create the --config file");
    let cli_arg = cli_file.to_string_lossy().into_owned();
    let output = run_ah_in(
        &home,
        "table_pin_refused",
        &work,
        &[
            "--config",
            &cli_arg,
            "config",
            "set",
            "ui_broker.mode",
            "read-only",
            "--scope",
            "cli-config",
        ],
    );
    assert_refused_with(
        &home,
        "table_pin_refused",
        &output,
        "Cannot set 'ui_broker.mode' in cli-config scope: it is enforced by the user scope's pin \
         on 'ui_broker', which a cli-config value cannot override",
    );
    assert_eq!(
        std::fs::read_to_string(&cli_file).expect("read the --config file"),
        "",
        "the refused write must leave the --config file untouched"
    );
}

/// One test's full transcript, in a unique file under the target's test-log
/// directory: every command's working directory, arguments, status, stdout and
/// stderr. A passing test prints nothing; a failing check panics with only the
/// log's path and size.
struct Transcript {
    path: std::path::PathBuf,
    text: String,
}

impl Transcript {
    fn new(test: &str) -> Self {
        let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("config-command-logs");
        std::fs::create_dir_all(&dir).expect("create the test log directory");
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let path = dir.join(format!("{test}-{}-{stamp}.log", std::process::id()));
        let transcript = Self {
            path,
            text: format!("test: {test}\n"),
        };
        transcript.flush();
        transcript
    }

    fn flush(&self) {
        std::fs::write(&self.path, &self.text).expect("write the test log");
    }

    fn note(&mut self, line: impl AsRef<str>) {
        self.text.push_str(line.as_ref());
        self.text.push('\n');
        self.flush();
    }

    /// Run `ah` in `cwd` with `home` as `AH_HOME` and an isolated, empty
    /// system scope; record and return the output.
    fn ah(&mut self, home: &TempDir, cwd: &std::path::Path, args: &[&str]) -> Output {
        let program_data = home.path().join("programdata");
        std::fs::create_dir_all(&program_data).expect("create isolated ProgramData");
        let output = Command::new(assert_cmd::cargo::cargo_bin!("ah"))
            .env("AH_HOME", home.path())
            .env("AH_LOG_FILE", home.path().join("ah.log"))
            .env("ProgramData", &program_data)
            .env_remove("AH_REMOTE_SERVER")
            .current_dir(cwd)
            .args(args)
            .reliable_output()
            .expect("run ah");
        self.note(format!(
            "$ (cd {}) ah {:?}\nstatus: {}\nstdout:\n{}\nstderr:\n{}",
            cwd.display(),
            args,
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
        output
    }

    /// Panic with only the log's path and size unless `held`.
    fn check(&mut self, held: bool, what: impl AsRef<str>) {
        self.note(format!(
            "{} {}",
            if held { "ok" } else { "FAIL" },
            what.as_ref()
        ));
        if !held {
            let size = std::fs::metadata(&self.path).map_or(0, |meta| meta.len());
            panic!("full log: {} ({size} bytes)", self.path.display());
        }
    }
}

fn stdout_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// X10 slice 2a, review fix 3 — **one repository-discovery rule for every
/// `ah config` subcommand**, through the real `ah` binary.
///
/// Before the fix `set`/`delete` found the repository by walking up to the
/// nearest `.agents` while `get`/`show`/`explain` read no repository at all:
/// `ah config set ui_broker.mode full --scope repo` succeeded and `get` and
/// `explain` then said the key was not found; a repository pin refused a
/// `repo-user` write that `explain` did not report; and in a repository with no
/// `.agents` nested under a directory that had one, the write landed in the
/// outer directory, where `ah task` (which loads the VCS root's layers) never
/// reads.
///
/// Now every subcommand uses the nearest version-control root (or `--repo`):
/// the write lands in the repository `ah task` loads (`VcsRepo::new(cwd).root()`,
/// the root `TaskCreateArgs::load_config` passes to `discover_paths`), and
/// `get`, `show` and `explain` read it back, including the pin.
///
/// @tag cli
/// @tag config
#[test]
fn config_subcommands_share_one_repository_and_it_is_the_one_ah_task_loads() {
    let mut log = Transcript::new("config_subcommands_share_one_repository");
    let home = TempDir::new().expect("temp AH_HOME");
    let root = dunce::canonicalize(home.path()).expect("canonical temp root");
    // A repository with no `.agents` of its own, nested under a directory that
    // has one; the working directory is deep inside it.
    let outer = root.join("outer");
    let inner = outer.join("inner");
    let cwd = inner.join("sub").join("dir");
    std::fs::create_dir_all(&cwd).expect("create the working directory");
    std::fs::create_dir_all(outer.join(".agents")).expect("create outer/.agents");
    std::fs::create_dir_all(inner.join(".git")).expect("make inner a repository");
    let inner_layer = inner.join(".agents").join("config.toml");

    // `set --scope repo` writes the repository `ah task` loads.
    let out = log.ah(
        &home,
        &cwd,
        &["config", "set", "ui_broker.mode", "full", "--scope", "repo"],
    );
    log.check(out.status.success(), "set --scope repo succeeds");
    log.check(
        std::fs::read_to_string(&inner_layer).is_ok_and(|text| text.contains("mode = \"full\"")),
        "the value is written to the nested repository's .agents/config.toml",
    );
    log.check(
        !outer.join(".agents").join("config.toml").exists(),
        "nothing is written to the outer directory's .agents",
    );
    let task_root = ah_repo::VcsRepo::new(&cwd).expect("ah task's repository").root().to_path_buf();
    let task_layer = config_core::paths::discover_paths(Some(&task_root)).repo;
    log.check(
        task_layer.as_deref() == Some(inner_layer.as_path()),
        format!(
            "ah task's loader reads {task_layer:?}, the file written ({})",
            inner_layer.display()
        ),
    );

    // `get`, `show` and `explain` read the same repository back.
    let out = log.ah(&home, &cwd, &["config", "get", "ui_broker.mode"]);
    log.check(
        out.status.success() && stdout_of(&out).trim() == "\"full\"",
        "get reads the repository value",
    );
    let out = log.ah(&home, &cwd, &["config", "show", "ui_broker.mode"]);
    log.check(
        stdout_of(&out).contains("ui_broker.mode=\"full\""),
        "show reads the repository value",
    );
    let out = log.ah(&home, &cwd, &["config", "explain", "ui_broker.mode"]);
    log.check(
        stdout_of(&out).contains("Winning scope: repo"),
        "explain names the repository scope",
    );
    let out = log.ah(&home, &cwd, &["config", "ui_broker.mode", "--explain"]);
    log.check(
        stdout_of(&out).contains(&format!("Winning layer: {}", inner_layer.display())),
        "--explain names the repository file",
    );

    // A repository pin refuses a repo-user write, and explain reports that pin.
    std::fs::write(
        &inner_layer,
        "enforced = [\"ui_broker.mode\"]\n[ui_broker]\nmode = \"full\"\n",
    )
    .expect("pin the key in the repository");
    let out = log.ah(
        &home,
        &cwd,
        &[
            "config",
            "set",
            "ui_broker.mode",
            "readonly",
            "--scope",
            "repo-user",
        ],
    );
    log.check(
        !out.status.success()
            && stderr_of(&out).contains(
                "Cannot set 'ui_broker.mode' in repo-user scope: it is enforced by the repo \
                 scope's pin on 'ui_broker.mode', which a repo-user value cannot override",
            ),
        "the repo-user write is refused by the repository pin",
    );
    log.check(
        !inner.join(".agents").join("config.user.toml").exists(),
        "the refused write wrote nothing",
    );
    let out = log.ah(&home, &cwd, &["config", "explain", "ui_broker.mode"]);
    log.check(
        stdout_of(&out)
            .contains("Pin state: PINNED by repo (cannot be overridden by higher scopes)"),
        "explain reports the pin that refused the write",
    );

    // `--repo` names the repository from anywhere, for every subcommand.
    let elsewhere = root.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).expect("create an unrelated directory");
    let inner_arg = inner.to_string_lossy().into_owned();
    let out = log.ah(
        &home,
        &elsewhere,
        &["--repo", &inner_arg, "config", "get", "ui_broker.mode"],
    );
    log.check(
        out.status.success() && stdout_of(&out).trim() == "\"full\"",
        "--repo is honoured by get",
    );
    let out = log.ah(&home, &elsewhere, &["config", "get", "ui_broker.mode"]);
    log.check(
        !out.status.success(),
        "outside any repository, without --repo, the repository value is not read",
    );

    // A repository with no `.agents` yet still has a repository scope.
    let plain = root.join("plain");
    std::fs::create_dir_all(plain.join(".git")).expect("make a plain repository");
    let out = log.ah(
        &home,
        &plain,
        &["config", "set", "ui_broker.mode", "full", "--scope", "repo"],
    );
    log.check(
        out.status.success() && plain.join(".agents").join("config.toml").exists(),
        "a repository without .agents gets its repository layer created",
    );
    // Outside any repository the repo scope is refused, naming the remedy.
    let out = log.ah(
        &home,
        &elsewhere,
        &["config", "set", "ui_broker.mode", "full", "--scope", "repo"],
    );
    log.check(
        !out.status.success()
            && stderr_of(&out).contains(
                "repo scope is unavailable outside a repository (no version-control root was \
                 found from the working directory; pass --repo <path>)",
            ),
        "outside a repository the repo scope is refused",
    );
}

/// X10 slice 2a, review fix 3 — **`ah config set` never echoes a refused
/// value**, through the real `ah` binary. A wrong type, an enum miss and an
/// out-of-range number are each refused naming the key, the scope and what
/// the key accepts; the value appears in neither stdout nor stderr. Before the
/// fix an enum refusal printed `{"storage":"ghp_…"} is not valid under any of
/// the schemas…`.
///
/// @tag cli
/// @tag config
#[test]
fn config_set_refusals_never_echo_the_value() {
    const SECRET: &str = "ghp_SECRETTOKEN123";
    let mut log = Transcript::new("config_set_refusals_never_echo_the_value");
    let home = TempDir::new().expect("temp AH_HOME");
    let work = home.path().join("work");
    std::fs::create_dir_all(&work).expect("create the working directory");
    for (kind, key, value, accepts) in [
        (
            "type",
            "plugin-host.max-crashes",
            SECRET,
            "it takes an integer;",
        ),
        (
            "enum",
            "credentials.storage",
            SECRET,
            "it takes one of \"plaintext\", \"encrypted-file\", \"os-keychain\", \"broker-only\";",
        ),
        (
            "enum",
            "sandbox.mode",
            SECRET,
            "it takes one of \"dynamic\", \"static\";",
        ),
        (
            "range",
            "plugin-host.memory-max-bytes",
            "68719476737",
            "it takes an integer from 16777216 to 68719476736;",
        ),
    ] {
        let out = log.ah(
            &home,
            &work,
            &["config", "set", key, value, "--scope", "user"],
        );
        let (stdout, stderr) = (stdout_of(&out), stderr_of(&out));
        log.check(!out.status.success(), format!("{kind}: {key} is refused"));
        log.check(
            !stdout.contains(value) && !stderr.contains(value),
            format!("{kind}: the refused value appears in neither stdout nor stderr"),
        );
        log.check(
            stderr.contains(&format!("Cannot set '{key}' in user scope: it takes"))
                && stderr.contains(accepts)
                && stderr.contains("the value given is not one"),
            format!("{kind}: the refusal names the key, the scope and {accepts:?}"),
        );
    }
    log.check(
        !home.path().join("config.toml").exists(),
        "no refused value was written",
    );
}

/// Verifies the obsolete `ah completions --shell` command has been removed in
/// favor of `ah shell-completion script <shell>`.
///
/// @tag cli
/// @tag shell-completion
#[test]
fn obsolete_completions_command_is_removed() {
    let home = TempDir::new().expect("temp AH_HOME");

    let output = run_ah(
        &home,
        "obsolete_completions",
        &["completions", "--shell", "bash"],
    );
    assert!(
        !output.status.success(),
        "obsolete completions command unexpectedly succeeded"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("unrecognized subcommand 'completions'"),
        "expected stderr to mention removed subcommand\nstderr:\n{stderr}"
    );
}

/// LRC-AREQ8 (`specs/LLM-Request-Capture.md`): each local capture key of
/// `[llm-proxy]` is set and read back through `ah config` with its type, and
/// an invalid value is refused with nothing written: a zero cap or retention,
/// a relative capture directory, a non-boolean `request-fixtures`.
///
/// @tag cli
/// @tag config
#[test]
fn config_sets_and_refuses_the_local_capture_keys() {
    let home = TempDir::new().expect("temp AH_HOME");
    let work = home.path().join("work");
    std::fs::create_dir_all(&work).expect("create work dir");
    let capture_dir = if cfg!(windows) {
        r"D:\ah-capture"
    } else {
        "/srv/ah-capture"
    };

    for (key, value, expected) in [
        (
            "llm-proxy.capture-dir",
            capture_dir,
            toml::Value::String(capture_dir.to_string()),
        ),
        (
            "llm-proxy.capture-max-bytes",
            "4096",
            toml::Value::Integer(4096),
        ),
        (
            "llm-proxy.capture-total-max-bytes",
            "65536",
            toml::Value::Integer(65536),
        ),
        (
            "llm-proxy.capture-retention-days",
            "7",
            toml::Value::Integer(7),
        ),
        (
            "llm-proxy.request-fixtures",
            "true",
            toml::Value::Boolean(true),
        ),
    ] {
        let name = key.replace(['.', '-'], "_");
        assert_success_stdout_contains(
            run_ah_in(
                &home,
                &format!("set_{name}"),
                &work,
                &["config", key, value],
            ),
            &format!("Set {key}="),
        );
        assert_success_stdout_contains(
            run_ah_in(
                &home,
                &format!("get_{name}"),
                &work,
                &["config", "get", key],
            ),
            value.trim_matches('"'),
        );
        let document: toml::Value = std::fs::read_to_string(home.path().join("config.toml"))
            .expect("read the user config")
            .parse()
            .expect("parse the user config");
        let leaf = key.trim_start_matches("llm-proxy.");
        assert_eq!(
            document.get("llm-proxy").and_then(|table| table.get(leaf)),
            Some(&expected),
            "{key} is written with its type: {document}"
        );
    }

    let before = std::fs::read_to_string(home.path().join("config.toml")).expect("read");
    for (key, value) in [
        ("llm-proxy.capture-max-bytes", "0"),
        ("llm-proxy.capture-total-max-bytes", "0"),
        ("llm-proxy.capture-retention-days", "0"),
        ("llm-proxy.capture-dir", "relative/dir"),
        ("llm-proxy.request-fixtures", "sometimes"),
    ] {
        let name = format!("refused_{}", key.replace(['.', '-'], "_"));
        let output = run_ah_in(&home, &name, &work, &["config", key, value]);
        let log_path = home.path().join("logs").join(format!("{name}.command.log"));
        assert!(
            !output.status.success(),
            "{key}={value} must be refused; full log: {}",
            log_path.display()
        );
    }
    assert_eq!(
        std::fs::read_to_string(home.path().join("config.toml")).expect("read"),
        before,
        "a refused value writes nothing"
    );
}
