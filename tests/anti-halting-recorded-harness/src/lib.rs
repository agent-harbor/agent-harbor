// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The shared harness for the **live recorder** tests of the anti-halting
//! subsystem: the per-test log, the scratch directories and process tree
//! every process a test starts belongs to, the session's daemon database and
//! queue, the stand-in agent harnesses that replicate each surveyed
//! tool-call contract, the staleness check that keeps a test from passing
//! against a helper binary the test build did not rebuild, and
//! [`stuck_commands`] — the live runner the stuck-command scenarios drive.
//!
//! Used by `ah-cli`'s `live_anti_halting_record.rs` (the takeover itself,
//! end to end through the real recorder) and `background_proc_cli.rs` (the
//! `ah agent pty-snapshot|send-keys|kill|list-background` commands against a
//! real taken-over process), and by the two stuck-command suites
//! (`tests/e2e-tests/acp-client-runs-scenario/tests/stuck_command_scenarios.rs`
//! and `tests/agent-matrix/stuck-commands`). They all drive the **same**
//! recorder, shim and relay, so the harness is a crate rather than a copy
//! per suite: a second copy would be a second definition of what Claude
//! Code's Bash tool does, which is the one thing these tests must not get
//! wrong independently.
//!
//! Unix only, like the process tree and relay it drives: on other targets
//! the crate is empty.

#![cfg(unix)]
#![allow(dead_code)]

pub mod stuck_commands;

use std::fs::File;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ah_notification_routing::{
    AdmissionAllowlist, AgentEventQueue, NO_EVENT_SEEN, NotificationEvent, NotificationStore,
};
use ah_test_process_tree::ProcessTree;

pub const ORG: &str = "org-record";

/// Per-test log file, named (with its size) in assertion messages.
pub struct TestLog {
    pub path: PathBuf,
    pub file: File,
}

impl TestLog {
    pub fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-cli-test-logs");
        std::fs::create_dir_all(&dir).expect("create test log dir");
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        let path = dir.join(format!("{test}-{}-{nanos}.log", std::process::id()));
        let file = File::create(&path).expect("create test log");
        Self { path, file }
    }

    pub fn line(&mut self, message: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", message.as_ref());
    }
}

impl std::fmt::Display for TestLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        write!(f, "log={} ({size} bytes)", self.path.display())
    }
}

/// The first `name` on `PATH` outside the system directories: the
/// development shell's (Nix) build, which loads the `arm64` shim on macOS.
pub fn tool_from_path(name: &str) -> PathBuf {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| {
            candidate.is_file()
                && !["/bin", "/usr/bin", "/sbin", "/usr/sbin", "/System"]
                    .iter()
                    .any(|system| candidate.starts_with(system))
        })
        .unwrap_or_else(|| panic!("no {name} outside the system directories is on PATH; run inside the development shell"))
}

/// The program directories a generated stand-in harness must never name.
///
/// [`tool_from_path`] skips exactly these when it resolves a tool, for the
/// reason this list exists: on NixOS `/bin` holds one file, `sh`, and the
/// rest are absent altogether. A hardcoded path into them fails inside
/// Node's `spawn` with `ENOENT`, the harness exits, and the test that waits
/// for its result reports only a tool call that never completed — nothing in
/// the failure names the cause. Three shapes of [`write_harness`] and three
/// of `ah-cli`'s probe harness were written that way and could not run on
/// any NixOS host.
pub const SYSTEM_PROGRAM_DIRS: [&str; 4] = ["/bin/", "/usr/bin/", "/sbin/", "/usr/sbin/"];

