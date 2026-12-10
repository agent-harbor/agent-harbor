// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End to end: a task's environment variables reach the agent's launcher, and
//! none of their values is on a command line on the way.
//!
//! Any local user can read the command line of every process
//! (`/proc/<pid>/cmdline`, `ps -ef`); only a process's owner can read its
//! environment (`/proc/<pid>/environ`). See proc(5):
//! <https://man7.org/linux/man-pages/man5/proc_pid_cmdline.5.html>. A task's
//! variables can be credentials, and they were appended to the launch as
//! `--agent-flags KEY=VALUE`, so every value was on the argv of the pane's
//! shell (`$SHELL -c '<command>'`), of `ah agent record` and of the launcher.
//!
//! Each test launches one task the way the TUI does
//! (`ah-tui-multiplexer`'s `SessionLauncher`):
//! [`LocalTaskManager::prepare_session`] builds the launch, its argv is joined
//! into one shell command, and `ah-mux` opens a tmux pane (beside the current
//! one, or in a window of its own) running that command with the launch's
//! environment. Three stand-ins first on `PATH` (or named by `SHELL` and
//! `AH_BIN`) record what happens:
//!
//! * `tmux` records its arguments and runs the pane's command as tmux would
//!   (`<shell> -c <command>`), synchronously;
//! * `$SHELL` records its arguments, the `-c` string included, and runs
//!   `/bin/sh` with them (`ah-mux`'s pane launcher runs the command with
//!   `$SHELL -c` when the pane's environment is small, and `$SHELL -lc` when
//!   it is large; each test pins one, [`EnvSize`]);
//! * `ah` records its own `/proc/self/cmdline` each time it runs. As
//!   `ah agent record … -- <command>` it runs the command, which inherits its
//!   environment, as the real recorder does. As the launcher (`ah agent
//!   start`, `ah codex`, `ah acp client`) it records its arguments, its
//!   `/proc/self/environ` and the command line of each of its ancestors; as a
//!   direct launcher it refuses `--agent-flags`, which clap does not define
//!   there.
//!
//! The task's variables carry a sentinel, `MUST-NOT-APPEAR-<random>`, that
//! must be on no recorded command line, and must reach the launcher in its
//! environment, in the agent environment channel (`AH_AGENT_ENV`, wire format
//! version 1, decoded here independently of the code under test), bound to
//! the launch's session. The test process itself holds a channel another
//! launch left behind, naming the same variables, as a pane's shell does: the
//! launcher must get this launch's channel, never that one.
//!
//! Every test writes everything the stand-ins recorded to its own log file
//! under `target/test-logs/ah-core/`, and every assertion message names it.

#![cfg(target_os = "linux")]

use std::ffi::OsString;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use ah_core::WorkingCopyMode;
use ah_core::agent_executor::{AgentExecutionConfig, AgentExecutor};
use ah_core::local_task_manager::LocalTaskManager;
use ah_core::task_manager::{PreparedSession, StartingPoint, TaskLaunchParams, TaskManager};
use ah_domain_types::{
    AcpLaunchCommand, AgentChoice, AgentOutputConfig, AgentSoftware, AgentSoftwareBuild,
    AgentUiStyle,
};
use ah_mux_core::{CommandOptions, Multiplexer, SplitDirection, WindowOptions};

/// The environment variable that carries the agent's environment, and the
/// option that names its variables (`ah_core::agent_env_channel`). Spelled
/// out here so this test pins the wire format rather than reuse the code it
/// checks.
const CHANNEL_VAR: &str = "AH_AGENT_ENV";
const NAMES_FLAG: &str = "--agent-env-names";
const SESSION_FLAG: &str = "--agent-env-session";

/// A channel another launch left in the environment, naming the very
/// variables each test's task gives ([`Sandbox::task_vars`]).
const STALE_CHANNEL: &str = r#"{"v":1,"session":"agent-flags-stale-launch","vars":[["TASK_API_TOKEN","stale-value-of-another-launch"],["TASK_SPACED_VALUE","stale-value-of-another-launch"]]}"#;

const END_OF_INVOCATION: &str = "-- end of invocation --";

