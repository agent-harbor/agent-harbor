// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Notification Channel M10: `ah agent record` runs the session's live
//! Anti-Halting Monitor.
//!
//! The layer is the real recorder process. Each test records a stand-in agent
//! whose command stalls: the recorder injects the shim, the shim reports the
//! command to the recorder's bridge, the bridge's monitor diagnoses and
//! concludes the stall, and the conclusion is published to the session's
//! queue in the daemon database the session's `ah agent notifications` reads. The
//! agent then unblocks its command, which exits 0: the standing line is
//! retracted, and the recovery is recorded in the session's recording as
//! `AntiHaltingResumeConfirmed` — which only an end **with exit code 0**
//! confirms, so each recovery proves the exit code reached the monitor.
//!
//! Covered:
//!
//! * both recorder shapes: the foreground recorder (`ah agent record
//!   --headless`, what the direct launchers run) and the headless passthrough
//!   recorder (`--passthrough --headless`, what the REST executor launches
//!   every session as);
//! * the REST executor's **production launch shape**: the passthrough
//!   recorder around `ah agent start --agent claude --no-record
//!   --non-interactive`, which runs the agent through the `sh -c` stdin-prompt
//!   wrapper — the wrapper and the agent are plumbing, the agent's own
//!   `/bin/zsh -c` is the command, and the MCP servers the agent starts (one
//!   through `npx`, which runs its bin with `sh -c`; one through a shell,
//!   speaking JSON-RPC) are not commands;
//! * commands run by Apple's own shells (`/bin/zsh`, `/bin/bash`), spawned
//!   the way agents spawn them (Node.js `child_process.spawn`);
//! * commands whose shell does **not** load the shim — `/bin/dash`, which the
//!   kernel runs with pointer authentication enabled, so the shim is withheld
//!   from it: the position every protected system binary without a drop-in
//!   replacement is in on macOS (`/bin/zsh` among them) — whose start and end
//!   (with its exit code) come from the parent's spawn and wait hooks, after
//!   `posix_spawn` and after `fork`+`exec`;
//! * what the agent runs through `/bin/sh` and `/bin/bash` on macOS: those
//!   are executed as the drop-in replacements Agent Harbor ships (the
//!   `sandbox-tools` package), which keep the shim, so a server the agent
//!   starts with `/bin/bash -c 'exec …'` and an agent launched through
//!   `/bin/sh -c 'exec …'` are traced
//!   (specs/Command-Execution-Tracing.md § 7).
//!
//! Every process a test starts — the recorder and everything below it,
//! including what leaves the recorder's process group or outlives its parent
//! — is torn down when the test ends, however it ends (success, a failed
//! assertion, a deadline's panic, a termination signal from the test runner):
//! the recorder is a root of the test's `ah_test_process_tree::ProcessTree`.
//! `test_a_run_that_fails_mid_flight_leaves_no_process_behind` proves it.
//!
//! The shim library must be built (`just build-rust-test-binaries` builds it
//! with the rest), and Node.js must be on `PATH` (the development shell).
//!
//! @tag anti-halting
//! @tag agent-notification-channel
//! @tag integration

#![cfg(unix)]

use ah_process_output::ReliableOutput;
use std::ffi::OsString;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ah_notification_routing::{NotificationEvent, STALL_CONCLUDED};
use ah_recorder::{AhrEvent, AhrReader};
use ah_rest_api_contract::SessionEvent;
use ah_test_process_tree::{MarkedProcess, ProcessTree, marked_processes};

/// The harness shared with `background_proc_cli.rs`: the per-test log, the
/// scratch directories and process tree, the session's database and queue,
/// the stand-in agent harnesses and the helper-binary staleness check.
#[path = "common/takeover_session.rs"]
mod takeover_session;
use takeover_session::{
    Fixture, HarnessShape, ORG, TestLog, ToolCall, assert_harness_names_runnable_programs,
    make_executable, poll_for, prepare_session_database, process_gone, queue_events,
    require_fresh_helper_binaries, strip_ansi, tool_from_path, write_harness,
    write_takeover_config,
};

/// The command every stand-in agent stalls in.
const STALLED_SCRIPT: &str = "sleep 600; :";

fn js(path: &Path) -> String {
    serde_json::to_string(&path.to_string_lossy()).expect("a JSON string")
}

/// `path` as one single-quoted `sh` word.
fn sh_quote(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', r"'\''"))
}

/// The variable naming the file a [`sleep_pid_shim`] writes its PID to.
const SLEEP_PID_FILE_VAR: &str = "AH_TEST_SLEEP_PID_FILE";

/// A directory beside `unblock` holding a `sleep` that records its own PID in
/// the file `$AH_TEST_SLEEP_PID_FILE` names, then `exec`s the real `sleep`
/// (so the recorded PID *is* the `sleep`).
///
/// The stand-in agents end a stalled `{shell} -c 'sleep 600; :'` by killing
/// that shell's `sleep`, so the shell goes on to finish with exit code 0. The
/// shell forks the `sleep` itself, so the stand-in never learns its PID; it
/// used to find it with `pkill -P <shell>`. A test kills only the PIDs it
/// started, never by name, pattern or parentage, so each stand-in puts this
/// directory first on its command's `PATH` and kills exactly the PID its
/// command's `sleep` recorded. The command string the monitor reports is
/// unchanged.
fn sleep_pid_shim(unblock: &Path) -> PathBuf {
    let dir = unblock.with_file_name("sleep-pid-shim");
    std::fs::create_dir_all(&dir).expect("create the sleep PID shim directory");
    ah_test_process_tree::write_executable(
        dir.join("sleep"),
        format!(
            "#!{bash}\n\
             if [ -n \"${{{var}:-}}\" ]; then echo \"$$\" > \"${var}\"; fi\n\
             exec {sleep} \"$@\"\n",
            bash = tool_from_path("bash").display(),
            var = SLEEP_PID_FILE_VAR,
            sleep = sh_quote(&tool_from_path("sleep")),
        ),
    )
    .expect("write the sleep PID shim");
    dir
}

/// Node.js helpers for a stand-in that runs commands through
/// [`sleep_pid_shim`]: `recordingSleep(name, env)` is the environment that
/// makes the command's `sleep` record its PID under `name`, and
/// `endRecordedSleep(name, fallback)` kills exactly that PID once it is
/// recorded (waiting up to 10 s for it), or calls `fallback` if it never is.
fn node_sleep_pid_helpers(shim: &Path) -> String {
    format!(
        "const SLEEP_SHIM = {shim};\n\
         const sleepPidFile = (name) => SLEEP_SHIM + '/' + name + '.pid';\n\
         const recordingSleep = (name, env) => ({{ ...(env || process.env), PATH: SLEEP_SHIM + ':' + (process.env.PATH || ''), {var}: sleepPidFile(name) }});\n\
         const recordedSleep = (name) => {{ try {{ return Number(require('fs').readFileSync(sleepPidFile(name), 'utf8').trim()) || 0; }} catch {{ return 0; }} }};\n\
         const endRecordedSleep = (name, fallback) => {{\n\
         \x20 const deadline = Date.now() + 10000;\n\
         \x20 const attempt = () => {{\n\
         \x20   const pid = recordedSleep(name);\n\
         \x20   if (pid > 0) {{ try {{ process.kill(pid, 'SIGTERM'); }} catch {{}} return; }}\n\
         \x20   if (Date.now() < deadline) {{ setTimeout(attempt, 50); return; }}\n\
         \x20   console.error(`no sleep recorded its PID in ${{sleepPidFile(name)}}`);\n\
         \x20   if (fallback) fallback();\n\
         \x20 }};\n\
         \x20 attempt();\n\
         }};\n",
        shim = js(shim),
        var = SLEEP_PID_FILE_VAR,
    )
}

/// The `sh` lines that kill exactly the `sleep` a [`sleep_pid_shim`] recorded
/// in `pid_file` (waiting up to 10 s for it), or, if none is recorded, the
/// command `$stuck` itself.
fn sh_end_recorded_sleep(pid_file: &Path, signal: &str) -> String {
    let pid_file = sh_quote(pid_file);
    format!(
        "for _ in $(seq 1 100); do [ -s {pid_file} ] && break; sleep 0.1; done\n\
         if [ -s {pid_file} ]; then kill -{signal} \"$(cat {pid_file})\"; \
         else echo 'no sleep recorded its PID' >&2; kill -{signal} \"$stuck\"; fi\n"
    )
}

/// The bash stand-in agent: it runs one command, `{shell} -c 'sleep 600; :'`
/// in the background (`fork`+`exec`), waits until the test has seen the stall
/// reported, then unblocks it — kills the shell's `sleep` by the PID it
/// recorded (see [`sleep_pid_shim`]), so the shell goes on to finish with
/// exit code 0 — and exits.
fn write_bash_agent(dir: &Path, unblock: &Path, shell: &str) -> PathBuf {
    let path = dir.join("agent.sh");
    let shim = sleep_pid_shim(unblock);
    let pid_file = shim.join("stalled.pid");
    std::fs::write(
        &path,
        format!(
            "set -u\n\
             PATH={shim}:\"$PATH\" {var}={pid} {shell} -c '{STALLED_SCRIPT}' &\n\
             stuck=$!\n\
             for _ in $(seq 1 1800); do [ -e '{unblock}' ] && break; sleep 0.1; done\n\
             {end}\
             wait \"$stuck\"\n\
             echo agent-done\n",
            shim = sh_quote(&shim),
            var = SLEEP_PID_FILE_VAR,
            pid = sh_quote(&pid_file),
            end = sh_end_recorded_sleep(&pid_file, "TERM"),
            unblock = unblock.display()
        ),
    )
    .expect("write the stand-in agent");
    path
}

/// A stdio MCP server: it answers every request on its standard input with a
/// JSON-RPC result (the TypeScript SDK puts `result` first) and exits at the
/// end of its input.
fn write_mcp_server(dir: &Path, node: &Path) -> PathBuf {
    let path = dir.join("server.js");
    std::fs::write(
        &path,
        format!(
            "#!{node}\n\
             const readline = require('readline');\n\
             readline.createInterface({{ input: process.stdin }}).on('line', (line) => {{\n\
             \x20 let request; try {{ request = JSON.parse(line); }} catch {{ return; }}\n\
             \x20 process.stdout.write(JSON.stringify({{ result: {{}}, jsonrpc: '2.0', id: request.id }}) + '\\n');\n\
             }}).on('close', () => process.exit(0));\n",
            node = node.display()
        ),
    )
    .expect("write the MCP server");
    make_executable(&path);
    path
}

/// An npm project with `mcp-test-server` as a local bin, for `npx
/// --no-install mcp-test-server`: npm runs it through `sh -c`.
fn write_npm_project(dir: &Path, server: &Path) -> PathBuf {
    let project = dir.join("mcp-project");
    let bin = project.join("node_modules/.bin");
    std::fs::create_dir_all(&bin).expect("create the npm project");
    std::fs::write(
        project.join("package.json"),
        r#"{ "name": "mcp-host", "version": "1.0.0", "private": true }"#,
    )
    .expect("write package.json");
    std::os::unix::fs::symlink(server, bin.join("mcp-test-server")).expect("link the bin");
    project
}

/// The Node.js stand-in agent — spawning its commands the way Claude Code,
/// Codex or Gemini CLI do (`child_process.spawn`, i.e. `posix_spawn`): it runs
/// `{shell} -c 'sleep 600; :'`, unblocks it once the test says so, and exits
/// with the command's status. With `mcp`, it first starts two MCP servers as
/// agents do — `npx --no-install mcp-test-server` (npm runs the bin through
/// `sh -c`), idle, and `bash -c 'exec node server.js'`, which it sends
/// `initialize` — and stops them at the end. It answers `--version` like
/// Claude Code, for `ah agent start`'s probe. With `AH_TEST_LEAVE_A_STRAY`
/// in its environment it also leaves a stray behind, as a daemonizing tool
/// does: a `sleep` in a session of its own (Node.js `detached` spawns call
/// `setsid`) whose parent has exited, so neither the recorder's process
/// group nor any parent link leads to it.
fn write_node_agent(dir: &Path, unblock: &Path, shell: &str, mcp: Option<&Path>) -> PathBuf {
    let node = tool_from_path("node");
    let path = dir.join("agent.js");
    std::fs::write(
        &path,
        format!(
            "#!{}\n{}",
            node.display(),
            node_agent_body(unblock, shell, mcp)
        ),
    )
    .expect("write the stand-in agent");
    make_executable(&path);
    path
}

/// The Node.js stand-in agent of [`write_node_agent`], relaunching itself the
/// way Gemini CLI does (`packages/cli/index.ts`): the process started runs a
/// child of its own image on the same script with a larger heap
/// (`--max-old-space-size`), inheriting its standard streams, and exits with
/// its status; the child runs the tools.
fn write_relaunching_node_agent(dir: &Path, unblock: &Path, shell: &str) -> PathBuf {
    let node = tool_from_path("node");
    let path = dir.join("agent.js");
    std::fs::write(
        &path,
        format!(
            "#!{node}\n\
             if (!process.env.AH_TEST_NO_RELAUNCH) {{\n\
             \x20 const child = require('child_process').spawn(process.execPath,\n\
             \x20   [...process.execArgv, '--max-old-space-size=4096', __filename, ...process.argv.slice(2)],\n\
             \x20   {{ stdio: 'inherit', env: {{ ...process.env, AH_TEST_NO_RELAUNCH: 'true' }} }});\n\
             \x20 child.on('exit', (code) => process.exit(code ?? 1));\n\
             }} else {{\n{body}}}\n",
            node = node.display(),
            body = node_agent_body(unblock, shell, None),
        ),
    )
    .expect("write the stand-in agent");
    make_executable(&path);
    path
}