/// Assert that `script` — a generated stand-in harness — can actually run on
/// this host: its shebang interpreter exists, and every program a `spawn`
/// names by absolute path exists and lies outside [`SYSTEM_PROGRAM_DIRS`].
///
/// This is the guard for the mistake described on `SYSTEM_PROGRAM_DIRS`: it
/// fails in the generator's own test, naming the path and the rule, instead
/// of as a tool call that mysteriously never completes several minutes into
/// a recorder test. `what` names the harness for the message.
pub fn assert_harness_names_runnable_programs(script: &str, what: &str) {
    let shebang = script.lines().next().unwrap_or_default();
    let interpreter = shebang
        .strip_prefix("#!")
        .unwrap_or_else(|| panic!("{what} must start with a shebang, not {shebang:?}"));
    assert!(
        Path::new(interpreter).is_file(),
        "{what} runs under {interpreter}, which does not exist on this host; \
         resolve it with tool_from_path"
    );

    // The first argument of each `spawn(...)`, which is the program: either a
    // quoted path or an expression that falls back to one. No first argument
    // in these harnesses contains a comma, so it ends at the first one.
    let mut spawned = Vec::new();
    for (at, _) in script.match_indices("spawn(") {
        let rest = &script[at + "spawn(".len()..];
        let program_argument = rest.split(',').next().unwrap_or(rest);
        // The quoted literals in it, of which the absolute ones are program
        // paths. Both quote styles: a generator interpolates a resolved path
        // as a JSON string (double-quoted) and writes a literal one
        // single-quoted, and a hardcoded path must be caught either way.
        for quote in ['\'', '"'] {
            spawned.extend(
                program_argument
                    .split(quote)
                    .skip(1)
                    .step_by(2)
                    .filter(|literal| literal.starts_with('/')),
            );
        }
    }
    assert!(
        !spawned.is_empty(),
        "{what} spawns nothing by absolute path, so this assertion is \
         checking nothing — did the generator change shape?"
    );
    for program in spawned {
        assert!(
            !SYSTEM_PROGRAM_DIRS.iter().any(|dir| program.starts_with(dir)),
            "{what} spawns {program}, a hardcoded path in a system directory: \
             NixOS has no such program there, so the harness dies with ENOENT \
             far from any message that says so. Resolve it with \
             tool_from_path and interpolate the result."
        );
        assert!(
            Path::new(program).is_file(),
            "{what} spawns {program}, which does not exist on this host"
        );
    }
}

pub fn make_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
        .unwrap_or_else(|error| panic!("chmod {}: {error}", path.display()));
}

/// The session the recording is of, in a daemon database `ah agent notifications`
/// can read (migrated, with the session's row).
pub async fn prepare_session_database(ah_home: &Path, session_id: &str) -> NotificationStore {
    let path = ah_home.join("daemon.sqlite");
    let url = format!("sqlite:{}", path.display());
    drop(
        ah_local_db::Database::open(&url, &Default::default())
            .await
            .expect("migrate the daemon database"),
    );
    let store = NotificationStore::open_at_url(&url).await.expect("migrate the queue");
    sqlx::query(
        "INSERT INTO sessions (id, status, started_at, org_id) VALUES (?, 'running', ?, ?)",
    )
    .bind(session_id)
    .bind("2026-10-17T00:00:00.000Z")
    .bind(ORG)
    .execute(store.pool())
    .await
    .expect("record the session");
    store
}

pub async fn queue_events(store: &NotificationStore, session_id: &str) -> Vec<NotificationEvent> {
    AgentEventQueue::new(store.pool().clone(), AdmissionAllowlist::new())
        .read_from(ORG, session_id, NO_EVENT_SEEN)
        .await
        .expect("read the session's queue")
}

/// `text` without ANSI escape sequences (the log file's field styling).
pub fn strip_ansi(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.peek() == Some(&'[') {
            for next in chars.by_ref() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
            continue;
        }
        plain.push(c);
    }
    plain
}

/// The `ah` binary the live tests drive.
///
/// `ah-cli`'s own test targets have `CARGO_BIN_EXE_ah` and pass it; everyone
/// else resolves the one the workspace built
/// ([`ah_test_paths::require_executable`], which honours `AH_BIN` and knows
/// where the dev shell relocates the target directory).
#[must_use]
pub fn ah_binary() -> PathBuf {
    ah_test_paths::require_executable("ah")
}

/// A test's directories, and the process tree everything it starts belongs to.
pub struct Fixture {
    /// Declared first, so it is dropped first: every process is torn down
    /// before the directories they use are removed.
    pub tree: ProcessTree,
    pub tmp: tempfile::TempDir,
    pub ah_home: PathBuf,
    pub home: PathBuf,
    pub work: PathBuf,
    pub evidence: PathBuf,
    pub unblock: PathBuf,
}