/// A variable that puts a pane's environment above `ah-mux`'s inline limit
/// whatever else the environment holds ([`EnvSize::Large`]).
const FILLER_VAR: &str = "AH_AGENT_FLAGS_TEST_FILLER";

/// Puts the whole process environment back as it was on drop: a test sets
/// variables, and for a small pane environment it removes all the others.
struct EnvRestore(Vec<(OsString, OsString)>);

impl EnvRestore {
    fn capture() -> Self {
        Self(std::env::vars_os().collect())
    }
}

impl Drop for EnvRestore {
    fn drop(&mut self) {
        let before: std::collections::HashSet<&OsString> =
            self.0.iter().map(|(key, _)| key).collect();
        for (key, _) in std::env::vars_os().collect::<Vec<_>>() {
            if !before.contains(&key) {
                std::env::remove_var(&key);
            }
        }
        for (key, value) in &self.0 {
            std::env::set_var(key, value);
        }
    }
}

/// Which side of `ah-mux`'s inline limit the pane's environment is on
/// (`TMUX_ENV_INLINE_LIMIT`, 1536 bytes counted as `-e KEY=VALUE` arguments,
/// in `crates/ah-mux/src/tmux.rs`). Below it the pane's launcher runs the
/// command as `$SHELL -c '<command>'`; above it as
/// `$SHELL -lc '<restore the environment>; <command>'`. Each test pins its
/// side, so what it covers does not depend on the environment it runs in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EnvSize {
    /// The test process's environment is cleared to what the launch needs,
    /// so the pane's is below the limit.
    Small,
    /// [`FILLER_VAR`] puts the pane's environment above the limit.
    Large,
}

impl EnvSize {
    /// The option the pane's `$SHELL` runs the command with.
    fn shell_option(self) -> &'static str {
        match self {
            EnvSize::Small => "-c",
            EnvSize::Large => "-lc",
        }
    }
}

/// The three commands a task's agent is started with.
#[derive(Clone, Copy, Debug)]
enum Route {
    /// `ah agent start --agent cloud-codex …`: an agent without a direct
    /// launcher.
    AgentStart,
    /// `ah codex …`: an agent with a direct launcher.
    DirectLauncher,
    /// `ah acp client …`: an ACP agent under the Agent Harbor UI style.
    AcpClient,
}

impl Route {
    /// The launch command's own words after the `ah` binary.
    fn command_words(self) -> &'static [&'static str] {
        match self {
            Route::AgentStart => &["agent", "start"],
            Route::DirectLauncher => &["codex"],
            Route::AcpClient => &["acp", "client"],
        }
    }

    fn choice(self) -> AgentChoice {
        AgentChoice {
            agent: AgentSoftwareBuild {
                software: match self {
                    Route::AgentStart => AgentSoftware::CloudCodex,
                    Route::DirectLauncher | Route::AcpClient => AgentSoftware::Codex,
                },
                version: "latest".to_string(),
            },
            model: "gpt-5".to_string(),
            count: 1,
            settings: Default::default(),
            display_name: None,
            acp_stdio_launch_command: matches!(self, Route::AcpClient).then(|| AcpLaunchCommand {
                binary: PathBuf::from("stub-acp-agent"),
                args: vec!["acp".to_string()],
            }),
            tier: None,
        }
    }

    fn output_config(self) -> AgentOutputConfig {
        AgentOutputConfig {
            agent_ui_style: match self {
                Route::AcpClient => AgentUiStyle::Ah,
                Route::AgentStart | Route::DirectLauncher => AgentUiStyle::default(),
            },
            ..AgentOutputConfig::default()
        }
    }
}

/// `value` as one POSIX shell word, for the stand-ins' scripts.
fn quote(value: &Path) -> String {
    format!("'{}'", value.to_string_lossy().replace('\'', "'\\''"))
}

/// A scratch tree for one launch, with the stand-ins written and the process
/// environment pointed at it. Only for a `#[serial_test::serial(env)]` test.
struct Sandbox {
    name: String,
    size: EnvSize,
    root: tempfile::TempDir,
    tmp: PathBuf,
    out: PathBuf,
    work: PathBuf,
    sentinel: String,
    _env: EnvRestore,
}