/// An agent installed the way npm installs Codex: `codex` is a
/// `#!/usr/bin/env node` wrapper (`codex-cli/bin/codex.js`) that runs the
/// agent's native binary as its child, inheriting its standard streams, and
/// exits with its status. The native binary — a Python stand-in, an image of
/// its own — runs `{shell} -c 'sleep 600; :'`, unblocks it once the test says
/// so, and exits with its status.
fn write_npm_wrapped_native_agent(dir: &Path, unblock: &Path, shell: &str) -> PathBuf {
    let python = tool_from_path("python3");
    let native = dir.join("vendor").join("codex");
    std::fs::create_dir_all(native.parent().expect("vendor dir")).expect("create vendor dir");
    std::fs::write(
        &native,
        format!(
            "#!{python}\n\
             import os, signal, subprocess, sys, time\n\
             # The command's `sleep` records its PID (the test's sleep PID shim);\n\
             # it is killed by that PID, never by name or parentage.\n\
             pid_file = os.path.join({shim}, 'stalled.pid')\n\
             env = dict(os.environ, PATH={shim} + ':' + os.environ.get('PATH', ''), {var}=pid_file)\n\
             stalled = subprocess.Popen([{shell}, '-c', {script}], stdin=subprocess.DEVNULL,\n\
             \x20   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=env)\n\
             while not os.path.exists({unblock}):\n\
             \x20   time.sleep(0.1)\n\
             def recorded():\n\
             \x20   try:\n\
             \x20       with open(pid_file) as f: return int(f.read().strip() or 0)\n\
             \x20   except (OSError, ValueError): return 0\n\
             deadline = time.monotonic() + 10\n\
             while not recorded() and time.monotonic() < deadline:\n\
             \x20   time.sleep(0.05)\n\
             if recorded():\n\
             \x20   os.kill(recorded(), signal.SIGTERM)\n\
             else:\n\
             \x20   print('no sleep recorded its PID', file=sys.stderr)\n\
             \x20   stalled.terminate()\n\
             code = stalled.wait()\n\
             print(f'stalled command exit {{code}}')\n\
             sys.exit(0 if code == 0 else 1)\n",
            python = python.display(),
            shell = serde_json::to_string(shell).expect("JSON"),
            script = serde_json::to_string(STALLED_SCRIPT).expect("JSON"),
            unblock = js(unblock),
            shim = js(&sleep_pid_shim(unblock)),
            var = SLEEP_PID_FILE_VAR,
        ),
    )
    .expect("write the native stand-in");
    make_executable(&native);
    let wrapper = dir.join("codex");
    std::fs::write(
        &wrapper,
        format!(
            "#!/usr/bin/env node\n\
             // The argument vector it was started with, for the test to compare\n\
             // with an untraced start through `env`.\n\
             require('fs').writeFileSync(process.env.AH_TEST_ARGV_FILE || '/dev/null',\n\
             \x20 JSON.stringify([process.argv0, ...process.argv.slice(1)]));\n\
             if (process.env.AH_TEST_ARGV_ONLY) process.exit(0);\n\
             const child = require('child_process').spawn({native}, process.argv.slice(2),\n\
             \x20 {{ stdio: 'inherit', env: {{ ...process.env, CODEX_MANAGED_BY_NPM: '1' }} }});\n\
             child.on('exit', (code) => process.exit(code ?? 1));\n",
            native = js(&native),
        ),
    )
    .expect("write the npm wrapper");
    make_executable(&wrapper);
    wrapper
}

/// The body of the Node.js stand-in agent (see [`write_node_agent`]).
fn node_agent_body(unblock: &Path, shell: &str, mcp: Option<&Path>) -> String {
    let node = tool_from_path("node");
    let npx = tool_from_path("npx");
    let (mcp_project, mcp_server) = match mcp {
        Some(project) => (
            js(project),
            js(&project.join("node_modules/.bin/mcp-test-server")),
        ),
        None => ("null".to_string(), "null".to_string()),
    };
    format!(
        "const {{ spawn }} = require('child_process');\n\
             const fs = require('fs');\n\
             {sleep_helpers}\
             if (process.argv.includes('--version')) {{ console.log('2.1.272 (Claude Code)'); process.exit(0); }}\n\
             const UNBLOCK = {unblock};\n\
             const MCP_PROJECT = {mcp_project};\n\
             const MCP_SERVER = {mcp_server};\n\
             const helpers = [];\n\
             const idlers = [];\n\
             if (process.env.AH_TEST_LEAVE_A_STRAY) {{\n\
             \x20 spawn('/bin/sh', ['-c', 'sleep 600 & exit 0'], {{ detached: true, stdio: 'ignore', env: {{ ...process.env, AI_AGENT: 'claude-code_2-1-300_harness' }} }}).unref();\n\
             }}\n\
             if (MCP_PROJECT) {{\n\
             \x20 helpers.push(spawn({npx}, ['--no-install', 'mcp-test-server'], {{\n\
             \x20   cwd: MCP_PROJECT, stdio: ['pipe', 'pipe', 'ignore'],\n\
             \x20   env: {{ ...process.env, npm_config_cache: MCP_PROJECT + '/.npm', npm_config_update_notifier: 'false', npm_config_offline: 'true' }},\n\
             \x20 }}));\n\
             \x20 const direct = spawn({bash_js}, ['-c', 'exec \"$0\" \"$1\"', {node_js}, MCP_SERVER], {{ stdio: ['pipe', 'pipe', 'ignore'] }});\n\
             \x20 direct.stdin.write(JSON.stringify({{ jsonrpc: '2.0', id: 0, method: 'initialize', params: {{}} }}) + '\\n');\n\
             \x20 helpers.push(direct);\n\
             \x20 // Shells the agent runs for itself, idling past every deadline:\n\
             \x20 // Agent Harbor's notification hook, a Claude Code harness hook\n\
             \x20 // and its shell-environment snapshot.\n\
             \x20 // Each idler's `sleep` records its PID under the idler's name.\n\
             \x20 idlers.push(['idler-hook', spawn('/bin/sh', ['-c', \"'/nonexistent/ah' agent notification-hook --format codex || sleep 600\"], {{ stdio: 'ignore', env: recordingSleep('idler-hook') }})]);\n\
             \x20 idlers.push(['idler-harness', spawn('/bin/sh', ['-c', 'sleep 600'], {{ stdio: 'ignore', env: recordingSleep('idler-harness', {{ ...process.env, AI_AGENT: 'claude-code_2-1-300_harness' }}) }})]);\n\
             \x20 idlers.push(['idler-snapshot', spawn('/bin/zsh', ['-c', '-l', 'SNAPSHOT_FILE=/dev/null\\nsleep 600'], {{ stdio: 'ignore', env: recordingSleep('idler-snapshot') }})]);\n\
             }}\n\
             const stalled = spawn({shell}, ['-c', {script}], {{ stdio: 'ignore', env: recordingSleep('stalled') }});\n\
             const timer = setInterval(() => {{\n\
             \x20 if (!fs.existsSync(UNBLOCK)) return;\n\
             \x20 clearInterval(timer);\n\
             \x20 endRecordedSleep('stalled', () => stalled.kill());\n\
             }}, 100);\n\
             stalled.on('exit', (code, signal) => {{\n\
             \x20 for (const helper of helpers) {{ helper.stdin.end(); }}\n\
             \x20 // Exactly the PIDs this agent started or its idlers' `sleep`s recorded:\n\
             \x20 // the `sleep` (if its shell forked one), then the shell itself (which\n\
             \x20 // is the `sleep` when the shell `exec`ed it, or a login profile put the\n\
             \x20 // system `sleep` ahead of the recording one).\n\
             \x20 for (const [name, idler] of idlers) {{\n\
             \x20   const pid = recordedSleep(name);\n\
             \x20   if (pid > 0) {{ try {{ process.kill(pid, 'SIGTERM'); }} catch {{}} }}\n\
             \x20   idler.kill('SIGTERM');\n\
             \x20 }}\n\
             \x20 console.log(`stalled command exit ${{code}} ${{signal}}`);\n\
             \x20 setTimeout(() => process.exit(code === 0 ? 0 : 1), 300);\n\
             }});\n",
        node_js = js(&node),
        npx = js(&npx),
        // Only an `exec` trampoline for the MCP server, so it is resolved
        // per host; `shell` below is the program under test and stays as the
        // caller named it.
        bash_js = js(&tool_from_path("bash")),
        sleep_helpers = node_sleep_pid_helpers(&sleep_pid_shim(unblock)),
        unblock = js(unblock),
        shell = serde_json::to_string(shell).expect("JSON"),
        script = serde_json::to_string(STALLED_SCRIPT).expect("JSON"),
    )
}

/// Fast monitor tuning: a 1 s deadline with no room for extensions (each
/// deadline runs the full ladder) and no minimum runtime before it, a 2 s
/// diagnosis, checks every 100 ms, evidence under `evidence`.
fn write_config(dir: &Path, evidence: &Path) -> PathBuf {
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
             budget = \"2s\"\n\
             artifacts_dir = \"{}\"\n",
            evidence.display()
        ),
    )
    .expect("write the configuration");
    path
}

/// The recorder's `AntiHaltingResumeConfirmed` session events.
fn resume_events(recording: &Path) -> Vec<SessionEvent> {
    let Ok(mut reader) = AhrReader::new(recording) else {
        return Vec::new();
    };
    reader
        .read_all_events()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|event| match event {
            AhrEvent::AgentEvent { payload, .. } => {
                serde_json::from_slice::<SessionEvent>(&payload).ok()
            }
            _ => None,
        })
        .filter(|event| matches!(event, SessionEvent::AntiHaltingResumeConfirmed(_)))
        .collect()
}

/// What a scenario records and expects.
struct Scenario<'a> {
    test: &'a str,
    /// Recorder flags beside `--headless`.
    flags: &'a [&'a str],
    /// The recorded command.
    recorded: Vec<OsString>,
    /// Extra environment for the recorder (and so the agent).
    env: Vec<(&'a str, OsString)>,
    /// The stalled command, as the evidence bundle describes it.
    stalled_command: &'a str,
    /// What the monitor must have logged deciding what is a command.
    monitor_said: &'a [&'a str],
    /// Fail the run on purpose as soon as the stall is concluded — the whole
    /// process tree running — with an [`AbortedMidFlight`] panic.
    abort_mid_flight: bool,
}

/// The panic of a run aborted mid-flight (see [`Scenario::abort_mid_flight`]):
/// every process that carried the test's marker at that moment.
struct AbortedMidFlight {
    marked: Vec<MarkedProcess>,
}