impl Fixture {
    pub fn new(test: &str) -> Self {
        let tmp = tempfile::tempdir().expect("tempdir");
        let ah_home = tmp.path().join("ah-home");
        let home = tmp.path().join("home");
        let work = tmp.path().join("work");
        let evidence = tmp.path().join("evidence");
        for dir in [&ah_home, &home, &work, &evidence] {
            std::fs::create_dir_all(dir).expect("create a test directory");
        }
        let unblock = tmp.path().join("unblock");
        Self {
            tree: ProcessTree::new(test),
            tmp,
            ah_home,
            home,
            work,
            evidence,
            unblock,
        }
    }

    pub fn dir(&self) -> &Path {
        self.tmp.path()
    }
}

/// Refuse to run against a **stale** `ah` binary.
///
/// These tests drive the real recorder out of the build directory, and the
/// behaviour under test is almost always in a library the binary links
/// rather than in the test. `just test-rust-package <suite>` pre-builds it
/// (`CARGO_BUILD_AH_CLI`); the focused form does not, so a change to the
/// monitor, the bridge or the notification channel would be tested against
/// yesterday's `ah` and pass — measured: deleting
/// `LiveCommands::check`'s `check_loop_detection` call left
/// `stuck_scenario_agent_loop` green until `ah` was rebuilt. The whole
/// `crates/` tree is the source set, because that is what the binary is
/// built from.
pub fn require_fresh_ah_binary() {
    ah_command_relay::testing::require_fresh(
        &ah_binary(),
        &ah_test_paths::workspace_root().join("crates"),
        "cargo build -p ah-cli --bin ah",
    );
}

/// Refuse to run against a **stale** helper binary.
///
/// These tests drive binaries from the build directory that the test build
/// does not rebuild: `cargo nextest run -p ah-cli` builds this harness and
/// the `ah` binary, never the separate `ah-command-relay` package nor the
/// command-trace shim's cdylib. A stale one makes the test prove nothing and
/// it still passes — measured: the `relay::release` → `_exit(1)` mutation
/// passed `just test-rust-package-focused ah-cli --test
/// live_anti_halting_record` until the relay was rebuilt. `just
/// test-rust-package ah-cli` pre-builds both (`CARGO_BUILD_AH_COMMAND_RELAY`,
/// `CARGO_BUILD_AH_COMMAND_TRACE_SHIM`); the focused form does not, so the
/// check is here.
pub fn require_fresh_helper_binaries() {
    let crates = ah_test_paths::workspace_root().join("crates");
    let target = ah_test_paths::profile_dir("debug");
    ah_command_relay::testing::require_fresh(
        &target.join("ah-command-relay"),
        &crates.join("ah-command-relay/src"),
        "cargo build -p ah-command-relay",
    );
    if let Some(shim) = ah_command_trace_proto::shim_artifact::find_in_dir(&target) {
        ah_command_relay::testing::require_fresh(
            &shim,
            &crates.join("ah-command-trace-shim/src"),
            "cargo build -p ah-command-trace-shim",
        );
    }
}