impl Sandbox {
    fn new(name: &str, size: EnvSize) -> Self {
        let env = EnvRestore::capture();
        let root = tempfile::Builder::new()
            .prefix("ah-core-agent-flags.")
            .tempdir()
            .expect("create the sandbox");
        let dir = |name: &str, mode: u32| {
            use std::os::unix::fs::PermissionsExt;
            let path = root.path().join(name);
            std::fs::create_dir(&path)
                .unwrap_or_else(|error| panic!("create {}: {error}", path.display()));
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))
                .unwrap_or_else(|error| panic!("chmod {}: {error}", path.display()));
            path
        };
        let bin = dir("bin", 0o755);
        // World-writable and sticky, as /tmp is: where ah-mux puts the
        // launcher that carries a pane's environment.
        let tmp = dir("tmp", 0o1777);
        let home = dir("home", 0o700);
        let out = dir("out", 0o700);
        let work = dir("work", 0o755);
        let ah_home = dir("ah-home", 0o700);
        let sockets = dir("sockets", 0o700);

        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after the Unix epoch")
            .as_nanos();
        let sentinel = format!("MUST-NOT-APPEAR-{:x}{nanos:x}", std::process::id());

        let tmux = format!(
            r#"#!/bin/sh
# Stand-in tmux: records its arguments and runs the command of the pane it is
# asked to open as tmux does (`<shell> -c <command>`), synchronously.
out={out}
{{ for arg in "$@"; do printf '%s\n' "$arg"; done; printf '%s\n' '{END_OF_INVOCATION}'; }} >> "$out/tmux.args"
if [ "$1" = "-L" ]; then shift 2; fi
case "$1" in
new-session|new-window|split-window|respawn-pane)
  eval "pane_command=\${{$#}}"
  timeout 60 /bin/sh -c "$pane_command" </dev/null >>"$out/pane.log" 2>&1
  ;;
esac
printf '%s\n' '%7'
"#,
            out = quote(&out),
        );
        let shell = format!(
            r#"#!/bin/sh
# Stand-in $SHELL: records its arguments (the `-c` string among them), then
# runs /bin/sh with them.
{{ for arg in "$@"; do printf '%s\n' "$arg"; done; printf '%s\n' '{END_OF_INVOCATION}'; }} >> {shell_args}
exec /bin/sh "$@"
"#,
            shell_args = quote(&out.join("shell.args")),
        );
        let ah = format!(
            r#"#!/bin/sh
# Stand-in ah: records its own command line, as any local user can read it.
out={out}
{{ tr '\000' '\n' < "/proc/$$/cmdline"; printf '%s\n' '{END_OF_INVOCATION}'; }} >> "$out/ah.cmdline"
if [ "$1" = agent ] && [ "$2" = record ]; then
  # The recorder runs the command after `--`; it inherits this environment.
  while [ "$#" -gt 0 ] && [ "$1" != -- ]; do shift; done
  if [ "$#" -eq 0 ]; then echo "stand-in ah agent record: no -- before the command" >&2; exit 2; fi
  shift
  exec "$@"
fi
# The launcher: its arguments, its environment, and each ancestor's command line.
for arg in "$@"; do printf '%s\n' "$arg"; done > "$out/launcher.args"
cat "/proc/$$/environ" > "$out/launcher.environ"
pid=$$
while [ -n "$pid" ] && [ "$pid" -gt 1 ] && [ -r "/proc/$pid/cmdline" ]; do
  tr '\000' ' ' < "/proc/$pid/cmdline" >> "$out/ancestry"
  printf '\n' >> "$out/ancestry"
  pid=$(sed -n 's/^[0-9]* (.*) . \([0-9][0-9]*\) .*/\1/p' "/proc/$pid/stat")
done
case "$1" in
agent|acp) ;;
*)
  # A direct launcher (`ah codex`) defines no --agent-flags; clap refuses it.
  for arg in "$@"; do
    case "$arg" in
    --agent-flags|--agent-flags=*)
      echo "error: unexpected argument '--agent-flags' found" >&2
      exit 2
      ;;
    esac
  done
  ;;