/// Record `scenario` and check the whole path: exactly one `stall.concluded`
/// on the session's queue while the command is stuck — for the stalled
/// command, pointing at the persisted bundle — its retraction once the
/// command ends, and the recovery in the recording.
async fn records_a_live_monitor(fixture: &mut Fixture, scenario: Scenario<'_>) {
    let test = scenario.test;
    let mut log = TestLog::new(test);
    let session_id = format!("ses_{test}");
    let store = prepare_session_database(&fixture.ah_home, &session_id).await;
    let config = write_config(fixture.dir(), &fixture.evidence);
    let recording = fixture.dir().join("recording.ahr");
    let stdout = fixture.dir().join("recorder.stdout");
    let stderr = fixture.dir().join("recorder.stderr");
    let recorder_log = fixture.dir().join("recorder.log");
    let marker = fixture.tree.marker().to_owned();

    let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
    command
        .arg("--config")
        .arg(&config)
        .args(["agent", "record", "--headless", "--session-id", &session_id])
        .args(scenario.flags)
        .arg("--repo")
        .arg(&fixture.work)
        .arg("--out-file")
        .arg(&recording)
        .arg("--")
        .args(&scenario.recorded)
        .current_dir(&fixture.work)
        .env("AH_HOME", &fixture.ah_home)
        .env("AH_TENANT_ID", ORG)
        .env("AH_LOG_FILE", &recorder_log)
        .env("RUST_LOG", "ah_agents=debug,ah_cli=debug,info")
        .env_remove("AH_DAEMON_DB_PATH")
        .env_remove("AH_SESSION_ID")
        .env_remove("AH_TASK_MANAGER_SOCKET")
        .env_remove("AH_CMDTRACE_SOCKET")
        .env_remove("AH_RECORDINGS_DIR")
        .env_remove("AH_NOTIFICATION_QUEUE_UNAVAILABLE")
        // The recorder is given no sandbox-tools directory: it finds the
        // drop-in replacements for the protected system shells itself (as an
        // installed `ah` does) and hands them to the agent, and the shim
        // leaves runnable whatever system tool has no replacement (and traces
        // what it can load into).
        .env_remove("AH_SANDBOX_TOOLS_DIR")
        // The request-capture wrapper the launcher starts the Claude Code
        // stand-ins under is this checkout's, built for this run, not one
        // installed on the host (`build-workspace-bin-llm-api-proxy`).
        .env(
            "AH_LLM_API_PROXY_BIN",
            ah_test_paths::require_workspace_binary("llm-api-proxy"),
        )
        .envs(scenario.env.iter().map(|(key, value)| (key, value)))
        .stdin(Stdio::null())
        .stdout(File::create(&stdout).expect("recorder stdout"))
        .stderr(File::create(&stderr).expect("recorder stderr"));
    // A root of the test's process tree: whatever ends the test (a failed
    // assertion below, a deadline's panic, a termination signal), the
    // recorder and everything below it are torn down.
    let recorder = fixture.tree.spawn(&mut command).expect("spawn ah agent record");
    let tail = |path: &Path| {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        lines[lines.len().saturating_sub(60)..].join("\n")
    };
    let diagnostics = |log: &TestLog| {
        format!(
            "{log}\n--- recorder stderr ({}) ---\n{}\n--- recorder log ({}) ---\n{}",
            stderr.display(),
            tail(&stderr),
            recorder_log.display(),
            tail(&recorder_log)
        )
    };
    let concluded_events = |events: &[NotificationEvent]| -> Vec<NotificationEvent> {
        events
            .iter()
            .filter(|event| event.kind.as_str() == STALL_CONCLUDED && event.supersedes.is_none())
            .cloned()
            .collect()
    };

    // The stall is concluded and published while the command is stuck.
    let deadline = Instant::now() + Duration::from_secs(90);
    let concluded = loop {
        let events = queue_events(&store, &session_id).await;
        if let Some(event) = concluded_events(&events).into_iter().next() {
            break Some(event);
        }
        if Instant::now() >= deadline || recorder.try_wait().ok().flatten().is_some() {
            break None;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    log.line(format!("concluded: {concluded:#?}"));
    let Some(concluded) = concluded else {
        panic!(
            "the recorded session's stalled command reached its queue as stall.concluded: {}",
            diagnostics(&log)
        );
    };
    if scenario.abort_mid_flight {
        let marked = marked_processes(&marker);
        log.line("aborting mid-flight; running:");
        for process in &marked {
            log.line(format!("  {process}"));
        }
        std::panic::panic_any(AbortedMidFlight { marked });
    }
    assert!(!concluded.retracted, "{}", diagnostics(&log));
    let follow_up = concluded.follow_up.clone().unwrap_or_default();
    let argv = shell_words::split(&follow_up).expect("a runnable follow_up");
    assert_eq!(
        &argv[..4],
        ["ah", "agent", "evidence", "show"],
        "{}",
        diagnostics(&log)
    );
    let bundle_path = PathBuf::from(&argv[4]);
    assert!(
        bundle_path.starts_with(&fixture.evidence) && bundle_path.is_file(),
        "the follow_up names the bundle persisted under the configured evidence directory: \
         {follow_up} {}",
        diagnostics(&log)
    );
    let bundle: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&bundle_path).expect("read the bundle"))
            .expect("a JSON bundle");
    // The monitored command is the root of the bundle's process tree (its
    // `command` describes the process the hang was found in, here `sleep`).
    let described = bundle["process_tree"][0]["cmdline"]
        .as_array()
        .map(|words| {
            words.iter().filter_map(serde_json::Value::as_str).collect::<Vec<_>>().join(" ")
        })
        .unwrap_or_default();
    log.line(format!("monitored command: {described}"));
    assert!(
        described.contains(scenario.stalled_command),
        "the stall concluded is the agent's command {:?}, not {described:?}: {}",
        scenario.stalled_command,
        diagnostics(&log)
    );

    // Nothing else the agent runs — its launcher plumbing, its MCP servers —
    // is concluded, though all of it outlives the deadline.
    tokio::time::sleep(Duration::from_secs(4)).await;
    let others = concluded_events(&queue_events(&store, &session_id).await);
    log.line(format!("conclusions after the deadlines: {others:#?}"));
    assert_eq!(
        others.len(),
        1,
        "only the stalled command is concluded (not the agent, its launchers or its servers): {}",
        diagnostics(&log)
    );

    // The agent unblocks its command, which exits 0 and is no longer stalled.
    std::fs::write(&fixture.unblock, b"").expect("unblock the agent");
    let deadline = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(status) = recorder.try_wait().expect("poll the recorder") {
            break Some(status);
        }
        if Instant::now() >= deadline {
            break None;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    log.line(format!("recorder exit: {status:?}"));
    let Some(status) = status else {
        panic!(
            "the recording ends once the agent exits: {}",
            diagnostics(&log)
        );
    };
    assert!(
        status.success(),
        "the recording succeeds: {}",
        diagnostics(&log)
    );

    let events = queue_events(&store, &session_id).await;
    log.line(format!("queue: {events:#?}"));
    assert_eq!(
        events.len(),
        2,
        "the conclusion and its retraction, and nothing the ladder did on the way: {}",
        diagnostics(&log)
    );
    assert!(events[0].retracted, "{}", diagnostics(&log));
    assert_eq!(
        events[1].supersedes,
        Some(events[0].id),
        "{}",
        diagnostics(&log)
    );

    let monitor_log = strip_ansi(&std::fs::read_to_string(&recorder_log).unwrap_or_default());
    assert!(
        monitor_log
            .lines()
            .any(|line| line.contains("a monitored command ended")
                && line.contains("exit_code=Some(0)")),
        "the stalled command's end reached the monitor with its exit code: {}",
        diagnostics(&log)
    );
    for said in scenario.monitor_said {
        assert!(
            monitor_log.contains(said),
            "the monitor logged {said:?}: {}",
            diagnostics(&log)
        );
    }
    let resumed = resume_events(&recording);
    log.line(format!("resume events: {resumed:#?}"));
    assert_eq!(
        resumed.len(),
        1,
        "the stalled command's successful end is recorded as the recovery: {}",
        diagnostics(&log)
    );
}

/// The bash stand-in, recorded with `flags`, its command run by `shell`.
async fn bash_agent(test: &str, flags: &[&str], shell: &str) {
    let mut fixture = Fixture::new(test);
    let agent = write_bash_agent(fixture.dir(), &fixture.unblock, shell);
    records_a_live_monitor(
        &mut fixture,
        Scenario {
            test,
            flags,
            recorded: vec![tool_from_path("bash").into(), agent.into()],
            env: Vec::new(),
            stalled_command: STALLED_SCRIPT,
            monitor_said: &[],
            abort_mid_flight: false,
        },
    )
    .await;
}

/// The Node.js stand-in, recorded directly by the passthrough recorder, its
/// command run by `shell`.
async fn node_agent(test: &str, shell: &str) {
    let mut fixture = Fixture::new(test);
    let agent = write_node_agent(fixture.dir(), &fixture.unblock, shell, None);
    records_a_live_monitor(
        &mut fixture,
        Scenario {
            test,
            flags: &["--passthrough"],
            recorded: vec![agent.into()],
            env: Vec::new(),
            stalled_command: STALLED_SCRIPT,
            monitor_said: &[],
            abort_mid_flight: false,
        },
    )
    .await;
}

/// `/bin/dash` cannot load the shim on this Mac (the kernel runs it with
/// pointer authentication enabled), so it stands in for a system shell on a
/// SIP-enabled Mac, where dyld ignores the shim altogether.
fn dash_cannot_load_the_shim() {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    assert!(
        ah_agents::recorded_image_blocker("/bin/dash").is_some(),
        "/bin/dash is expected to refuse the arm64 shim (pointer authentication)"
    );
}

/// The foreground recorder (`ah agent record --headless`, what the direct
/// launchers run) runs a live monitor for the recorded session — recorded the
/// way `ah claude` is, with the agent's native snapshot hooks available, so the
/// shim is injected for the monitor alone (snapshots never needed it there).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_agent_record_runs_a_live_monitor_for_the_recorded_session() {
    bash_agent(
        "agent_record_live_monitor",
        &["--hooks-available"],
        "\"$BASH\"",
    )
    .await;
}

/// The headless passthrough recorder — the shape the REST executor launches
/// every session as — runs one too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_passthrough_agent_record_runs_a_live_monitor_for_the_recorded_session() {
    bash_agent(
        "passthrough_record_live_monitor",
        &["--passthrough"],
        "\"$BASH\"",
    )
    .await;
}

/// The REST executor's production launch shape: the passthrough recorder
/// around `ah agent start --agent claude --no-record --non-interactive`,
/// which runs the agent through the `sh -c` stdin-prompt wrapper. The stalled
/// command concluded is the agent's `/bin/zsh -c`, not the wrapper or the
/// agent; the MCP servers the agent starts (through `npx`, and through a
/// shell speaking JSON-RPC) and the shells it runs for itself (a hook, a
/// harness shell, a shell-environment snapshot), all idling past the
/// deadline, are never concluded; the command's successful end confirms the
/// recovery.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_executor_launch_shape_monitors_the_agents_commands_only() {
    executor_launch_shape(Fixture::new("executor_launch_shape"), false).await;
}

/// The scenario of [`test_executor_launch_shape_monitors_the_agents_commands_only`],
/// in `fixture`; with `abort_mid_flight`, the agent also leaves a stray behind
/// (see [`write_node_agent`]) and the run is failed on purpose once the stall
/// is concluded (see [`Scenario::abort_mid_flight`]).
async fn executor_launch_shape(mut fixture: Fixture, abort_mid_flight: bool) {
    let node = tool_from_path("node");
    let server = write_mcp_server(fixture.dir(), &node);
    let project = write_npm_project(fixture.dir(), &server);
    let agent = write_node_agent(fixture.dir(), &fixture.unblock, "/bin/zsh", Some(&project));
    for git in [
        &["init", "-q"][..],
        &[
            "-c",
            "user.email=m10@example.invalid",
            "-c",
            "user.name=M10",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ][..],
    ] {
        let status = fixture
            .tree
            .spawn(Command::new("git").args(git).current_dir(&fixture.work))
            .expect("run git")
            .wait()
            .expect("wait for git");
        assert!(status.success(), "git {git:?} failed");
    }
    std::fs::write(fixture.ah_home.join("config.toml"), "").expect("an empty config");
    let work = fixture.work.clone().into_os_string();
    let mut env = vec![
        ("AH_CLAUDE_BINARY", agent.into()),
        (
            "ANTHROPIC_API_KEY",
            "sk-ant-api03-agent-harbor-m10-stand-in".into(),
        ),
        ("HOME", fixture.home.clone().into()),
        ("XDG_CONFIG_HOME", fixture.home.join(".config").into()),
        ("XDG_DATA_HOME", fixture.home.join(".local/share").into()),
        ("XDG_CACHE_HOME", fixture.home.join(".cache").into()),
    ];
    if abort_mid_flight {
        env.push(("AH_TEST_LEAVE_A_STRAY", "1".into()));
    }
    let test = if abort_mid_flight {
        "aborted_executor_launch_shape"
    } else {
        "executor_launch_shape"
    };
    records_a_live_monitor(
        &mut fixture,
        Scenario {
            test,
            flags: &["--passthrough"],
            recorded: vec![
                env!("CARGO_BIN_EXE_ah").into(),
                "agent".into(),
                "start".into(),
                // Unsandboxed, as before SBP-M3 made `local` the default of
                // `ah agent start`: the executor's launch shape without a
                // sandbox request.
                "--no-sandbox".into(),
                "--agent".into(),
                "claude".into(),
                "--no-record".into(),
                "--non-interactive".into(),
                "--working-copy".into(),
                "in-place".into(),
                "--cwd".into(),
                work,
                "--prompt".into(),
                "Fix the failing build.".into(),
            ],
            env,
            stalled_command: "/bin/zsh -c",
            monitor_said: &[
                // The launcher marked what it started as the agent's.
                "an Agent Harbor launcher started the agent",
                // The `sh -c` npm ran the npx-launched server with.
                "a package runner's script starting a package's program",
                // The server the agent launched through a shell.
                "it speaks JSON-RPC on its standard output",
                // The shells the agent runs for itself.
                "it is a hook Agent Harbor installed in the agent",
                "the agent's harness started it",
                "it captures the user's shell environment",
            ],
            abort_mid_flight,
        },
    )
    .await;
}

/// The message of a panic payload that is not an [`AbortedMidFlight`].
fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| payload.downcast_ref::<&str>().map(|message| (*message).to_string()))
        .unwrap_or_else(|| "a non-string panic".to_string())
}

/// A run that fails mid-flight leaves nothing it started running. The REST
/// executor's launch shape is failed on purpose as soon as its stall is
/// concluded — the recorder, `ah agent start`, the stdin-prompt wrapper, the
/// agent, its MCP servers (through `npx` and through a shell), its idling
/// shells and its stalled command all running, and a stray the agent left in
/// a session of its own whose parent has exited, so that neither the
/// recorder's process group nor any parent link leads to it — and once the
/// failure has unwound, no process carrying the test's marker remains, and
/// every process seen at the failure has exited.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_a_run_that_fails_mid_flight_leaves_no_process_behind() {
    let mut log = TestLog::new("failed_run_teardown");
    let fixture = Fixture::new("failed_run_teardown");
    let marker = fixture.tree.marker().to_owned();
    log.line(format!("marker: {marker}"));
    let outcome = tokio::spawn(executor_launch_shape(fixture, true)).await;

    // Whatever the outcome, nothing the run started may be left running.
    let deadline = Instant::now() + Duration::from_secs(5);
    let left = loop {
        let left = marked_processes(&marker);
        if left.is_empty() || Instant::now() >= deadline {
            break left;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    for process in &left {
        log.line(format!("left: {process}"));
    }
    assert!(
        left.is_empty(),
        "no process the failed run started is left running: {left:?}: {log}"
    );

    let payload = match outcome {
        Err(error) if error.is_panic() => error.into_panic(),
        Err(error) => panic!("the run was cancelled, not failed: {error}: {log}"),
        Ok(()) => panic!("the run was not aborted: {log}"),
    };
    let aborted = match payload.downcast::<AbortedMidFlight>() {
        Ok(aborted) => aborted,
        Err(other) => panic!(
            "the run failed before it was aborted mid-flight: {}: {log}",
            panic_message(other.as_ref())
        ),
    };
    for process in &aborted.marked {
        log.line(format!("running at the failure: {process}"));
    }
    let test_process = i32::try_from(std::process::id()).expect("a pid");
    let recorder = aborted
        .marked
        .iter()
        .find(|process| process.ppid == test_process)
        .map(|process| process.pid);
    let pids: Vec<i32> = aborted.marked.iter().map(|process| process.pid).collect();
    let stray = aborted.marked.iter().find(|process| {
        Some(process.pgid) != recorder
            && !pids.contains(&process.ppid)
            && process.ppid != test_process
    });
    let running =
        |what: &str| aborted.marked.iter().filter(|process| process.command.contains(what)).count();
    assert!(
        recorder.is_some()
            && running("agent.js") >= 1
            // The one `npx` runs and the one started through `bash -c 'exec …'`.
            && running("mcp-test-server") >= 2
            && running("sleep 600") >= 1
            && stray.is_some(),
        "the run was failed with its whole tree running — the recorder, the agent, its MCP \
         servers, its commands and a stray outside the recorder's group and parent links: {log}"
    );
    let still_running: Vec<String> = aborted
        .marked
        .iter()
        .filter(|process| !process.has_exited())
        .map(ToString::to_string)
        .collect();
    assert!(
        still_running.is_empty(),
        "every process running at the failure has exited: {still_running:?}: {log}"
    );
}

/// `/bin/bash -c`, spawned the way agents spawn commands
/// (`child_process.spawn`): concluded, and its exit-0 end confirms the
/// recovery.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_system_bash_command_is_monitored_with_its_exit_code() {
    node_agent("system_bash_command", "/bin/bash").await;
}

/// `/bin/zsh -c`, the same way.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_system_zsh_command_is_monitored_with_its_exit_code() {
    node_agent("system_zsh_command", "/bin/zsh").await;
}

/// A shell that does not load the shim, `posix_spawn`ed by its agent: its
/// start comes from the agent's spawn hook and its end, with its exit code,
/// from the agent's `waitpid` hook.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_a_shell_without_the_shim_is_ended_by_its_spawning_parent() {
    dash_cannot_load_the_shim();
    node_agent("unshimmed_shell_spawned", "/bin/dash").await;
}

/// A shell that does not load the shim, started with `fork`+`exec` by its
/// agent (a shell): its start comes from the exec hook in the forked child,
/// and its end, with its exit code, from the agent's `wait` hook — the child
/// is registered when it is forked.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_a_shell_without_the_shim_is_ended_by_its_forking_parent() {
    dash_cannot_load_the_shim();
    bash_agent("unshimmed_shell_forked", &["--passthrough"], "/bin/dash").await;
}