/// What a stand-in harness replicates, and where that behaviour was read from.
///
/// Each shape reproduces one real harness's **tool-call contract** — how it
/// spawns the command, what it waits for before the call completes, and what
/// it does to the process afterwards — from the sources cited in
/// `specs/Agent-Anti-Halting.md` § "What each harness waits for (the
/// transport's contract)". The paths below are inside each project's own
/// checkout at the revision named in that table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarnessShape {
    /// Claude Code 2.1.272's Bash tool: `bash -c -l <snapshot && eval '<cmd>'
    /// < /dev/null && pwd -P>` spawned `detached` with **stdout and stderr on
    /// one regular file** and stdin a pipe; the call completes on the shell's
    /// `exit` event **alone**, the output file is then re-read from offset 0
    /// and deleted; a signal death is reported as 144 (`SIGTERM`) or 1.
    /// (bundle `chunk_g7_272.pretty.js`: spawn 143611-143635, command 143004 /
    /// 143026, stdio 143870-143874, exit-only completion 33485, re-read 33497 /
    /// 33295, `deleteOutputFile` 33504-33507, signal mapping 33450.)
    ClaudeCodeBashTool,
    /// Codex's unified exec (`openai/codex` 6b991972c5): `<shell> -lc <cmd>`
    /// in a **new session**, stdin `/dev/null`, stdout and stderr two pipes;
    /// the call completes on exit plus an output-closure wait capped at 50 ms
    /// (`POST_EXIT_CLOSE_WAIT_CAP`), and the process group is **`SIGKILL`ed**
    /// when the call's process handle drops. A signal death is 128 + signal.
    /// (`codex-rs/core/src/tools/handlers/unified_exec.rs:102-118`,
    /// `utils/pty/src/pipe.rs:156,272-282`, `posix_child.rs:148-152,209`,
    /// `core/src/unified_exec/process_manager.rs:1605,1643-1672`,
    /// `process.rs:700-704`, `utils/pty/src/process_group.rs:269-283`.)
    CodexUnifiedExec,
    /// Gemini CLI's `ShellExecutionService` child_process path (0.66.0-nightly,
    /// what `-p`/non-TTY runs): `bash -c "( <cmd> ); exit $__code"` spawned
    /// `detached`, stdin `/dev/null`, two pipes; the call completes on
    /// **`close`** — the exit *and* end-of-file on both pipes, with no cap.
    /// (`packages/core/src/services/shellExecutionService.ts:698-705,934`,
    /// `packages/core/src/tools/shell.ts:144`.)
    GeminiChildProcess,
    /// opencode 1.19.0's shell tool: `$SHELL -c <cmd>` spawned `detached`,
    /// stdin ignored, two pipes; the call completes on **`close`** (exit and
    /// both pipes closed, no cap), and a **non-zero exit sends one `SIGTERM`
    /// to the process group** — which the detach's exit 119 is. The model is shown the
    /// output text and no exit code at all.
    /// (the 1.19.0 bundle's `ChildProcess.make`/`CrossSpawnSpawner`, extracted
    /// as `oc-bash-region.js` / `opencode-strings.txt:114448,114453`.)
    OpencodeShell,
}

impl HarnessShape {
    /// The `--agent-software` the recorder is told the session runs, which is
    /// what selects the transport's verified harness
    /// (`ah_cli::live_anti_halting::takeover_harness`).
    pub fn agent_software(self) -> &'static str {
        match self {
            Self::ClaudeCodeBashTool => "claude",
            Self::CodexUnifiedExec => "codex",
            Self::GeminiChildProcess => "gemini",
            Self::OpencodeShell => "opencode",
        }
    }

    /// The shape's name in the stand-in harness's specification.
    pub fn key(self) -> &'static str {
        match self {
            Self::ClaudeCodeBashTool => "claude",
            Self::CodexUnifiedExec => "codex",
            Self::GeminiChildProcess => "gemini",
            Self::OpencodeShell => "opencode",
        }
    }

    /// Whether the harness shows its model the command's exit code at all
    /// (opencode shows only the output text, so for it the block's wording is
    /// the whole message).
    pub fn reports_exit_code(self) -> bool {
        self != Self::OpencodeShell
    }
}