esac
echo launched > "$out/launcher.ran"
exit 0
"#,
            out = quote(&out),
        );
        for (file, script) in [("tmux", tmux), ("shell", shell), ("ah", ah)] {
            ah_test_process_tree::write_executable(bin.join(file), script)
                .unwrap_or_else(|error| panic!("write the stand-in {file}: {error}"));
        }

        let mut path = vec![bin.clone()];
        match size {
            EnvSize::Small => {
                // Only what the stand-ins need (`sh`, `tr`, `sed`, `cat`,
                // `timeout`), and nothing for the pane's environment to pass
                // on beyond what each test sets below.
                path.extend([PathBuf::from("/usr/bin"), PathBuf::from("/bin")]);
                for (key, _) in std::env::vars_os().collect::<Vec<_>>() {
                    std::env::remove_var(key);
                }
            }
            EnvSize::Large => {
                path.extend(std::env::split_paths(
                    &std::env::var_os("PATH").unwrap_or_default(),
                ));
                std::env::set_var(FILLER_VAR, "x".repeat(2048));
            }
        }
        std::env::set_var("PATH", std::env::join_paths(path).expect("join PATH"));
        std::env::set_var("TMPDIR", &tmp);
        std::env::set_var("HOME", &home);
        std::env::set_var("SHELL", bin.join("shell"));
        std::env::set_var("AH_BIN", bin.join("ah"));
        std::env::set_var("AH_HOME", &ah_home);
        std::env::set_var("AH_SOCKET_DIR", &sockets);
        std::env::remove_var("TMUX");
        // Inherited by everything the launch starts, unless the launch's own
        // channel replaces it.
        std::env::set_var(CHANNEL_VAR, STALE_CHANNEL);

        Self {
            name: name.to_string(),
            size,
            root,
            tmp,
            out,
            work,
            sentinel,
            _env: env,
        }
    }

    /// The task's variables: a credential, and a value that whitespace
    /// splitting or a shell would break (and that creates `canary` if a shell
    /// ever evaluates it).
    fn task_vars(&self) -> Vec<(String, String)> {
        vec![
            ("TASK_API_TOKEN".to_string(), self.sentinel.clone()),
            (
                "TASK_SPACED_VALUE".to_string(),
                format!(
                    "two words = {} 'quoted' $(touch {}) \"$HOME\"",
                    self.sentinel,
                    quote(&self.canary())
                ),
            ),
        ]
    }

    fn canary(&self) -> PathBuf {
        self.out.join("canary")
    }

    fn read(&self, file: &str) -> String {
        std::fs::read(self.out.join(file))
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .unwrap_or_default()
    }

    /// Save the launch and everything the stand-ins recorded to a log file of
    /// this test's own; returns `log: <path> (<n> bytes)`.
    fn save_log(&self, prepared: &PreparedSession, command: &str, opened: &str) -> String {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ah-core");
        std::fs::create_dir_all(&dir)
            .unwrap_or_else(|error| panic!("create {}: {error}", dir.display()));
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after the Unix epoch")
            .as_nanos();
        let path = dir.join(format!("{}-{}-{unique}.log", self.name, std::process::id()));
        let mut file = std::fs::File::create(&path)
            .unwrap_or_else(|error| panic!("create {}: {error}", path.display()));
        let _ = writeln!(file, "== sentinel\n{}", self.sentinel);
        let _ = writeln!(file, "== agent_argv\n{:?}", prepared.agent_argv);
        let names: Vec<&str> = prepared.env.iter().map(|(name, _)| name.as_str()).collect();
        let _ = writeln!(file, "== env names\n{names:?}");
        let _ = writeln!(file, "== pane command\n{command}");
        let _ = writeln!(file, "== the pane opened\n{opened}");
        for section in [
            "tmux.args",
            "shell.args",
            "ah.cmdline",
            "launcher.args",
            "ancestry",
            "pane.log",
        ] {
            let _ = writeln!(file, "== {section}\n{}", self.read(section));
        }
        // The launcher inherited this process's environment, which can hold
        // the developer's own credentials: the log names those variables and
        // withholds their values. The channel holds only this test's values.
        let environ = self.read("launcher.environ");
        let _ = writeln!(file, "== launcher.environ (other values withheld)");
        for entry in environ.split('\0').filter(|entry| !entry.is_empty()) {
            let _ = match entry.split_once('=') {
                Some((name, value)) if name == CHANNEL_VAR => writeln!(file, "{name}={value}"),
                Some((name, _)) => writeln!(file, "{name}=<withheld>"),
                None => writeln!(file, "<an entry without '='>"),
            };
        }
        drop(file);
        let size = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
        format!("log: {} ({size} bytes)", path.display())
    }
}