/// A self-relaunching agent — Gemini CLI's shape: the process the recorder
/// started runs a child of its own image (same script, a larger heap), and
/// that child runs the tools. Its commands are monitored, the conclusion is
/// published and the recovery confirmed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_a_self_relaunching_agent_s_commands_are_monitored() {
    let mut fixture = Fixture::new("self_relaunching_agent");
    let agent = write_relaunching_node_agent(fixture.dir(), &fixture.unblock, "/bin/zsh");
    records_a_live_monitor(
        &mut fixture,
        Scenario {
            test: "self_relaunching_agent",
            flags: &["--passthrough"],
            recorded: vec![agent.into()],
            env: Vec::new(),
            stalled_command: STALLED_SCRIPT,
            monitor_said: &[],
            abort_mid_flight: false,
        },
    )
    .await;
}

/// An npm-installed agent wrapping a native binary — Codex from npm's
/// shape: the recorded command is a `#!/usr/bin/env node` wrapper, started
/// as `env` would start it so the shim reaches it (`/usr/bin/env` cannot take
/// it), whose child — the native binary — runs the tools. `flags` picks the
/// recorder. The wrapper records the argument vector it was started with,
/// which must be what an untraced start through `env` gives it (`argv[0]`
/// `node`, the name in its `#!` line, then the script and its arguments).
async fn npm_wrapped_native_agent(test: &str, flags: &[&str]) {
    let mut fixture = Fixture::new(test);
    let agent = write_npm_wrapped_native_agent(fixture.dir(), &fixture.unblock, "/bin/bash");
    let recorded_argv = fixture.dir().join("recorded-argv.json");
    records_a_live_monitor(
        &mut fixture,
        Scenario {
            test,
            flags,
            recorded: vec![agent.clone().into(), "--model".into(), "m1".into()],
            env: vec![("AH_TEST_ARGV_FILE", recorded_argv.clone().into())],
            stalled_command: STALLED_SCRIPT,
            monitor_said: &[],
            abort_mid_flight: false,
        },
    )
    .await;
    // The same script started untraced, through `env`.
    let untraced_argv = fixture.dir().join("untraced-argv.json");
    let status = fixture
        .tree
        .spawn(
            Command::new(&agent)
                .args(["--model", "m1"])
                .env("AH_TEST_ARGV_FILE", &untraced_argv)
                .env("AH_TEST_ARGV_ONLY", "1")
                .env_remove("DYLD_INSERT_LIBRARIES"),
        )
        .expect("run the wrapper untraced")
        .wait()
        .expect("wait for the untraced wrapper");
    assert!(status.success(), "{status:?}");
    let read = |path: &Path| -> Vec<String> {
        serde_json::from_slice(&std::fs::read(path).expect("read an argument vector"))
            .expect("an argument vector")
    };
    let (recorded, untraced) = (read(&recorded_argv), read(&untraced_argv));
    assert_eq!(
        recorded, untraced,
        "the recorder starts the script exactly as env does"
    );
    assert_eq!(
        recorded,
        ["node", agent.to_string_lossy().as_ref(), "--model", "m1"],
        "argv[0] is the name in the #! line"
    );
}

/// [`npm_wrapped_native_agent`] under the passthrough recorder (the REST
/// executor's).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_an_npm_wrapped_native_agent_s_commands_are_monitored() {
    npm_wrapped_native_agent("npm_wrapped_native_agent", &["--passthrough"]).await;
}

/// [`npm_wrapped_native_agent`] under the foreground recorder (the direct
/// launchers').
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_an_env_shebang_agent_is_traced_by_the_foreground_recorder() {
    npm_wrapped_native_agent("env_shebang_foreground", &["--hooks-available"]).await;
}

/// An ACP agent stand-in (Node.js, JSON-RPC over stdio): it answers
/// `initialize` and `session/new`, and on `session/prompt` runs the tool
/// command itself — `{shell} -c 'sleep 600; :'`, as agents that execute their
/// own commands do (not through the client's `terminal/create`) — unblocks it
/// once the test says so, and ends the turn. Any other request gets an empty
/// result.
fn write_acp_agent(dir: &Path, unblock: &Path, shell: &str) -> PathBuf {
    let node = tool_from_path("node");
    let path = dir.join("acp-agent.js");
    std::fs::write(
        &path,
        format!(
            "#!{node}\n\
             const {{ spawn }} = require('child_process');\n\
             const fs = require('fs');\n\
             const UNBLOCK = {unblock};\n\
             {sleep_helpers}\
             const send = (message) => process.stdout.write(JSON.stringify({{ jsonrpc: '2.0', ...message }}) + '\\n');\n\
             require('readline').createInterface({{ input: process.stdin }}).on('line', (line) => {{\n\
             \x20 let message; try {{ message = JSON.parse(line); }} catch {{ return; }}\n\
             \x20 if (message.id === undefined || !message.method) return;\n\
             \x20 if (message.method === 'initialize') {{\n\
             \x20   send({{ id: message.id, result: {{ protocolVersion: (message.params && message.params.protocolVersion) || 1, agentCapabilities: {{ loadSession: false }}, authMethods: [] }} }});\n\
             \x20 }} else if (message.method === 'session/new') {{\n\
             \x20   send({{ id: message.id, result: {{ sessionId: 'acp-stand-in' }} }});\n\
             \x20 }} else if (message.method === 'session/prompt') {{\n\
             \x20   const stalled = spawn({shell}, ['-c', {script}], {{ stdio: 'ignore', env: recordingSleep('stalled') }});\n\
             \x20   const timer = setInterval(() => {{\n\
             \x20     if (!fs.existsSync(UNBLOCK)) return;\n\
             \x20     clearInterval(timer);\n\
             \x20     endRecordedSleep('stalled', () => stalled.kill());\n\
             \x20   }}, 100);\n\
             \x20   stalled.on('exit', () => send({{ id: message.id, result: {{ stopReason: 'end_turn' }} }}));\n\
             \x20 }} else {{\n\
             \x20   send({{ id: message.id, result: {{}} }});\n\
             \x20 }}\n\
             }}).on('close', () => process.exit(0));\n",
            node = node.display(),
            unblock = js(unblock),
            sleep_helpers = node_sleep_pid_helpers(&sleep_pid_shim(unblock)),
            shell = serde_json::to_string(shell).expect("JSON"),
            script = serde_json::to_string(STALLED_SCRIPT).expect("JSON"),
        ),
    )
    .expect("write the ACP stand-in");
    make_executable(&path);
    path
}

/// A task manager on `socket` (the daemon's, or the REST server's
/// task-event socket): Agent Harbor's own recording aggregator.
fn serve_task_manager(socket: &Path, recordings: &Path) -> tokio::task::JoinHandle<()> {
    std::fs::create_dir_all(recordings).expect("recordings dir");
    let mut listener = ah_ipc::IpcListener::bind(socket).expect("bind the task-manager socket");
    let aggregator = ah_server::recorder::RecordingAggregator::new(recordings.to_path_buf());
    tokio::spawn(async move {
        let mut connections = tokio::task::JoinSet::new();
        while let Ok(stream) = listener.accept().await {
            let aggregator = aggregator.clone();
            connections.spawn(async move {
                let _ = aggregator.handle_connection(stream).await;
            });
        }
    })
}

/// An ACP session through `ah acp client`, recorded by the passthrough
/// recorder with a task-manager socket: the client launches the ACP agent
/// (marking it the agent), and the agent's own commands — reported to the
/// client's own command-trace bridge when the client runs one, and relayed
/// from it to the recorder's — are monitored. `direct` is the REST
/// executor's direct task-event socket (the in-process session); without it
/// the client is `ah tui acp-client` with its own bridge. In the direct shape
/// the agent is launched through a shell wrapper (`sh -c 'exec "$0" "$@"'`,
/// as distribution wrappers do), which the launch mark keeps from being taken
/// for a command.
async fn acp_session(test: &str, direct: bool) {
    let mut fixture = Fixture::new(test);
    let agent = write_acp_agent(fixture.dir(), &fixture.unblock, "/bin/zsh");
    let agent_command = if direct {
        format!(
            "/bin/sh -c 'exec \"$0\" \"$@\"' {}",
            shell_words::quote(&agent.to_string_lossy())
        )
    } else {
        agent.to_string_lossy().into_owned()
    };
    let socket = fixture.dir().join("task-manager.sock");
    let task_manager = serve_task_manager(&socket, &fixture.dir().join("recordings"));
    std::fs::write(fixture.ah_home.join("config.toml"), "").expect("an empty config");
    let socket_flag = socket.to_string_lossy().into_owned();
    let mut env = vec![
        ("HOME", fixture.home.clone().into()),
        ("XDG_CONFIG_HOME", fixture.home.join(".config").into()),
        ("XDG_DATA_HOME", fixture.home.join(".local/share").into()),
        ("XDG_CACHE_HOME", fixture.home.join(".cache").into()),
        ("AH_ACP_CLIENT_TEST_WATCHDOG_MS", "120000".into()),
    ];
    if direct {
        env.push(("AH_TASK_MANAGER_DIRECT_SOCKET", "1".into()));
    }
    let work = fixture.work.clone().into_os_string();
    records_a_live_monitor(
        &mut fixture,
        Scenario {
            test,
            flags: &["--passthrough", "--task-manager-socket", &socket_flag],
            recorded: vec![
                env!("CARGO_BIN_EXE_ah").into(),
                "acp".into(),
                "client".into(),
                "--no-record".into(),
                "--no-sandbox".into(),
                "--non-interactive".into(),
                "--working-copy".into(),
                "in-place".into(),
                "--cwd".into(),
                work,
                "--prompt".into(),
                "Fix the failing build.".into(),
                "--acp-agent-cmd".into(),
                agent_command.into(),
            ],
            env,
            stalled_command: "/bin/zsh -c",
            monitor_said: &["an Agent Harbor launcher started the agent"],
            abort_mid_flight: false,
        },
    )
    .await;
    task_manager.abort();
}

/// [`acp_session`] through `ah tui acp-client` and its own bridge, relayed to
/// the recorder's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_an_acp_agent_s_commands_are_monitored_through_the_acp_client() {
    acp_session("acp_client_bridge", false).await;
}

/// [`acp_session`] in the REST executor's shape (the direct task-event
/// socket: the in-process ACP session).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_an_acp_agent_s_commands_are_monitored_in_the_rest_shape() {
    acp_session("acp_rest_direct", true).await;
}

/// An agent the user starts through `npx` (`npx @google/gemini-cli`'s
/// shape): the recorded command is `npx --no-install agent-cli`, which runs
/// the package's bin — the Node.js stand-in agent — through a package script
/// (`sh -c agent-cli`). The package script is launch plumbing, not an
/// internal shell, so the agent's own `/bin/zsh -c` command is concluded and
/// its exit-0 end confirmed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_an_agent_started_through_npx_is_monitored() {
    let mut fixture = Fixture::new("npx_launched_agent");
    let agent = write_node_agent(fixture.dir(), &fixture.unblock, "/bin/zsh", None);
    let bin = fixture.work.join("node_modules/.bin");
    std::fs::create_dir_all(&bin).expect("create the npm project");
    std::fs::write(
        fixture.work.join("package.json"),
        r#"{ "name": "agent-host", "version": "1.0.0", "private": true }"#,
    )
    .expect("write package.json");
    std::os::unix::fs::symlink(&agent, bin.join("agent-cli")).expect("link the bin");
    let npm_cache = fixture.dir().join("npm-cache");
    records_a_live_monitor(
        &mut fixture,
        Scenario {
            test: "npx_launched_agent",
            flags: &["--passthrough"],
            recorded: vec![
                tool_from_path("npx").into(),
                "--no-install".into(),
                "agent-cli".into(),
            ],
            env: vec![
                ("npm_config_cache", npm_cache.into()),
                ("npm_config_update_notifier", "false".into()),
                ("npm_config_offline", "true".into()),
            ],
            stalled_command: "/bin/zsh -c",
            monitor_said: &["a package runner's script starting a package's program"],
            abort_mid_flight: false,
        },
    )
    .await;
}

// ---------------------------------------------------------------------------
// Agent Notification Channel M11: `[anti_halting.process_timeouts]` — a stalled
// command's backoff reminders on a real `ah agent notifications` stream.
// ---------------------------------------------------------------------------

/// The read side of a real `ah agent notifications` process, a root of the test's
/// process tree: every line it prints, as it prints it.
struct MonitorStream {
    lines: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    reader: Option<std::thread::JoinHandle<()>>,
}