/// The stand-in harness: one Node.js program that implements every shape in
/// [`HarnessShape`], runs the command its specification names, writes the
/// tool call's result as JSON the moment the call completes, and then idles
/// until the test unblocks it (so the test can inspect the session while the
/// recorder is still running).
pub fn write_harness(dir: &Path) -> PathBuf {
    let node = tool_from_path("node");
    // The shell each shape spawns, resolved per host rather than named
    // outright: see `assert_harness_names_runnable_programs`.
    let bash = tool_from_path("bash");
    let path = dir.join("harness.js");
    std::fs::write(
        &path,
        format!(
            r#"#!{node}
// A stand-in for one real agent harness's tool call. See `HarnessShape` in
// crates/ah-cli/tests/live_anti_halting_record.rs for what each shape
// replicates and the sources it was read from.
const {{ spawn }} = require('child_process');
const fs = require('fs');
const spec = JSON.parse(fs.readFileSync(process.argv[2], 'utf8'));
const SIGNALS = {{ SIGHUP: 1, SIGINT: 2, SIGQUIT: 3, SIGKILL: 9, SIGTERM: 15 }};

function finish(result) {{
  // Written atomically: the test polls for this file.
  fs.writeFileSync(spec.result + '.tmp', JSON.stringify(result));
  fs.renameSync(spec.result + '.tmp', spec.result);
  // Idle until the test says the session may end.
  const wait = setInterval(() => {{
    if (fs.existsSync(spec.unblock)) {{ clearInterval(wait); process.exit(0); }}
  }}, 50);
}}

function collect(child) {{
  let text = '';
  child.stdout.on('data', (chunk) => {{ text += chunk; }});
  child.stderr.on('data', (chunk) => {{ text += chunk; }});
  return () => text;
}}

if (spec.shape === 'claude') {{
  // stdout and stderr are ONE regular file; stdin is a pipe. The call
  // completes on `exit` alone, then the file is read from offset 0 and
  // deleted. `eval '<cmd>' < /dev/null && pwd -P >| <file>` is the real
  // command chain.
  const out = fs.openSync(spec.outputFile, 'w');
  const chain = "eval " + JSON.stringify(spec.command).replace(/'/g, "'\\''")
    + " < /dev/null && pwd -P >| " + JSON.stringify(spec.cwdFile);
  // `stdinFromAgent` drops the `< /dev/null` the real tool always writes, so
  // the command reads the stdin PIPE the tool gave the shell. Claude Code
  // never does that; it is here for the one test that has to observe
  // `ah agent send-keys` reaching a real taken-over command, which needs a
  // command that reads its standard input. Everything else about the shape —
  // the spawn, the one regular file for both output streams, the exit-only
  // completion, the re-read and the delete — is unchanged.
  const stdin = spec.stdinFromAgent ? "" : " < /dev/null";
  const child = spawn('{bash}', ['-c', '-l', "eval '" + spec.command + "'" + stdin + " && pwd -P >| '" + spec.cwdFile + "'"], {{
    detached: true,
    stdio: ['pipe', out, out],
    env: {{ ...process.env, AI_AGENT: 'claude-code_2-1-272_agent' }},
  }});
  void chain;
  child.on('exit', (code, signal) => {{
    const text = fs.readFileSync(spec.outputFile, 'utf8');
    try {{ fs.unlinkSync(spec.outputFile); }} catch (error) {{ void error; }}
    // Claude Code maps a signal death to 144 (SIGTERM) or 1.
    const reported = code === null ? (signal === 'SIGTERM' ? 144 : 1) : code;
    finish({{ code: reported, signal: signal || null, text }});
  }});
}} else if (spec.shape === 'codex') {{
  const child = spawn('{bash}', ['-lc', spec.command], {{
    detached: true,                      // ProcessMode::NewSession
    stdio: ['ignore', 'pipe', 'pipe'],   // stdin /dev/null, two pipes
  }});
  const text = collect(child);
  child.on('exit', (code, signal) => {{
    // POST_EXIT_CLOSE_WAIT_CAP: at most 50 ms for the pipes to close.
    setTimeout(() => {{
      const reported = code === null ? 128 + (SIGNALS[signal] || 0) : code;
      finish({{ code: reported, signal: signal || null, text: text() }});
      // Dropping the process handle SIGKILLs its process group.
      try {{ process.kill(-child.pid, 'SIGKILL'); }} catch (error) {{ void error; }}
    }}, 50);
  }});
}} else if (spec.shape === 'gemini') {{
  // A subshell, never exec'd in place, and `close`: exit AND EOF on both
  // pipes, with no cap.
  const child = spawn('{bash}', ['-c', '( ' + spec.command + ' )\nexit $?'], {{
    detached: true,
    stdio: ['ignore', 'pipe', 'pipe'],
  }});
  const text = collect(child);
  child.on('close', (code, signal) => {{
    finish({{ code, signal: signal || null, text: text() }});
  }});
}} else if (spec.shape === 'opencode') {{
  const child = spawn(process.env.SHELL || '{bash}', ['-c', spec.command], {{
    detached: true,
    stdio: ['ignore', 'pipe', 'pipe'],
  }});
  const text = collect(child);
  child.on('close', (code, signal) => {{
    finish({{ code, signal: signal || null, text: text() }});
    // A non-zero exit sends one SIGTERM to the process group.
    if (code !== 0) {{
      try {{ process.kill(-child.pid, 'SIGTERM'); }} catch (error) {{ void error; }}
    }}
  }});
}} else {{
  throw new Error('unknown shape ' + spec.shape);
}}
"#,
            node = node.display(),
            bash = bash.display()
        ),
    )
    .expect("write the stand-in harness");
    make_executable(&path);
    path
}

/// What the stand-in harness reported for its tool call.
#[derive(Debug, serde::Deserialize)]
pub struct ToolCall {
    pub code: Option<i32>,
    pub signal: Option<String>,
    pub text: String,
}

/// Fast monitor tuning for a takeover: a 1 s deadline, `auto_background`
/// delivery, and a generous interactive-background timeout so nothing is
/// auto-terminated while the test looks at it.
pub fn write_takeover_config(dir: &Path, evidence: &Path) -> PathBuf {
    let path = dir.join("config.toml");
    std::fs::write(
        &path,
        format!(
            "[anti_halting.timeouts]\n\
             base_timeout = \"1s\"\n\
             max_extended_timeout = \"1s\"\n\
             extension_increment = \"1s\"\n\
             sample_interval = \"100ms\"\n\
             min_runtime_before_stuck_check = \"0s\"\n\
             \n\
             [anti_halting.diagnostics]\n\
             level = \"L1\"\n\
             budget = \"2s\"\n\
             artifacts_dir = \"{}\"\n\
             \n\
             [anti_halting.process_timeouts]\n\
             mode = \"auto_background\"\n\
             initial_timeout = \"1h\"\n\
             \n\
             [anti_halting.interactive_background]\n\
             timeout = \"5m\"\n",
            evidence.display()
        ),
    )
    .expect("write the takeover configuration");
    path
}

/// Whether `pid` has terminated (gone, or an unreaped zombie).
///
/// Read from the process table directly, never through a `ps` subprocess: a
/// `ps` that cannot be run is no evidence of death, and on NixOS there is no
/// `/bin/ps` to run (`ah_test_process_tree::state`).
pub fn process_gone(pid: u32) -> bool {
    ah_test_process_tree::pid_terminated(pid)
}

pub fn poll_for(timeout: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    done()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The regression test for the hardcoded `/bin/bash` spawns: every
    /// program the generated harness runs must exist on this host.
    ///
    /// Before this was fixed, three of the four shapes spawned `/bin/bash`,
    /// so on any NixOS host `test_a_claude_code_bash_tool_call_...`,
    /// `..._codex_unified_exec_call_...` and `..._gemini_cli_child_process_...`
    /// failed with a tool call that "must complete once its command is taken
    /// over" — a message that names neither the shell nor the missing path.
    #[test]
    fn the_stand_in_harness_names_programs_that_exist() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let harness = write_harness(dir.path());
        let script = std::fs::read_to_string(&harness).expect("read the harness back");
        assert_harness_names_runnable_programs(&script, "the stand-in agent harness");
    }

    /// Every shape spawns a shell, so the resolved path appears once per
    /// shape: a shape added without one would otherwise go unnoticed by the
    /// test above, which only checks the paths that are there.
    #[test]
    fn every_shape_of_the_stand_in_harness_spawns_a_resolved_shell() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let harness = write_harness(dir.path());
        let script = std::fs::read_to_string(&harness).expect("read the harness back");
        let shapes = ["'claude'", "'codex'", "'gemini'", "'opencode'"];
        for shape in shapes {
            assert!(
                script.contains(shape),
                "the harness still implements the {shape} shape"
            );
        }
        assert_eq!(
            script.matches("spawn(").count(),
            shapes.len(),
            "one spawn per shape, each with a resolved program"
        );
    }
}