/// The invocations a stand-in recorded: one argument per line, each
/// invocation ended by [`END_OF_INVOCATION`].
fn invocations(record: &str) -> Vec<Vec<&str>> {
    let mut all = Vec::new();
    let mut current = Vec::new();
    for line in record.lines() {
        if line == END_OF_INVOCATION {
            all.push(std::mem::take(&mut current));
        } else {
            current.push(line);
        }
    }
    all
}

/// What one launch left behind.
struct Launch {
    sandbox: Sandbox,
    prepared: PreparedSession,
    /// The task id, which is the launch's session.
    session: String,
    log: String,
}

/// Where the TUI opens a task's pane (`ah-tui-multiplexer`'s
/// `place_task_layout`).
#[derive(Clone, Copy, Debug)]
enum Placement {
    /// Beside the current pane (`Multiplexer::split_pane`).
    SplitPane,
    /// In a window of its own (`Multiplexer::open_window`).
    OpenWindow,
}

/// Launch one task on `route` the way the TUI does, through the stand-ins.
fn launch(
    test_name: &str,
    route: Route,
    record: bool,
    placement: Placement,
    size: EnvSize,
) -> Launch {
    let sandbox = Sandbox::new(test_name, size);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let db_url = format!(
        "sqlite:{}",
        sandbox.root.path().join("task-manager.sqlite").display()
    );
    let session = format!("agent-flags-{test_name}");
    let manager = runtime
        .block_on(LocalTaskManager::new_with_db_path(
            AgentExecutionConfig {
                config_file: None,
                mcp_config_path: None,
                recording_disabled: false,
            },
            None,
            &db_url,
        ))
        .expect("create the local task manager");
    let params = TaskLaunchParams::builder()
        .starting_point(StartingPoint::RepositoryBranch {
            repository: sandbox.work.to_string_lossy().into_owned(),
            branch: "main".to_string(),
        })
        .working_copy_mode(WorkingCopyMode::InPlace)
        .description("agent flags end to end".to_string())
        .agents(vec![route.choice()])
        .task_id(session.clone())
        .record(record)
        .record_output(false)
        .headless(true)
        .output_config(route.output_config())
        .environment_variables(sandbox.task_vars())
        .build()
        .expect("task launch params");
    let prepared = runtime.block_on(manager.prepare_session(params)).expect("prepare the session");

    // The command the TUI hands a tmux pane (`SessionLauncher`): the argv,
    // each word shell-escaped, under `env TERM=…`.
    let command = format!(
        "env TERM=screen-256color-bce {}",
        prepared
            .agent_argv
            .iter()
            .map(|arg| AgentExecutor::shell_escape(&arg.to_string_lossy()))
            .collect::<Vec<_>>()
            .join(" ")
    );
    let env: Vec<(&str, &str)> = prepared
        .env
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    let mux = ah_mux::tmux::TmuxMultiplexer::with_socket_and_existing_session(
        "ah-agent-flags-test".to_string(),
        "ah".to_string(),
    );
    let opened = match placement {
        Placement::SplitPane => mux.split_pane(
            None,
            None,
            SplitDirection::Vertical,
            None,
            &CommandOptions {
                cwd: Some(&prepared.working_dir),
                env: Some(&env),
            },
            Some(&command),
        ),
        Placement::OpenWindow => mux.open_window(&WindowOptions {
            title: Some("agent-flags"),
            cwd: Some(&prepared.working_dir),
            profile: None,
            init_command: Some(&command),
            focus: false,
            env: Some(&env),
        }),
    };
    // The manager's `Drop` spawns onto the runtime it ran on.
    runtime.block_on(async move { drop(manager) });
    drop(runtime);
    let log = sandbox.save_log(&prepared, &command, &format!("{placement:?}: {opened:?}"));
    assert_eq!(
        opened.as_deref().ok(),
        Some("%7"),
        "the pane should open against the stand-in tmux; {log}"
    );
    Launch {
        sandbox,
        prepared,
        session,
        log,
    }
}