impl MonitorStream {
    fn spawn(tree: &mut ProcessTree, ah_home: &Path, session_id: &str) -> Self {
        let child = tree
            .spawn(
                Command::new(env!("CARGO_BIN_EXE_ah"))
                    .args(["agent", "monitor", "--session", session_id, "--database"])
                    .arg(ah_home.join("daemon.sqlite"))
                    .env("AH_HOME", ah_home)
                    .env("AH_TENANT_ID", ORG)
                    .env_remove("AH_SESSION_ID")
                    .env_remove("AH_DAEMON_DB_PATH")
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null()),
            )
            .expect("spawn ah agent notifications");
        let stdout = child.stdout.take().expect("the monitor's stdout");
        let lines = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = std::sync::Arc::clone(&lines);
        let reader = std::thread::spawn(move || {
            use std::io::BufRead as _;
            for line in std::io::BufReader::new(stdout).lines().map_while(Result::ok) {
                sink.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(line);
            }
        });
        Self {
            lines,
            reader: Some(reader),
        }
    }

    fn events(&self) -> Vec<serde_json::Value> {
        self.lines
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    }

    /// The events once at least `count` have been printed, or what was
    /// printed by `within`.
    async fn wait_for(&self, count: usize, within: Duration) -> Vec<serde_json::Value> {
        let deadline = Instant::now() + within;
        loop {
            let events = self.events();
            if events.len() >= count || Instant::now() >= deadline {
                return events;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Everything printed, once the stream has ended (its process exited on
    /// its own, or the tree's teardown ended it).
    fn finish(mut self) -> Vec<serde_json::Value> {
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        self.events()
    }
}

/// When an event was appended, from its `ts`.
fn appended_at(event: &serde_json::Value) -> chrono::DateTime<chrono::Utc> {
    event["ts"]
        .as_str()
        .and_then(|ts| chrono::DateTime::parse_from_rfc3339(ts).ok())
        .map(|ts| ts.with_timezone(&chrono::Utc))
        .unwrap_or_else(|| panic!("an event with a timestamp: {event}"))
}

/// A real `ah agent record` session, configured with
/// `[anti_halting.process_timeouts] mode = "monitor"`, `initial_timeout =
/// "1s"`, `backoff_multiplier = 2.0`, `max_notification_interval = "4s"`:
/// the stand-in agent's command stalls, and a real `ah agent notifications`
/// streaming the session prints the conclusion and then, while the command
/// stays stuck, reminders due 1 s, 3 s and 7 s after it (intervals of 1 s,
/// 2 s, then 4 s — capped) — each a fresh `process.timeout` line superseding
/// the previous one and stating the next interval. A second `ah agent
/// monitor` attaching then prints only the latest standing reminder. When the
/// agent kills the command (`SIGKILL`), the live stream gets the retraction
/// of that reminder and no reminder follows.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_a_stalled_commands_reminders_back_off_on_a_live_monitor_until_it_is_killed() {
    let test = "process_timeout_backoff_reminders";
    let mut fixture = Fixture::new(test);
    let mut log = TestLog::new(test);
    let session_id = format!("ses_{test}");
    let store = prepare_session_database(&fixture.ah_home, &session_id).await;

    // A command whose stall is concluded at about 1 s, re-diagnosed quickly
    // (to L1) for each reminder.
    let config = fixture.dir().join("config.toml");
    std::fs::write(
        &config,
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
             mode = \"monitor\"\n\
             initial_timeout = \"1s\"\n\
             backoff_multiplier = 2.0\n\
             max_notification_interval = \"4s\"\n",
            fixture.evidence.display()
        ),
    )
    .expect("write the configuration");
    // The stand-in agent: one stalled command; once unblocked it kills it
    // (SIGKILL — no exit code reaches anyone) and then its orphaned `sleep`,
    // by the PID that `sleep` recorded (see `sleep_pid_shim`).
    let agent = fixture.dir().join("agent.sh");
    let shim = sleep_pid_shim(&fixture.unblock);
    let pid_file = shim.join("stalled.pid");
    std::fs::write(
        &agent,
        format!(
            "set -u\n\
             PATH={shim}:\"$PATH\" {var}={pid} \"$BASH\" -c '{STALLED_SCRIPT}' &\n\
             stuck=$!\n\
             for _ in $(seq 1 1800); do [ -e '{unblock}' ] && break; sleep 0.1; done\n\
             for _ in $(seq 1 100); do [ -s {pid} ] && break; sleep 0.1; done\n\
             child=$(cat {pid} 2>/dev/null)\n\
             kill -KILL \"$stuck\"\n\
             wait \"$stuck\"\n\
             [ -n \"$child\" ] && kill \"$child\"\n\
             echo agent-done\n",
            shim = sh_quote(&shim),
            var = SLEEP_PID_FILE_VAR,
            pid = sh_quote(&pid_file),
            unblock = fixture.unblock.display()
        ),
    )
    .expect("write the stand-in agent");

    let live = MonitorStream::spawn(&mut fixture.tree, &fixture.ah_home, &session_id);
    let stderr = fixture.dir().join("recorder.stderr");
    let recorder_log = fixture.dir().join("recorder.log");
    let recorder = fixture
        .tree
        .spawn(
            Command::new(env!("CARGO_BIN_EXE_ah"))
                .arg("--config")
                .arg(&config)
                .args([
                    "agent",
                    "record",
                    "--headless",
                    "--passthrough",
                    "--session-id",
                    &session_id,
                ])
                .arg("--repo")
                .arg(&fixture.work)
                .arg("--out-file")
                .arg(fixture.dir().join("recording.ahr"))
                .arg("--")
                .arg(tool_from_path("bash"))
                .arg(&agent)
                .current_dir(&fixture.work)
                .env("AH_HOME", &fixture.ah_home)
                .env("AH_TENANT_ID", ORG)
                .env("AH_LOG_FILE", &recorder_log)
                .env(
                    "RUST_LOG",
                    "ah_agents=debug,ah_cli=debug,ah_command_trace_server=info,info",
                )
                .env_remove("AH_DAEMON_DB_PATH")
                .env_remove("AH_SESSION_ID")
                .env_remove("AH_TASK_MANAGER_SOCKET")
                .env_remove("AH_CMDTRACE_SOCKET")
                .env_remove("AH_RECORDINGS_DIR")
                .env_remove("AH_NOTIFICATION_QUEUE_UNAVAILABLE")
                .env_remove("AH_SANDBOX_TOOLS_DIR")
                .env_remove("AH_ANTI_HALTING_PROCESS_TIMEOUTS_MODE")
                .env_remove("AH_ANTI_HALTING_PROCESS_TIMEOUTS_INITIAL_TIMEOUT")
                .env_remove("AH_ANTI_HALTING_PROCESS_TIMEOUTS_BACKOFF_MULTIPLIER")
                .env_remove("AH_ANTI_HALTING_PROCESS_TIMEOUTS_MAX_NOTIFICATION_INTERVAL")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(File::create(&stderr).expect("recorder stderr")),
        )
        .expect("spawn ah agent record");
    let diagnostics = |log: &TestLog| {
        let tail = |path: &Path| {
            let text = strip_ansi(&std::fs::read_to_string(path).unwrap_or_default());
            let lines: Vec<&str> = text.lines().collect();
            lines[lines.len().saturating_sub(60)..].join("\n")
        };
        format!(
            "{log}\n--- recorder stderr ---\n{}\n--- recorder log ({}) ---\n{}",
            tail(&stderr),
            recorder_log.display(),
            tail(&recorder_log)
        )
    };

    // The conclusion, then three reminders, on the live stream.
    let streamed = live.wait_for(4, Duration::from_secs(90)).await;
    log.line(format!("live stream before the kill: {streamed:#?}"));
    assert!(
        streamed.len() >= 4 && recorder.try_wait().ok().flatten().is_none(),
        "the conclusion and three reminders are streamed while the command is stuck: {}",
        diagnostics(&log)
    );
    assert_eq!(
        streamed[0]["kind"],
        STALL_CONCLUDED,
        "{}",
        diagnostics(&log)
    );
    assert!(
        streamed[0].get("supersedes").is_none(),
        "{}",
        diagnostics(&log)
    );
    // Reminder k is due `Δt_0 + … + Δt_(k-1)` after the conclusion (1 s,
    // 3 s, 7 s): the schedule is anchored at the conclusion, so a reminder
    // whose re-diagnosis took a while does not push the next one back.
    let concluded_at = appended_at(&streamed[0]);
    for (number, (due, next)) in [(1, "2s"), (3, "4s"), (7, "4s")].into_iter().enumerate() {
        let reminder = &streamed[number + 1];
        let previous = &streamed[number];
        assert_eq!(reminder["kind"], "process.timeout", "{}", diagnostics(&log));
        assert_eq!(
            reminder["supersedes"],
            previous["id"],
            "reminder {} replaces the line before it: {}",
            number + 1,
            diagnostics(&log)
        );
        assert_eq!(reminder["retracted"], false, "{}", diagnostics(&log));
        let summary = reminder["summary"].as_str().unwrap_or_default();
        assert!(
            summary.contains(&format!("reminder {},", number + 1))
                && summary.contains(&format!("the next in {next} ")),
            "{summary}: {}",
            diagnostics(&log)
        );
        assert!(
            reminder["follow_up"]
                .as_str()
                .is_some_and(|follow_up| follow_up.starts_with("ah agent evidence show ")),
            "{}",
            diagnostics(&log)
        );
        let after = appended_at(reminder) - concluded_at;
        log.line(format!(
            "reminder {}: {after:?} after the conclusion, {:?} after the line before",
            number + 1,
            appended_at(reminder) - appended_at(previous)
        ));
        assert!(
            after >= chrono::Duration::milliseconds(due * 1000 - 250),
            "reminder {} is not sent before it is due, {due}s after the conclusion ({after:?}): {}",
            number + 1,
            diagnostics(&log)
        );
    }
    let latest = streamed[3].clone();

    // A reader attaching now is handed only the latest standing entry. (Its
    // own tree: the recorder's root is borrowed from the fixture's.)
    let mut late_tree = ProcessTree::new("process_timeout_late_reader");
    let late = MonitorStream::spawn(&mut late_tree, &fixture.ah_home, &session_id);
    let late_events = late.wait_for(1, Duration::from_secs(10)).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let late_events = if late.events().len() > late_events.len() {
        late.events()
    } else {
        late_events
    };
    log.line(format!("late reader: {late_events:#?}"));
    assert!(
        !late_events.is_empty()
            && late_events.iter().all(|event| event["kind"] == "process.timeout")
            && late_events[0]["id"].as_u64() >= latest["id"].as_u64(),
        "a late reader sees only the latest reminder, never the conclusion or the replaced \
         reminders: {}",
        diagnostics(&log)
    );

    // The agent kills the command: its standing reminder is retracted, and
    // no reminder follows.
    std::fs::write(&fixture.unblock, b"").expect("unblock the agent");
    let deadline = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(status) = recorder.try_wait().expect("poll the recorder") {
            break Some(status);
        }
        if Instant::now() >= deadline {
            break None;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    log.line(format!("recorder exit: {status:?}"));
    assert!(
        status.is_some_and(|status| status.success()),
        "the recording ends once the agent exits: {}",
        diagnostics(&log)
    );
    // Longer than the next reminder's interval: none arrives.
    tokio::time::sleep(Duration::from_secs(5)).await;
    sqlx::query("UPDATE sessions SET status = 'completed' WHERE id = ?")
        .bind(&session_id)
        .execute(store.pool())
        .await
        .expect("end the session");
    tokio::time::sleep(Duration::from_secs(2)).await;
    drop(late_tree);
    drop(late.finish());
    drop(fixture.tree.teardown());
    let streamed = live.finish();
    log.line(format!("whole live stream: {streamed:#?}"));
    let standing = streamed
        .iter()
        .rev()
        .find(|event| {
            event["kind"] == "process.timeout"
                && event.get("supersedes").is_some()
                && event["source"] != ah_notification_routing::RETRACTION_SOURCE
        })
        .cloned()
        .unwrap_or_else(|| panic!("a reminder stood: {}", diagnostics(&log)));
    let last = streamed.last().cloned().unwrap_or_default();
    assert_eq!(
        last["supersedes"],
        standing["id"],
        "the kill retracts the standing reminder, and is the stream's last line: {}",
        diagnostics(&log)
    );
    assert_eq!(
        last["source"],
        ah_notification_routing::RETRACTION_SOURCE,
        "{}",
        diagnostics(&log)
    );
    let queue = queue_events(&store, &session_id).await;
    log.line(format!("queue at the end: {queue:#?}"));
    assert_eq!(
        queue.len(),
        2,
        "a late reader now gets the withdrawn reminder and its retraction only: {}",
        diagnostics(&log)
    );
    assert!(queue[0].retracted && queue[0].kind.as_str() == "process.timeout");
    let monitor_log = strip_ansi(&std::fs::read_to_string(&recorder_log).unwrap_or_default());
    assert!(
        monitor_log
            .lines()
            .any(|line| line.contains("a monitored command ended")
                && line.contains("signal=Some(9)")),
        "the kill reached the monitor as a signalled end: {}",
        diagnostics(&log)
    );
}

// ---------------------------------------------------------------------------
// Agent Notification Channel M12: the agent **loop detector** on a real
// `ah agent notifications` stream — one line for a standing loop, retracted when
// the agent does something else.
// ---------------------------------------------------------------------------

/// A real `ah agent record` session whose stand-in agent runs the **same
/// command twice** and then, once the test unblocks it, something else.
///
/// Everything is the production path: the recorder injects the shim, the shim
/// reports each command the agent spawns, the session's behavioural detectors
/// (`AntiHaltingMonitor`'s `LoopDetector`, fed by `LiveCommands`) conclude a
/// `command_loop`, and the class-1 producer publishes it onto the session's
/// queue — which a real `ah agent notifications` process is streaming.
///
/// What it pins:
///
/// * **exactly one line** for the standing loop, however many sampling
///   intervals see it (here: several seconds' worth at 100 ms);
/// * the line's summary names the closed-vocabulary pattern and the count
///   and quotes **none** of the command the agent ran;
/// * the loop is concluded at the threshold `[anti_halting.loop_detector]
///   command_repeat_threshold` sets — two here, where the built-in default
///   is three, so the table is proven honoured rather than coincidentally
///   agreeing;
/// * running a **different** command retracts it, on the same live stream.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_a_loop_the_agent_falls_into_reaches_a_live_monitor_once_and_is_retracted() {
    let test = "loop_detector_live_monitor";
    let mut fixture = Fixture::new(test);
    let mut log = TestLog::new(test);
    let session_id = format!("ses_{test}");
    let store = prepare_session_database(&fixture.ah_home, &session_id).await;

    // No command in this session may be concluded by the hang ladder: the
    // only thing that can publish is the loop detector.
    let config = fixture.dir().join("config.toml");
    std::fs::write(
        &config,
        format!(
            "[anti_halting.timeouts]\n\
             base_timeout = \"10m\"\n\
             max_extended_timeout = \"10m\"\n\
             extension_increment = \"10m\"\n\
             sample_interval = \"100ms\"\n\
             min_runtime_before_stuck_check = \"10m\"\n\
             \n\
             [anti_halting.diagnostics]\n\
             artifacts_dir = \"{}\"\n\
             \n\
             [anti_halting.loop_detector]\n\
             enabled = true\n\
             window_size = 20\n\
             command_repeat_threshold = 2\n\
             min_diff_percent = 5\n\
             \n\
             [anti_halting.thinking_stall]\n\
             enabled = false\n",
            fixture.evidence.display()
        ),
    )
    .expect("write the configuration");

    // The stand-in agent: the same command twice — long enough for the shim
    // to report each as a command and for the monitor to see it — then a
    // wait, then a different command, then done.
    let agent = fixture.dir().join("agent.sh");
    std::fs::write(
        &agent,
        format!(
            "set -u\n\
             \"$BASH\" -c 'sleep 1; exit 1' || true\n\
             \"$BASH\" -c 'sleep 1; exit 1' || true\n\
             for _ in $(seq 1 1800); do [ -e '{unblock}' ] && break; sleep 0.1; done\n\
             \"$BASH\" -c 'sleep 1; echo moved-on'\n\
             echo agent-done\n",
            unblock = fixture.unblock.display()
        ),
    )
    .expect("write the stand-in agent");

    let live = MonitorStream::spawn(&mut fixture.tree, &fixture.ah_home, &session_id);
    let stderr = fixture.dir().join("recorder.stderr");
    let recorder_log = fixture.dir().join("recorder.log");
    let recorder = fixture
        .tree
        .spawn(
            Command::new(env!("CARGO_BIN_EXE_ah"))
                .arg("--config")
                .arg(&config)
                .args([
                    "agent",
                    "record",
                    "--headless",
                    "--passthrough",
                    "--session-id",
                    &session_id,
                ])
                .arg("--repo")
                .arg(&fixture.work)
                .arg("--out-file")
                .arg(fixture.dir().join("recording.ahr"))
                .arg("--")
                .arg(tool_from_path("bash"))
                .arg(&agent)
                .current_dir(&fixture.work)
                .env("AH_HOME", &fixture.ah_home)
                .env("AH_TENANT_ID", ORG)
                .env("AH_LOG_FILE", &recorder_log)
                .env("RUST_LOG", "ah_agents=debug,ah_cli=debug,info")
                .env_remove("AH_DAEMON_DB_PATH")
                .env_remove("AH_SESSION_ID")
                .env_remove("AH_TASK_MANAGER_SOCKET")
                .env_remove("AH_CMDTRACE_SOCKET")
                .env_remove("AH_RECORDINGS_DIR")
                .env_remove("AH_NOTIFICATION_QUEUE_UNAVAILABLE")
                .env_remove("AH_SANDBOX_TOOLS_DIR")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(File::create(&stderr).expect("recorder stderr")),
        )
        .expect("spawn ah agent record");
    let diagnostics = |log: &TestLog| {
        let tail = |path: &Path| {
            let text = strip_ansi(&std::fs::read_to_string(path).unwrap_or_default());
            let lines: Vec<&str> = text.lines().collect();
            lines[lines.len().saturating_sub(60)..].join("\n")
        };
        format!(
            "{log}\n--- recorder stderr ---\n{}\n--- recorder log ({}) ---\n{}",
            tail(&stderr),
            recorder_log.display(),
            tail(&recorder_log)
        )
    };

    // The loop reaches the live stream.
    let streamed = live.wait_for(1, Duration::from_secs(90)).await;
    log.line(format!("live stream at the loop: {streamed:#?}"));
    assert_eq!(streamed.len(), 1, "{}", diagnostics(&log));
    let detected = streamed[0].clone();
    assert_eq!(detected["kind"], "loop.detected", "{}", diagnostics(&log));
    assert_eq!(detected["trust"], "substrate", "{}", diagnostics(&log));
    let summary = detected["summary"].as_str().unwrap_or_default();
    assert!(
        summary.contains("command_loop") && summary.contains("2 times"),
        "the summary names the pattern and the count ({summary}): {}",
        diagnostics(&log)
    );
    assert!(
        !summary.contains("sleep 1") && !summary.contains("exit 1"),
        "and never the command the agent ran ({summary}): {}",
        diagnostics(&log)
    );

    // Several seconds of sampling later it is still exactly one line: a
    // standing condition is not re-reported every tick.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let streamed = live.events();
    log.line(format!("live stream after three seconds: {streamed:#?}"));
    assert_eq!(
        streamed.len(),
        1,
        "the standing loop is one line, not one per sampling interval: {}",
        diagnostics(&log)
    );

    // The agent runs something else: the loop stops and its line is
    // retracted on the same stream.
    std::fs::write(&fixture.unblock, b"").expect("unblock the agent");
    let streamed = live.wait_for(2, Duration::from_secs(60)).await;
    log.line(format!(
        "live stream after the agent moved on: {streamed:#?}"
    ));
    assert!(streamed.len() >= 2, "{}", diagnostics(&log));
    let retraction = streamed[1].clone();
    assert_eq!(
        retraction["supersedes"],
        detected["id"],
        "the retraction names the line it withdraws: {}",
        diagnostics(&log)
    );
    assert_eq!(
        retraction["source"],
        ah_notification_routing::RETRACTION_SOURCE,
        "{}",
        diagnostics(&log)
    );

    let deadline = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(status) = recorder.try_wait().expect("poll the recorder") {
            break Some(status);
        }
        if Instant::now() >= deadline {
            break None;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    log.line(format!("recorder exit: {status:?}"));
    assert!(
        status.is_some_and(|status| status.success()),
        "the recording ends once the agent exits: {}",
        diagnostics(&log)
    );

    let queue = queue_events(&store, &session_id).await;
    log.line(format!("queue at the end: {queue:#?}"));
    assert_eq!(
        queue.len(),
        2,
        "the conclusion and its retraction, and nothing else: {}",
        diagnostics(&log)
    );
    assert!(
        queue[0].retracted && queue[0].kind.as_str() == "loop.detected",
        "{}",
        diagnostics(&log)
    );
    drop(fixture.tree.teardown());
    drop(live.finish());
}

// ---------------------------------------------------------------------------
// The live monitor reads arbitrary UTF-8 — what the agent's commands print,
// the commands themselves — and must never panic on it: the release profile
// is `panic = "abort"`, so a panic anywhere on this path ends `ah` and the
// agent with it (an interactive `ai --ah-lite claude` session did, on an em
// dash, 2026-10-31; `specs/Agent-Anti-Halting.md` § "Safety Invariants" 1).
// ---------------------------------------------------------------------------

/// Multi-byte characters of every width: an em dash (3 bytes), a CJK
/// ideograph (3), an emoji (4), and a letter with a combining acute accent
/// (1 + 2, two `char`s).
const MULTI_BYTE: [&str; 4] = ["—", "中", "😀", "e\u{301}"];

/// The line the agent's command was printing when the output guard's
/// analysis sliced it at byte 10, inside its em dash, and aborted the session.
const EM_DASH_LINE: &str =
    "> issuer — under `services.isonim-web.*`. The two can run on one machine and";

/// How a recording that ran to the agent's exit went.
struct RecordedToTheEnd {
    status: Option<std::process::ExitStatus>,
    /// Whether the agent ran to its last line (`: > "$AGENT_DONE"`): the
    /// passthrough recorder does not copy the agent's output to its own.
    agent_done: bool,
    stderr: String,
    log: String,
}

impl RecordedToTheEnd {
    /// The recorder's output, for an assertion message.
    fn diagnostics(&self, log: &TestLog) -> String {
        let tail = |text: &str| {
            let lines: Vec<&str> = text.lines().collect();
            lines[lines.len().saturating_sub(60)..].join("\n")
        };
        format!(
            "{log}\n--- recorder exit: {:?} ---\n--- recorder stderr ---\n{}\n--- recorder log ---\n{}",
            self.status,
            tail(&self.stderr),
            tail(&self.log)
        )
    }

    /// The session survived its agent: the recording ended with the agent
    /// (which reached its last line), successfully, and nothing on the way
    /// panicked. A caught panic counts too: containment
    /// (`run_output_guard`) only exists where panics unwind, and a shipped
    /// build would have aborted at it.
    fn assert_the_session_survived(&self, log: &TestLog) {
        assert!(
            self.status.is_some_and(|status| status.success()),
            "the recording ends with the agent, successfully: {}",
            self.diagnostics(log)
        );
        assert!(
            self.agent_done,
            "the agent ran to its end: {}",
            self.diagnostics(log)
        );
        for (name, text) in [("stderr", &self.stderr), ("log", &self.log)] {
            assert!(
                !text.contains("panicked") && !text.contains("is not a char boundary"),
                "nothing panicked (recorder {name}): {}",
                self.diagnostics(log)
            );
        }
    }
}

/// Record `agent` (a bash script) with `config` and wait for the recording
/// to end, which it does when the agent exits.
async fn record_to_the_end(
    fixture: &mut Fixture,
    session_id: &str,
    config: &Path,
    agent: &Path,
) -> RecordedToTheEnd {
    let stdout = fixture.dir().join("recorder.stdout");
    let stderr = fixture.dir().join("recorder.stderr");
    let recorder_log = fixture.dir().join("recorder.log");
    let agent_done = fixture.dir().join("agent-done");
    let recorder = fixture
        .tree
        .spawn(
            Command::new(env!("CARGO_BIN_EXE_ah"))
                .arg("--config")
                .arg(config)
                .args([
                    "agent",
                    "record",
                    "--headless",
                    "--passthrough",
                    "--session-id",
                    session_id,
                ])
                .arg("--repo")
                .arg(&fixture.work)
                .arg("--out-file")
                .arg(fixture.dir().join("recording.ahr"))
                .arg("--")
                .arg(tool_from_path("bash"))
                .arg(agent)
                .current_dir(&fixture.work)
                .env("AH_HOME", &fixture.ah_home)
                .env("AH_TENANT_ID", ORG)
                .env("AH_LOG_FILE", &recorder_log)
                .env("RUST_LOG", "ah_agents=debug,ah_cli=debug,info")
                .env_remove("AH_DAEMON_DB_PATH")
                .env_remove("AH_SESSION_ID")
                .env_remove("AH_TASK_MANAGER_SOCKET")
                .env_remove("AH_CMDTRACE_SOCKET")
                .env_remove("AH_RECORDINGS_DIR")
                .env_remove("AH_NOTIFICATION_QUEUE_UNAVAILABLE")
                .env("AGENT_DONE", &agent_done)
                .env_remove("AH_SANDBOX_TOOLS_DIR")
                .stdin(Stdio::null())
                .stdout(File::create(&stdout).expect("recorder stdout"))
                .stderr(File::create(&stderr).expect("recorder stderr")),
        )
        .expect("spawn ah agent record");
    let deadline = Instant::now() + Duration::from_secs(90);
    let status = loop {
        if let Some(status) = recorder.try_wait().expect("poll the recorder") {
            break Some(status);
        }
        if Instant::now() >= deadline {
            break None;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let read = |path: &Path| strip_ansi(&std::fs::read_to_string(path).unwrap_or_default());
    RecordedToTheEnd {
        status,
        agent_done: agent_done.exists(),
        stderr: read(&stderr),
        log: read(&recorder_log),
    }
}

/// A configuration under which no command is concluded stalled (whatever
/// the test is about, it is not the hang ladder), with `extra` appended.
fn write_quiet_config(fixture: &Fixture, extra: &str) -> PathBuf {
    let config = fixture.dir().join("config.toml");
    std::fs::write(
        &config,
        format!(
            "[anti_halting.timeouts]\n\
             base_timeout = \"10m\"\n\
             max_extended_timeout = \"10m\"\n\
             extension_increment = \"10m\"\n\
             sample_interval = \"100ms\"\n\
             min_runtime_before_stuck_check = \"10m\"\n\
             \n\
             [anti_halting.diagnostics]\n\
             artifacts_dir = \"{}\"\n\
             \n\
             [anti_halting.thinking_stall]\n\
             enabled = false\n\
             {extra}",
            fixture.evidence.display()
        ),
    )
    .expect("write the configuration");
    config
}

/// The 2026-10-31 abort, reproduced through the production path: the agent's
/// command prints the line that aborted the session, and lines that put a
/// multi-byte character of every width at every offset around the
/// ten-character timestamp prefix the guard's log detection inspects (with
/// and without a date before it). The shim reports the output to the
/// recorder's bridge, the command's monitor feeds it to its output guard,
/// and the command's end runs the guard's content analysis over it — where
/// `is_log_line` sliced `&trimmed[..10]`.
///
/// The session must survive with no panic at all, caught or not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_multi_byte_command_output_does_not_end_the_session() {
    let test = "multi_byte_command_output";
    let mut fixture = Fixture::new(test);
    let log = TestLog::new(test);
    let session_id = format!("ses_{test}");
    let _store = prepare_session_database(&fixture.ah_home, &session_id).await;
    // Every line printed is in the guard's head, which is what it analyses.
    let config = write_quiet_config(
        &fixture,
        "\n[anti_halting.output_guard]\npreview_head_lines = 500\n",
    );

    let mut lines = vec![EM_DASH_LINE.to_owned()];
    for ch in MULTI_BYTE {
        for offset in 0..=14 {
            lines.push(format!("{}{ch}{}", "x".repeat(offset), "y".repeat(16)));
            lines.push(format!(
                "2024-01-{}{ch}{}",
                "1".repeat(offset),
                "z".repeat(4)
            ));
        }
    }
    let output = fixture.dir().join("output.txt");
    std::fs::write(&output, format!("{}\n", lines.join("\n"))).expect("write the output");
    // `cat` writes the lines with `write(2)` through libc, which is what the
    // shim reports (a shell builtin such as `printf` writes from inside libc
    // and is not seen), and joins the command's tree, so its output is the
    // command's; the `sleep` lets the shim report the command first.
    let agent = fixture.dir().join("agent.sh");
    std::fs::write(
        &agent,
        format!(
            "set -u\n\
             \"$BASH\" -c 'sleep 1; cat \"$0\"' '{output}'\n\
             : > \"$AGENT_DONE\"\n",
            output = output.display()
        ),
    )
    .expect("write the stand-in agent");

    let recorded = record_to_the_end(&mut fixture, &session_id, &config, &agent).await;
    recorded.assert_the_session_survived(&log);
    // The command was monitored to its end, which is where the analysis runs.
    assert!(
        recorded
            .log
            .lines()
            .any(|line| line.contains("a monitored command ended")
                && line.contains("exit_code=Some(0)")),
        "the printing command's end reached its monitor: {}",
        recorded.diagnostics(&log)
    );
    drop(fixture.tree.teardown());
}

/// A loop over a command quoting multi-byte text — the agent searching for
/// an em dash, say — through the production path: the session's loop
/// detector concludes a `command_loop`, and the monitor builds the loop's
/// feedback, whose display text cuts the command after 47 characters (where
/// `ah-loop-detector` used to slice `&command[..47]`).
///
/// The loop is published, and the session survives with no panic.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_a_loop_over_a_multi_byte_command_does_not_end_the_session() {
    let test = "multi_byte_command_loop";
    let mut fixture = Fixture::new(test);
    let mut log = TestLog::new(test);
    let session_id = format!("ses_{test}");
    let store = prepare_session_database(&fixture.ah_home, &session_id).await;
    let config = write_quiet_config(
        &fixture,
        "\n[anti_halting.loop_detector]\n\
         enabled = true\n\
         window_size = 20\n\
         command_repeat_threshold = 2\n\
         min_diff_percent = 5\n",
    );

    // The monitor describes the command by its argv: `bash -c '<script>'`
    // (argv[0] set with `exec -a`), so the script's em dashes start at byte
    // 27 and the feedback's cut after 47 bytes lands inside one.
    let script = format!("sleep 1; exit 1 # {}", "—".repeat(20));
    let described = format!("bash -c '{script}'");
    assert!(
        !described.is_char_boundary(47),
        "the test's command straddles byte 47: {described}"
    );
    let agent = fixture.dir().join("agent.sh");
    std::fs::write(
        &agent,
        format!(
            "set -u\n\
             (exec -a bash \"$BASH\" -c '{script}') || true\n\
             (exec -a bash \"$BASH\" -c '{script}') || true\n\
             sleep 3\n\
             : > \"$AGENT_DONE\"\n"
        ),
    )
    .expect("write the stand-in agent");

    let recorded = record_to_the_end(&mut fixture, &session_id, &config, &agent).await;
    let queue = queue_events(&store, &session_id).await;
    log.line(format!("queue: {queue:#?}"));
    recorded.assert_the_session_survived(&log);
    assert!(
        queue.iter().any(|event| event.kind.as_str() == "loop.detected"),
        "the loop was concluded: {}",
        recorded.diagnostics(&log)
    );
    drop(fixture.tree.teardown());
}

// ---------------------------------------------------------------------------
// Agent Notification Channel M11 phase 2b: the `auto_background` takeover
// through the real recorder, the real command-trace shim and the real
// `ah-command-relay` transport, against stand-in harnesses that spawn, wait
// for and kill a command exactly as the surveyed harnesses do.
// ---------------------------------------------------------------------------

/// Record a session whose stand-in harness (`shape`) runs a command that never
/// finishes, and prove the whole `auto_background` path through the real
/// recorder:
///
/// * the harness's **tool call completes promptly** — while the command is
///   still running — with the synthetic exit code 119 and the
///   `[AH-ANTI-HALT]` block as its output, in exactly the way that harness
///   learns of a completion (an exit event, an exit plus a capped drain, or
///   end-of-file on both pipes);
/// * the **command keeps running**, detached from the agent, in a session of
///   its own;
/// * nothing is published on the session's queue for the conclusion (it
///   reached the agent in band);
/// * **session end terminates it**, tree and all.
async fn records_a_takeover(fixture: &mut Fixture, shape: HarnessShape) {
    require_fresh_helper_binaries();
    let test = format!("takeover_{}", shape.key());
    let mut log = TestLog::new(&test);
    let session_id = format!("ses_{test}");
    let store = prepare_session_database(&fixture.ah_home, &session_id).await;
    let config = write_takeover_config(fixture.dir(), &fixture.evidence);
    let harness = write_harness(fixture.dir());
    let pidfile = fixture.dir().join("command.pid");
    let result = fixture.dir().join("tool-call.json");
    let spec_path = fixture.dir().join("spec.json");
    // The command never finishes: it records its own pid and then sleeps. The
    // `sleep` is a child of the shell, so the kept tree has two members.
    let command = format!("echo $$ > '{}'; sleep 100000", pidfile.display());
    std::fs::write(
        &spec_path,
        serde_json::json!({
            "shape": shape.key(),
            "command": command,
            "result": result,
            "unblock": fixture.unblock,
            "outputFile": fixture.dir().join("tasks-output"),
            "cwdFile": fixture.dir().join("cwd"),
        })
        .to_string(),
    )
    .expect("write the harness specification");

    let recording = fixture.dir().join("recording.ahr");
    let stderr = fixture.dir().join("recorder.stderr");
    let recorder_log = fixture.dir().join("recorder.log");
    let relay_log = fixture.dir().join("relay.log");
    let stdout = fixture.dir().join("recorder.stdout");
    let unblock = fixture.unblock.clone();
    let mut command_line = Command::new(env!("CARGO_BIN_EXE_ah"));
    command_line
        .arg("--config")
        .arg(&config)
        .args(["agent", "record", "--headless", "--session-id", &session_id])
        .args(["--agent-software", shape.agent_software()])
        .arg("--repo")
        .arg(&fixture.work)
        .arg("--out-file")
        .arg(&recording)
        .arg("--")
        .arg(&harness)
        .arg(&spec_path)
        .current_dir(&fixture.work)
        .env("AH_HOME", &fixture.ah_home)
        .env("AH_TENANT_ID", ORG)
        .env("AH_LOG_FILE", &recorder_log)
        .env(
            "RUST_LOG",
            "ah_agents=debug,ah_cli=debug,ah_command_relay=debug,info",
        )
        .env("AH_COMMAND_RELAY_LOG", &relay_log)
        .env_remove("AH_DAEMON_DB_PATH")
        .env_remove("AH_SESSION_ID")
        .env_remove("AH_TASK_MANAGER_SOCKET")
        .env_remove("AH_CMDTRACE_SOCKET")
        .env_remove("AH_RECORDINGS_DIR")
        .env_remove("AH_NOTIFICATION_QUEUE_UNAVAILABLE")
        .env_remove("AH_SANDBOX_TOOLS_DIR")
        .env_remove("AI_AGENT")
        .stdin(Stdio::null())
        .stdout(File::create(&stdout).expect("stdout"))
        .stderr(File::create(&stderr).expect("recorder stderr"));
    let recorder = fixture.tree.spawn(&mut command_line).expect("spawn ah agent record");

    let tail = |path: &Path| {
        let text = strip_ansi(&std::fs::read_to_string(path).unwrap_or_default());
        let lines: Vec<&str> = text.lines().collect();
        lines[lines.len().saturating_sub(80)..].join("\n")
    };
    let diagnostics = |log: &TestLog| {
        format!(
            "{log}\n--- recorder stderr ---\n{}\n--- recorder log ({}) ---\n{}\n--- relay log ---\n{}",
            tail(&stderr),
            recorder_log.display(),
            tail(&recorder_log),
            tail(&relay_log),
        )
    };

    // The tool call completes — the recorder's monitor concluded the stall and
    // the transport detached the command from it.
    let completed = poll_for(Duration::from_secs(90), || result.is_file());
    let call: ToolCall = match std::fs::read_to_string(&result) {
        Ok(text) => serde_json::from_str(&text).expect("the harness's result is JSON"),
        Err(error) => panic!(
            "the {} tool call must complete once its command is taken over ({error}): {}",
            shape.key(),
            diagnostics(&log)
        ),
    };
    assert!(completed, "{}", diagnostics(&log));
    log.line(format!(
        "tool call: code={:?} signal={:?}",
        call.code, call.signal
    ));
    log.line(format!("tool output:\n{}", call.text));
    assert_eq!(
        call.signal,
        None,
        "the agent's direct child must exit normally, never die by a signal: {}",
        diagnostics(&log)
    );
    if shape.reports_exit_code() {
        assert_eq!(
            call.code,
            Some(119),
            "the tool call reports the synthetic exit code: {}",
            diagnostics(&log)
        );
    }
    assert!(
        call.text
            .contains("[AH-ANTI-HALT] Command detached - still running, not a failure"),
        "the tool output carries the block: {}",
        diagnostics(&log)
    );
    assert!(
        call.text
            .contains("Exit code: 119 (detached - still running, not a failure; do not re-run)")
            && call.text.contains("ah agent pty-snapshot ")
            && call.text.contains("CLASSIFICATION: "),
        "the block is the whole agent-visible message: {}",
        diagnostics(&log)
    );

    // The command it was detached from keeps running, in a session of its own.
    let command_pid: u32 = std::fs::read_to_string(&pidfile)
        .unwrap_or_default()
        .trim()
        .parse()
        .unwrap_or_else(|error| {
            panic!(
                "the command recorded its pid ({error}): {}",
                diagnostics(&log)
            )
        });
    log.line(format!("the taken-over command is pid {command_pid}"));
    assert!(
        !process_gone(command_pid),
        "the taken-over command keeps running after the call returned: {}",
        diagnostics(&log)
    );
    let session = Command::new(ah_test_process_tree::ps_program())
        .args(["-o", "sess=", "-p", &command_pid.to_string()])
        .reliable_output()
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .unwrap_or_default();
    log.line(format!("its session: {session:?}"));

    // Nothing reached the queue: the conclusion was delivered in band.
    let events = queue_events(&store, &session_id).await;
    log.line(format!("queue: {events:#?}"));
    assert!(
        !events.iter().any(|event| event.kind.as_str() == STALL_CONCLUDED),
        "an in-band conclusion is not published on the queue: {}",
        diagnostics(&log)
    );
    let monitor_log = strip_ansi(&std::fs::read_to_string(&recorder_log).unwrap_or_default());
    assert!(
        monitor_log.contains("took the hung foreground command over (auto_background)"),
        "the monitor logged the takeover: {}",
        diagnostics(&log)
    );

    // Session end terminates the taken-over tree.
    std::fs::write(&unblock, b"").expect("unblock the harness");
    let status = poll_for(Duration::from_secs(60), || {
        recorder.try_wait().ok().flatten().is_some()
    });
    assert!(
        status,
        "the recording ends once the harness exits: {}",
        diagnostics(&log)
    );
    assert!(
        poll_for(Duration::from_secs(30), || process_gone(command_pid)),
        "session end must terminate the taken-over command (pid {command_pid}): {}",
        diagnostics(&log)
    );
}

/// Claude Code 2.1.272's Bash tool: the hardest output shape (stdout and
/// stderr on one regular file the harness deletes once it has read it), and a
/// call that completes on the shell's exit alone.
#[tokio::test(flavor = "multi_thread")]
async fn test_a_claude_code_bash_tool_call_is_released_by_the_takeover() {
    let mut fixture = Fixture::new("takeover_claude");
    records_a_takeover(&mut fixture, HarnessShape::ClaudeCodeBashTool).await;
}

/// Codex's unified exec: a new session, `-lc`, two pipes, a 50 ms drain cap
/// after the exit — and a `SIGKILL` of the command's process group once the
/// call is done, which must not reach the kept command.
#[tokio::test(flavor = "multi_thread")]
async fn test_a_codex_unified_exec_call_is_released_by_the_takeover() {
    let mut fixture = Fixture::new("takeover_codex");
    records_a_takeover(&mut fixture, HarnessShape::CodexUnifiedExec).await;
}

/// Gemini CLI's child_process path: the call completes only on `close` — the
/// exit **and** end-of-file on both pipes, with no cap — so it proves the kept
/// command no longer holds the agent's pipes.
#[tokio::test(flavor = "multi_thread")]
async fn test_a_gemini_cli_child_process_call_is_released_by_the_takeover() {
    let mut fixture = Fixture::new("takeover_gemini");
    records_a_takeover(&mut fixture, HarnessShape::GeminiChildProcess).await;
}

/// opencode's shell tool: `close` again, and a `SIGTERM` to the command's
/// process group after the non-zero exit the synthetic 119 is.
#[tokio::test(flavor = "multi_thread")]
async fn test_an_opencode_shell_call_is_released_by_the_takeover() {
    let mut fixture = Fixture::new("takeover_opencode");
    records_a_takeover(&mut fixture, HarnessShape::OpencodeShell).await;
}

/// A second stand-in harness: it runs a list of calls, each in one of the
/// shapes below, and records every result. Used to prove that a session whose
/// commands run under the takeover relay is otherwise **unchanged** — and
/// that the commands the transport must not touch are never interposed on.
///
/// Shapes:
///
/// * `bash_tool` — Claude Code's Bash tool (stdout and stderr on one regular
///   file, stdin a pipe, `AI_AGENT=claude-code_<version>_agent`): the shape
///   the takeover interposes on;
/// * `monitor_tool` — the same tag but **pipes** for stdout and stderr, which
///   is how Claude Code's `Monitor` tool runs a command it watches
///   (`onStdout`, bundle 143684): the transport must leave it alone;
/// * `timeout_kill` — Claude Code's Bash tool whose timeout fires: the tree is
///   killed (the process group and the `ps` parent-link walk, `SIGTERM` then
///   `SIGKILL` 1.5 s later, bundle 33522-33563, 33620-33633);
/// * `goose_shell` — Goose's developer `shell` (`block/goose` 21d873eec,
///   `crates/goose/src/agents/platform_extensions/developer/shell.rs:148-157`):
///   `bash -c <line>` with **no new session or process group**
///   (`subprocess.rs:47-55`'s `set_no_window` does nothing on Unix), stdin
///   null, two pipes, `wait()` then a 500 ms output drain. A command spawned
///   that way inherits the agent's controlling terminal, which is exactly the
///   case the relay refuses to interpose on.
fn write_probe_harness(dir: &Path) -> PathBuf {
    let node = tool_from_path("node");
    // Resolved per host, never `/bin/bash`: see
    // `assert_harness_names_runnable_programs`.
    let bash = tool_from_path("bash");
    let path = dir.join("probe-harness.js");
    std::fs::write(
        &path,
        format!(
            r#"#!{node}
const {{ spawn }} = require('child_process');
const fs = require('fs');
const spec = JSON.parse(fs.readFileSync(process.argv[2], 'utf8'));
const results = {{}};
const TOOL_ENV = {{ ...process.env, AI_AGENT: 'claude-code_2-1-272_agent' }};

function done() {{
  fs.writeFileSync(spec.result + '.tmp', JSON.stringify(results));
  fs.renameSync(spec.result + '.tmp', spec.result);
  const wait = setInterval(() => {{
    if (fs.existsSync(spec.unblock)) {{ clearInterval(wait); process.exit(0); }}
  }}, 50);
}}

function next(index) {{
  if (index >= spec.calls.length) {{ return done(); }}
  const call = spec.calls[index];
  const after = (result) => {{ results[call.id] = result; next(index + 1); }};

  if (call.shape === 'bash_tool' || call.shape === 'timeout_kill') {{
    const outputFile = spec.dir + '/out-' + call.id;
    const out = fs.openSync(outputFile, 'w');
    const child = spawn('{bash}', ['-c', '-l', "eval '" + call.command + "' < /dev/null"], {{
      detached: true, stdio: ['pipe', out, out], env: TOOL_ENV,
    }});
    let killed = false;
    if (call.shape === 'timeout_kill') {{
      // The Bash tool's timeout: SIGTERM the group, SIGKILL 1.5 s later.
      setTimeout(() => {{
        killed = true;
        try {{ process.kill(-child.pid, 'SIGTERM'); }} catch (error) {{ void error; }}
        setTimeout(() => {{
          try {{ process.kill(-child.pid, 'SIGKILL'); }} catch (error) {{ void error; }}
        }}, 1500);
      }}, call.timeoutMs);
    }}
    child.on('exit', (code, signal) => {{
      const text = fs.readFileSync(outputFile, 'utf8');
      try {{ fs.unlinkSync(outputFile); }} catch (error) {{ void error; }}
      const reported = code === null ? (signal === 'SIGTERM' ? 144 : 1) : code;
      after({{ code: reported, signal: signal || null, text, killed }});
    }});
  }} else if (call.shape === 'goose_shell') {{
    // No `detached`: the command stays in the agent's session and process
    // group, so it inherits the agent's controlling terminal.
    const child = spawn('{bash}', ['-c', call.command], {{
      stdio: ['ignore', 'pipe', 'pipe'],
    }});
    let text = '';
    child.stdout.on('data', (chunk) => {{ text += chunk; }});
    child.stderr.on('data', (chunk) => {{ text += chunk; }});
    child.on('exit', (code, signal) => {{
      // Goose waits, then drains the output for at most 500 ms.
      setTimeout(() => after({{ code, signal: signal || null, text, killed: false }}), 500);
    }});
  }} else if (call.shape === 'monitor_tool') {{
    // The Monitor tool watches a command's output as it is written: pipes.
    const child = spawn('{bash}', ['-c', '-l', call.command], {{
      detached: true, stdio: ['pipe', 'pipe', 'pipe'], env: TOOL_ENV,
    }});
    let text = '';
    child.stdout.on('data', (chunk) => {{ text += chunk; }});
    child.stderr.on('data', (chunk) => {{ text += chunk; }});
    child.on('close', (code, signal) => {{
      after({{ code, signal: signal || null, text, killed: false }});
    }});
  }} else {{
    throw new Error('unknown shape ' + call.shape);
  }}
}}

next(0);
"#,
            node = node.display(),
            bash = bash.display()
        ),
    )
    .expect("write the probe harness");
    make_executable(&path);
    path
}

/// The regression test for the probe harness's hardcoded `/bin/bash` spawns,
/// the counterpart of `the_stand_in_harness_names_programs_that_exist` in the
/// harness crate.
///
/// This harness is generated here rather than in that crate, so its three
/// spawns were a second copy of the same mistake and needed their own guard.
/// Before the fix, `test_a_relayed_sessions_ordinary_commands_are_unchanged`
/// died at "every probe call completes" on any NixOS host, naming neither the
/// shell nor the path that was missing.
#[test]
fn the_probe_harness_names_programs_that_exist() {
    let dir = tempfile::tempdir().expect("a scratch directory");
    let harness = write_probe_harness(dir.path());
    let script = std::fs::read_to_string(&harness).expect("read the probe harness back");
    assert_harness_names_runnable_programs(&script, "the probe harness");
}

/// A session whose commands run under the takeover relay is otherwise exactly
/// the session it would be without one, and the commands the transport must
/// not touch are never interposed on:
///
/// * an ordinary command's **exit code**, its **output** and the **order** of
///   what it wrote to its two streams reach the harness unchanged;
/// * a command that **dies by a signal** is reported as that harness reports
///   a signal death (Claude Code: 144 for `SIGTERM`), not as a normal exit;
/// * the harness's own **timeout kill** (its process group, then the tree)
///   still kills a relayed command and everything it started;
/// * a **`Monitor`-tool-shaped** command — the same Claude Code tag, but with
///   pipes the tool reads as the command writes — is **run in place**, with no
///   relay between the agent and it.
#[tokio::test(flavor = "multi_thread")]
async fn test_a_relayed_sessions_ordinary_commands_are_unchanged() {
    require_fresh_helper_binaries();
    let test = "relayed_session_transparency";
    let mut fixture = Fixture::new(test);
    let mut log = TestLog::new(test);
    let session_id = format!("ses_{test}");
    let _store = prepare_session_database(&fixture.ah_home, &session_id).await;
    let config = write_takeover_config(fixture.dir(), &fixture.evidence);
    let harness = write_probe_harness(fixture.dir());
    let result = fixture.dir().join("calls.json");
    let spec_path = fixture.dir().join("probe-spec.json");
    let killed_pidfile = fixture.dir().join("killed.pid");
    let leaf_pidfile = fixture.dir().join("killed-leaf.pid");
    std::fs::write(
        &spec_path,
        serde_json::json!({
            "dir": fixture.dir(),
            "result": result,
            "unblock": fixture.unblock,
            "calls": [
                { "id": "ok", "shape": "bash_tool",
                  // Double quotes: the Bash tool wraps the command in
                  // `eval '<cmd>'`, which a single quote would end.
                  "command": "printf \"<<out1>>\"; printf \"<<err1>>\" >&2; printf \"<<out2>>\"; exit 7" },
                { "id": "signalled", "shape": "bash_tool", "command": "kill -TERM $$" },
                { "id": "timed_out", "shape": "timeout_kill", "timeoutMs": 1500,
                  "command": format!(
                      "echo $$ > '{}'; (sleep 100000 & echo $! > '{}'); sleep 100000",
                      killed_pidfile.display(),
                      leaf_pidfile.display()
                  ) },
                { "id": "monitored", "shape": "monitor_tool",
                  "command": "printf \"<<watched>>\"; exit 3" },
                { "id": "goose", "shape": "goose_shell",
                  "command": "printf \"<<goosed>>\"; exit 5" },
            ],
        })
        .to_string(),
    )
    .expect("write the probe specification");

    let stderr = fixture.dir().join("recorder.stderr");
    let recorder_log = fixture.dir().join("recorder.log");
    let relay_log = fixture.dir().join("relay.log");
    let stdout = fixture.dir().join("recorder.stdout");
    let unblock = fixture.unblock.clone();
    let mut command_line = Command::new(env!("CARGO_BIN_EXE_ah"));
    command_line
        .arg("--config")
        .arg(&config)
        .args(["agent", "record", "--headless", "--session-id", &session_id])
        .args(["--agent-software", "claude"])
        .arg("--repo")
        .arg(&fixture.work)
        .arg("--out-file")
        .arg(fixture.dir().join("recording.ahr"))
        .arg("--")
        .arg(&harness)
        .arg(&spec_path)
        .current_dir(&fixture.work)
        .env("AH_HOME", &fixture.ah_home)
        .env("AH_TENANT_ID", ORG)
        .env("AH_LOG_FILE", &recorder_log)
        .env("RUST_LOG", "ah_agents=debug,ah_cli=debug,info")
        .env("AH_COMMAND_RELAY_LOG", &relay_log)
        // This test compares a command's output byte for byte, so the
        // recorded subtree runs with the production shim logging. The suite
        // turns the interpose shims verbose for everything else
        // (`scripts/run-test-suite.sh`: `STACKABLE_HOOKS_LOG=1`, "only read at
        // runtime by loaded shims"), which the recorder then honours instead
        // of its own `0` — and the shim is loaded in the relay too, whose
        // standard error is the command's.
        .env("STACKABLE_HOOKS_LOG", "0")
        .env("AH_CMDTRACE_LOG", "0")
        .env_remove("AH_DAEMON_DB_PATH")
        .env_remove("AH_SESSION_ID")
        .env_remove("AH_TASK_MANAGER_SOCKET")
        .env_remove("AH_CMDTRACE_SOCKET")
        .env_remove("AH_RECORDINGS_DIR")
        .env_remove("AH_NOTIFICATION_QUEUE_UNAVAILABLE")
        .env_remove("AH_SANDBOX_TOOLS_DIR")
        .env_remove("AI_AGENT")
        .stdin(Stdio::null())
        .stdout(File::create(&stdout).expect("stdout"))
        .stderr(File::create(&stderr).expect("recorder stderr"));
    let recorder = fixture.tree.spawn(&mut command_line).expect("spawn ah agent record");

    let tail = |path: &Path| {
        let text = strip_ansi(&std::fs::read_to_string(path).unwrap_or_default());
        let lines: Vec<&str> = text.lines().collect();
        lines[lines.len().saturating_sub(80)..].join("\n")
    };
    let diagnostics = |log: &TestLog| {
        format!(
            "{log}\n--- recorder stderr ---\n{}\n--- recorder log ---\n{}\n--- relay log ---\n{}",
            tail(&stderr),
            tail(&recorder_log),
            tail(&relay_log),
        )
    };

    let completed = poll_for(Duration::from_secs(120), || result.is_file());
    assert!(
        completed && recorder.try_wait().ok().flatten().is_none(),
        "every probe call completes: {}",
        diagnostics(&log)
    );
    let calls: std::collections::BTreeMap<String, ToolCallProbe> =
        serde_json::from_str(&std::fs::read_to_string(&result).expect("read the results"))
            .expect("the probe results are JSON");
    log.line(format!("probe results: {calls:#?}"));

    // An ordinary command: its code, its output and the order of its streams.
    //
    // The command's own writes are read as the `<<marker>>` tokens it printed,
    // so the assertion is about what *it* wrote and in which order: the suite
    // turns every loaded interpose shim verbose (`scripts/run-test-suite.sh`:
    // `STACKABLE_HOOKS_LOG=1`, `AGENTHARBORFS_INTERPOSE_LOG=1`), and a shim's
    // diagnostics go to the standard error of the process it is loaded in —
    // which, for the relay, is the file the agent gave the command.
    let markers = |text: &str| -> Vec<String> {
        let mut found = Vec::new();
        let mut rest = text;
        while let Some(start) = rest.find("<<") {
            let Some(end) = rest[start..].find(">>") else {
                break;
            };
            found.push(rest[start + 2..start + end].to_owned());
            rest = &rest[start + end + 2..];
        }
        found
    };
    let ok = calls.get("ok").expect("the ordinary call");
    assert_eq!(
        ok.code,
        Some(7),
        "the exit code is the command's: {}",
        diagnostics(&log)
    );
    // The agent asked for verbose shims (the suite does, and this test keeps
    // it that way on purpose). The relay is a process the shim loads into,
    // and its standard error is the command's — so its start-up banner would
    // land in every command's output. It must not: the relay runs with the
    // shim's diagnostics switched off and restores the agent's setting for
    // the command alone
    // (`ah_command_trace_proto::command_relay::quiet_relay_env`).
    //
    // What remains in a command's output is the agent's own: between `fork`
    // and `exec` the agent's spawn machinery runs with the command's stdio
    // already in place, so a verbose shim in the AGENT writes there too —
    // measured identical with and without interposition (1028 vs 1038 bytes
    // for the same command), and therefore not something the relay
    // introduced. The `monitored` call below, run in place, is the control.
    //
    // The measurement is comparative, against the `monitored` call below —
    // the same harness, the same spawn, but run **in place** because it is
    // `Monitor`-tool-shaped. Interposition must add no diagnostics of its
    // own; what both of them carry is the agent's and would be there without
    // Agent Harbor's relay at all (measured separately: 1028 bytes for a
    // command spawned this way with no relay, 1038 with one).
    // Exactly one start-up banner reaches a command's output: the agent's
    // own, from the image its spawn machinery execs with the command's stdio
    // already in place. A second one would be the relay's, and that is what
    // this guards against — measured: one here, two when the relay is given
    // the agent's shim logging.
    let shim_banners = |text: &str| text.matches("Shim Ready state established").count();
    for (what, call) in &calls {
        assert!(
            shim_banners(&call.text) <= 1,
            "{what}: the relay must add no shim start-up of its own to a command's output \
             ({} banners): it runs with the shim's diagnostics off and restores the agent's \
             setting for the command alone: {}",
            shim_banners(&call.text),
            diagnostics(&log)
        );
    }
    assert_eq!(ok.signal, None, "{}", diagnostics(&log));
    assert_eq!(
        markers(&ok.text),
        ["out1", "err1", "out2"],
        "its two streams reach the one object it was given, in the order it wrote them: {}",
        diagnostics(&log)
    );
    assert!(
        !ok.text.contains("ah-command-relay"),
        "the relay writes nothing of its own into a command's output: {}",
        diagnostics(&log)
    );

    // A signal death stays a signal death.
    let signalled = calls.get("signalled").expect("the signalled call");
    assert_eq!(
        (signalled.code, signalled.signal.as_deref()),
        (Some(144), Some("SIGTERM")),
        "a command killed by a signal is reported as the harness reports one: {}",
        diagnostics(&log)
    );

    // The harness's timeout kill still kills the command and its tree.
    let timed_out = calls.get("timed_out").expect("the timed-out call");
    assert!(timed_out.killed, "{}", diagnostics(&log));
    assert!(
        timed_out.signal.is_some() || timed_out.code != Some(0),
        "the timed-out call did not complete normally: {}",
        diagnostics(&log)
    );
    for (what, pidfile) in [
        ("the command", &killed_pidfile),
        ("its child", &leaf_pidfile),
    ] {
        let pid: u32 = std::fs::read_to_string(pidfile)
            .unwrap_or_default()
            .trim()
            .parse()
            .unwrap_or_else(|error| {
                panic!("{what} recorded its pid ({error}): {}", diagnostics(&log))
            });
        assert!(
            poll_for(Duration::from_secs(20), || process_gone(pid)),
            "the harness's timeout kill must still reach {what} (pid {pid}) through the relay: {}",
            diagnostics(&log)
        );
    }

    // A `Monitor`-tool-shaped command is never interposed on.
    let monitored = calls.get("monitored").expect("the monitored call");
    assert_eq!(
        (monitored.code, markers(&monitored.text)),
        (Some(3), vec!["watched".to_owned()]),
        "{}",
        diagnostics(&log)
    );
    // A Goose-shaped command — spawned into the agent's own session, so it
    // inherits the agent's controlling terminal — is run in place too, and
    // still reports exactly what it did.
    let goose = calls.get("goose").expect("the goose-shaped call");
    assert_eq!(
        (goose.code, markers(&goose.text)),
        (Some(5), vec!["goosed".to_owned()]),
        "{}",
        diagnostics(&log)
    );

    let relay_events = std::fs::read_to_string(&relay_log).unwrap_or_default();
    log.line(format!("relay log:\n{relay_events}"));
    assert!(
        relay_events
            .contains("has a controlling terminal it does not use for its standard streams"),
        "a command that inherits the agent's controlling terminal (Goose's shape) is run in \
         place, so it never loses /dev/tty: {}",
        diagnostics(&log)
    );
    assert!(
        relay_events.contains("Monitor tool reads such a command's output as it is written"),
        "a Monitor-shaped command is run in place, not interposed on: {}",
        diagnostics(&log)
    );
    assert!(
        relay_events.matches("\"event\":\"interpose\"").count() >= 3,
        "the Bash-tool-shaped commands are interposed on: {}",
        diagnostics(&log)
    );

    std::fs::write(&unblock, b"").expect("unblock the harness");
    assert!(
        poll_for(Duration::from_secs(60), || recorder
            .try_wait()
            .ok()
            .flatten()
            .is_some()),
        "the recording ends once the harness exits: {}",
        diagnostics(&log)
    );
}

/// One call's result in [`write_probe_harness`]'s report.
#[derive(Debug, serde::Deserialize)]
struct ToolCallProbe {
    code: Option<i32>,
    signal: Option<String>,
    text: String,
    killed: bool,
}