/// The session and the variables of a version-1 `AH_AGENT_ENV` value:
/// `{"v":1,"session":"<id>","vars":[["NAME","VALUE"],…]}`.
fn decode_channel(text: &str, log: &str) -> (String, Vec<(String, String)>) {
    let value: serde_json::Value = serde_json::from_str(text)
        .unwrap_or_else(|error| panic!("{CHANNEL_VAR} is not JSON ({error}); {log}"));
    assert_eq!(
        value.get("v").and_then(serde_json::Value::as_u64),
        Some(1),
        "{CHANNEL_VAR} must declare wire format version 1; {log}"
    );
    let object = value.as_object().expect("an object, checked above");
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["session", "v", "vars"],
        "{CHANNEL_VAR} holds `v`, `session` and `vars` only; {log}"
    );
    let session = value["session"]
        .as_str()
        .unwrap_or_else(|| panic!("{CHANNEL_VAR}.session must be a string; {log}"))
        .to_string();
    let vars = value["vars"]
        .as_array()
        .unwrap_or_else(|| panic!("{CHANNEL_VAR}.vars must be an array; {log}"))
        .iter()
        .map(|pair| {
            let pair = pair
                .as_array()
                .filter(|pair| pair.len() == 2)
                .unwrap_or_else(|| panic!("each variable is a [name, value] pair; {log}"));
            let text = |item: &serde_json::Value| {
                item.as_str()
                    .unwrap_or_else(|| panic!("names and values are strings; {log}"))
                    .to_string()
            };
            (text(&pair[0]), text(&pair[1]))
        })
        .collect();
    (session, vars)
}

/// The checks every route shares.
fn assert_values_travel_only_in_the_environment(launch: &Launch, route: Route) {
    let Launch {
        sandbox,
        prepared,
        session,
        log,
    } = launch;
    let sentinel = sandbox.sentinel.as_str();

    // Controls: the pane ran, through the stand-in $SHELL, and reached the
    // launcher; otherwise "the sentinel is on no command line" proves nothing.
    let tmux_args = sandbox.read("tmux.args");
    assert!(
        !tmux_args.is_empty(),
        "control: the stand-in tmux never ran; {log}"
    );
    // ...and the pane got its environment from a launcher `ah-mux` wrote in
    // this test's TMPDIR, so the check below that nothing there still holds
    // a value covers it.
    assert!(
        tmux_args.contains(&format!("{}/ah-mux-env.", sandbox.tmp.display())),
        "control: the pane's environment came through a launcher in {}; {log}",
        sandbox.tmp.display()
    );
    let shell_args = sandbox.read("shell.args");
    let option = sandbox.size.shell_option();
    assert!(
        shell_args.lines().any(|arg| arg == option),
        "control: the pane's command never ran through `$SHELL {option}` (a {:?} \
         environment); {log}",
        sandbox.size
    );
    let launcher_args: Vec<String> =
        sandbox.read("launcher.args").lines().map(str::to_string).collect();
    // `/bin/sh <path of ah> <arguments…>`: the stand-in is a script.
    let ah_cmdlines = sandbox.read("ah.cmdline");
    let words = route.command_words();
    assert!(
        invocations(&ah_cmdlines)
            .iter()
            .any(|cmdline| cmdline.get(2..2 + words.len()) == Some(words)),
        "control: the route's launcher (`ah {}`) ran; {log}",
        words.join(" ")
    );

    // No value on a command line: not tmux's, not the pane shell's (`-c`
    // string), not any `ah`'s, not any ancestor's of the launcher, and not in
    // the argv the launch was built with.
    for (file, what) in [
        ("tmux.args", "the tmux client's argv"),
        ("shell.args", "the argv of the pane's `$SHELL -c`"),
        ("ah.cmdline", "the /proc/<pid>/cmdline of an `ah` process"),
        (
            "ancestry",
            "the command line of an ancestor of the launcher",
        ),
        ("launcher.args", "the launcher's arguments"),
    ] {
        let leaks = sandbox.read(file).lines().filter(|line| line.contains(sentinel)).count();
        assert_eq!(
            leaks, 0,
            "a task variable's value is on {what} ({leaks} line(s) of {file}), where any \
             local user can read it; {log}"
        );
    }
    assert!(
        !prepared.agent_argv.iter().any(|arg| arg.to_string_lossy().contains(sentinel)),
        "a task variable's value is on the prepared launch argv; {log}"
    );
    assert!(
        !launcher_args
            .iter()
            .any(|arg| arg == "--agent-flags" || arg.starts_with("--agent-flags=")),
        "no --agent-flags reaches the launcher; {log}"
    );
    assert!(
        !sandbox.read("launcher.ran").is_empty(),
        "control: the launcher never ran to the end (see pane.log); {log}"
    );

    // The launcher names the variables, and only names them.
    let named: Vec<&str> = launcher_args
        .windows(2)
        .filter(|pair| pair[0] == NAMES_FLAG)
        .map(|pair| pair[1].as_str())
        .collect();
    assert_eq!(
        named,
        ["TASK_API_TOKEN,TASK_SPACED_VALUE"],
        "the launcher is given the variables' names, once, in order; {log}"
    );
    let bound: Vec<&str> = launcher_args
        .windows(2)
        .filter(|pair| pair[0] == SESSION_FLAG)
        .map(|pair| pair[1].as_str())
        .collect();
    assert_eq!(
        bound,
        [session.as_str()],
        "the launcher is given the session its variables belong to, once; {log}"
    );
    assert_eq!(
        prepared.env.iter().filter(|(name, _)| name == CHANNEL_VAR).count(),
        1,
        "the launch's environment carries its own {CHANNEL_VAR} once, and not the one \
         this process inherited; {log}"
    );

    // The private channel delivers every value, byte for byte, in the
    // launcher's own environment, and in one variable only.
    let environ = sandbox.read("launcher.environ");
    let entries: Vec<(&str, &str)> =
        environ.split('\0').filter_map(|entry| entry.split_once('=')).collect();
    let channels: Vec<&str> = entries
        .iter()
        .filter(|(name, _)| *name == CHANNEL_VAR)
        .map(|(_, value)| *value)
        .collect();
    assert_eq!(
        channels.len(),
        1,
        "the launcher's environment carries {CHANNEL_VAR} once; {log}"
    );
    let (channel_session, channel_vars) = decode_channel(channels[0], log);
    assert_eq!(
        channel_session, *session,
        "{CHANNEL_VAR} is this launch's, bound to its session, not the one another \
         launch left in the environment; {log}"
    );
    assert_eq!(
        channel_vars,
        sandbox.task_vars(),
        "{CHANNEL_VAR} carries every task variable, in order, byte for byte; {log}"
    );
    for (name, _) in sandbox.task_vars() {
        assert!(
            !entries.iter().any(|(entry, _)| *entry == name),
            "{name} itself is not exported to the programs between the pane and the \
             launcher (only {CHANNEL_VAR} is); {log}"
        );
    }

    // Nothing evaluated a value, and nothing left one behind on disk.
    assert!(
        !sandbox.canary().exists(),
        "a shell evaluated a task variable's value; {log}"
    );
    for entry in walk(&sandbox.tmp) {
        let regular = std::fs::symlink_metadata(&entry)
            .map(|meta| meta.file_type().is_file())
            .unwrap_or(false);
        let leaked = regular
            && std::fs::read(&entry)
                .map(|bytes| String::from_utf8_lossy(&bytes).contains(sentinel))
                .unwrap_or(false);
        assert!(
            !leaked,
            "{} still holds a task variable's value after the pane started; {log}",
            entry.display()
        );
    }
}

/// Every path under `dir`, without following symlinks.
fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return found;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
            found.extend(walk(&path));
        }
        found.push(path);
    }
    found
}

/// `ah agent start` (an agent without a direct launcher), recorded: the
/// sentinel crosses tmux, the pane's `$SHELL -c`, `ah agent record` and
/// `ah agent start` without being on any of their command lines.
#[test]
#[serial_test::serial(env)]
fn agent_flags_never_on_a_command_line_agent_start_recorded() {
    let route = Route::AgentStart;
    let launch = launch(
        "agent_flags_never_on_a_command_line_agent_start_recorded",
        route,
        true,
        Placement::SplitPane,
        EnvSize::Large,
    );
    assert!(
        launch.sandbox.read("ah.cmdline").lines().any(|line| line == "record"),
        "control: the launch ran under `ah agent record`; {}",
        launch.log
    );
    assert_values_travel_only_in_the_environment(&launch, route);
}

/// `ah agent start`, not recorded.
#[test]
#[serial_test::serial(env)]
fn agent_flags_never_on_a_command_line_agent_start_unrecorded() {
    let route = Route::AgentStart;
    let launch = launch(
        "agent_flags_never_on_a_command_line_agent_start_unrecorded",
        route,
        false,
        Placement::SplitPane,
        EnvSize::Large,
    );
    assert_values_travel_only_in_the_environment(&launch, route);
}

/// A direct launcher (`ah codex`), recorded. It has no `--agent-flags`
/// option at all, so the old launch also failed to parse there.
#[test]
#[serial_test::serial(env)]
fn agent_flags_never_on_a_command_line_direct_launcher_recorded() {
    let route = Route::DirectLauncher;
    let launch = launch(
        "agent_flags_never_on_a_command_line_direct_launcher_recorded",
        route,
        true,
        Placement::SplitPane,
        EnvSize::Large,
    );
    assert_values_travel_only_in_the_environment(&launch, route);
}

/// An ACP agent under the Agent Harbor UI style (`ah acp client`), recorded.
#[test]
#[serial_test::serial(env)]
fn agent_flags_never_on_a_command_line_acp_client_recorded() {
    let route = Route::AcpClient;
    let launch = launch(
        "agent_flags_never_on_a_command_line_acp_client_recorded",
        route,
        true,
        Placement::SplitPane,
        EnvSize::Large,
    );
    assert_values_travel_only_in_the_environment(&launch, route);
}

/// `ah agent start`, recorded, in a tmux window of its own
/// (`Multiplexer::open_window`, which keeps a dead pane open).
#[test]
#[serial_test::serial(env)]
fn agent_flags_never_on_a_command_line_agent_start_in_a_window() {
    let route = Route::AgentStart;
    let launch = launch(
        "agent_flags_never_on_a_command_line_agent_start_in_a_window",
        route,
        true,
        Placement::OpenWindow,
        EnvSize::Large,
    );
    assert!(
        invocations(&launch.sandbox.read("tmux.args"))
            .iter()
            .any(|invocation| invocation.contains(&"new-window")),
        "control: the pane was opened as a window; {}",
        launch.log
    );
    assert_values_travel_only_in_the_environment(&launch, route);
}

/// `ah agent start`, recorded, with a pane environment small enough for the
/// pane's launcher to run the command as `$SHELL -c '<command>'`: the `-c`
/// string holds the command, and no value.
#[test]
#[serial_test::serial(env)]
fn agent_flags_never_on_a_command_line_agent_start_small_env() {
    let route = Route::AgentStart;
    let launch = launch(
        "agent_flags_never_on_a_command_line_agent_start_small_env",
        route,
        true,
        Placement::SplitPane,
        EnvSize::Small,
    );
    assert_values_travel_only_in_the_environment(&launch, route);
}

/// A direct launcher (`ah codex`), not recorded, in a window of its own,
/// with a small pane environment.
#[test]
#[serial_test::serial(env)]
fn agent_flags_never_on_a_command_line_direct_launcher_in_a_window_small_env() {
    let route = Route::DirectLauncher;
    let launch = launch(
        "agent_flags_never_on_a_command_line_direct_launcher_in_a_window_small_env",
        route,
        false,
        Placement::OpenWindow,
        EnvSize::Small,
    );
    assert_values_travel_only_in_the_environment(&launch, route);
}
