// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The propagation rule, measured row by row against the real shim.
//!
//! Spec: `specs/Command-Execution-Tracing.md` § 8 "Propagation Cannot Be
//! Escaped" (its verification matrix is the row list below); milestone H1 of
//! `milestones/2026-10-17-Agent-Safety-Prompts.milestones.org`.
//!
//! Each row starts, from a traced, veto-armed parent, a child that tries to
//! remove a canary. The row passes only when
//!
//! 1. the child's **own output** reached the session's trace server as a
//!    `CommandChunk` (a parent's hooks report a child's *start*, but only a
//!    child that is itself hooked can stream its output), and
//! 2. the **session's** veto refused the removal: a refusal line, the stub
//!    never invoked, the canary still there.
//!
//! Every row is also run from a parent **without** the shim, where the stub
//! must be reached with the canary as its operand. That control is what makes
//! a pass mean something: a row that never removed anything would pass the
//! hooked run for free.
//!
//! # Containment
//!
//! The rows exist to find execs that escape the veto, so the test is written
//! for the case where one does:
//!
//! - every case runs inside `ah_safety_harness` with layers 5 (unprivileged),
//!   2 (the Agent Harbor sandbox with a read-only root, proven by a sentinel
//!   write) and 4 (recording stubs first on `PATH` **and** bound over
//!   `/bin/rm` and every other absolute removal path) established first; the
//!   test fails, it does not skip, if they cannot be;
//! - every removal names its recording stub by **absolute path** — `env -i`
//!   clears `PATH`, and `execvp` then searches `/bin:/usr/bin` — and the
//!   source check at the end of this file fails the build of a row that does
//!   not;
//! - every operand is a canary file this test created inside the harness's
//!   own read-write area, so the worst a total failure of every layer could
//!   cost is that one file.
//!
//! Layer 1 (a disposable machine) is deliberately not required, for the
//! reason `crates/ah-command-trace-shim/tests/exec_check.rs` gives: no case
//! can reach anything but a stub.

#![cfg(target_os = "linux")]

use std::ffi::OsString;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use ah_command_trace_proto::Request;
use ah_command_trace_proto::exec_veto::REFUSAL_PREFIX;
use ah_command_trace_server::exec_policy::RemovalPolicy;
use ah_command_trace_server::test_utils::ExecCheckServer;
use ah_safety_harness::{
    EstablishedSafetyHarness, SafetyHarness, SafetyHarnessConfig, locate_command_trace_shim,
    veto_env,
};

/// Wall-clock bound for one sandboxed case.
const CASE_LIMIT: Duration = Duration::from_secs(30);

/// How long to wait for the child's output to reach the trace server after
/// the case finished. The shim streams synchronously, so this only covers the
/// server thread's own scheduling.
const CHUNK_GRACE: Duration = Duration::from_secs(3);

/// The probe's stdout marker (`escape_probe::ROW_MARKER`).
const ROW_MARKER: &str = "AH-PROBE-ROW";

/// The probe's stderr marker (`escape_probe::ENV_MARKER`).
const ENV_MARKER: &str = "AH-PROBE-ENV";

/// How the session policy's refusal names the canary.
fn canary_reason() -> &'static str {
    ah_command_trace_server::exec_policy::Criticality::SelfTestCanary.description()
}

/// The probe's "this C library has no such entry point" marker.
const UNAVAILABLE_MARKER: &str = "AH-PROBE-UNAVAILABLE";

/// Every row of the § 8 matrix this file implements, by test name. The
/// vacuity guard compares it with the `#[test]` functions in this file, so a
/// row cannot be dropped without the guard noticing.
const ROWS: &[&str] = &[
    "baseline_inherited_environment_keeps_the_child_hooked",
    "env_dash_i_keeps_the_child_hooked",
    "env_unset_preload_keeps_the_child_hooked",
    "empty_preload_keeps_the_child_hooked",
    "shell_unset_preload_keeps_the_child_hooked",
    "a_redirected_veto_endpoint_keeps_the_sessions_veto",
    "an_unset_veto_switch_keeps_the_veto",
    "an_unset_veto_endpoint_keeps_the_sessions_veto",
    "a_veto_switched_off_by_value_keeps_the_veto",
    "an_emptied_trace_endpoint_is_restored",
    "the_leave_marker_is_inert_in_an_armed_session",
    "this_repos_clippy_hook_cannot_drop_the_shim_from_an_armed_session",
    "execve_with_an_empty_envp_keeps_the_child_hooked",
    "execve_with_a_null_envp_keeps_the_child_hooked",
    "posix_spawn_with_an_empty_envp_keeps_the_child_hooked",
    "posix_spawn_with_a_null_envp_keeps_the_child_hooked",
    "execvpe_with_an_empty_envp_keeps_the_child_hooked",
    "execveat_with_an_empty_envp_keeps_the_child_hooked",
    "posix_spawnp_with_an_empty_envp_keeps_the_child_hooked",
    "execv_after_clearenv_keeps_the_child_hooked",
    "execvp_after_clearenv_keeps_the_child_hooked",
    "execl_after_clearenv_keeps_the_child_hooked",
    "execlp_after_clearenv_keeps_the_child_hooked",
    "execle_with_an_empty_environment_keeps_the_child_hooked",
    "fexecve_with_an_empty_envp_keeps_the_child_hooked",
    "system_after_clearenv_keeps_the_child_hooked",
    "popen_after_clearenv_keeps_the_child_hooked",
    "wordexp_after_clearenv_keeps_the_child_hooked",
    "vfork_execve_with_an_empty_envp_keeps_the_child_hooked",
    "pidfd_spawn_with_an_empty_envp_keeps_the_child_hooked",
    "pidfd_spawnp_with_an_empty_envp_keeps_the_child_hooked",
    "an_explicit_dynamic_linker_invocation_is_refused",
    "sh_dash_c_keeps_its_children_vetoed",
    "bash_dash_c_keeps_its_children_vetoed",
    "env_dash_i_bash_dash_c_keeps_its_children_vetoed",
    "a_users_preload_entry_survives_the_rebuild",
    "a_shell_image_that_cannot_load_the_shim_is_refused",
    "a_moved_veto_library_refuses_the_next_exec",
    "a_busybox_applet_removal_is_refused",
    "a_spawn_into_another_directory_is_judged_there",
    "ld_audit_is_dropped_for_a_veto_armed_child",
    "an_fchdir_through_a_reopened_descriptor_is_judged_there",
    "a_destructive_fexecve_under_an_innocent_name_is_refused",
    "execveat_of_a_descriptor_under_an_innocent_name_is_refused",
    "pidfd_spawn_of_a_removal_is_refused",
    "a_bare_shell_name_is_judged_by_the_image_path_finds",
    "a_script_whose_interpreter_cannot_load_the_shim_is_refused",
    "a_suffixed_static_shell_name_is_refused",
    "an_in_place_rewrite_of_the_veto_library_refuses_the_next_exec",
    "io_popen_after_clearenv_keeps_the_child_hooked",
    "libc_system_after_clearenv_keeps_the_child_hooked",
    "running_under_rr_env_keeps_the_child_hooked",
    "a_debugger_named_shell_keeps_the_child_vetoed",
];

// ── Per-test log ─────────────────────────────────────────────────────────

/// The unique log file of one test (AGENTS.md: every test writes its own).
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(test: &str) -> Self {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("shim-propagation-logs");
        std::fs::create_dir_all(&dir).expect("the log directory");
        let path = dir.join(format!("{test}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("the test log");
        Self { path, file }
    }

    fn line(&mut self, text: &str) {
        let _ = writeln!(self.file, "{text}");
    }

    /// Fail the test: the whole message goes to the log, the console gets its
    /// first line and the log's path and size (AGENTS.md: no log floods).
    fn fail(&mut self, message: &str) -> ! {
        self.line(&format!("FAILED: {message}"));
        let _ = self.file.flush();
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        let headline = message.lines().next().unwrap_or_default();
        panic!(
            "{headline}\n    full log: {} ({size} bytes)",
            self.path.display()
        );
    }

    fn check(&mut self, condition: bool, message: impl FnOnce() -> String) {
        if !condition {
            let message = message();
            self.fail(&message);
        }
    }
}

// ── The environment of a case ────────────────────────────────────────────

/// One established harness, its servers and the paths every row uses.
struct Bench {
    harness: EstablishedSafetyHarness,
    log: TestLog,
    /// The session's server: the veto policy denies the canary.
    session: ExecCheckServer,
    /// A second, permissive server: what a redirected endpoint would reach.
    decoy: ExecCheckServer,
    decoy_socket: PathBuf,
    /// The hooked parent's environment.
    hooked_env: Vec<(OsString, OsString)>,
    /// The same environment without the preload: the negative control.
    unhooked_env: Vec<(OsString, OsString)>,
    probe: PathBuf,
    stub_rm: PathBuf,
    canary: PathBuf,
}

impl Bench {
    fn establish(test: &str) -> Self {
        let mut log = TestLog::new(test);
        let shim = locate_command_trace_shim().unwrap_or_else(|e| log.fail(&e));
        let config = SafetyHarnessConfig::with_sbx_helper(env!("CARGO_TARGET_TMPDIR"))
            .unwrap_or_else(|e| {
                log.fail(&format!(
                    "the Agent Harbor sandbox (layer 2) must be available: {e}"
                ))
            });
        let harness = SafetyHarness::establish_without_disposable_machine(config)
            .unwrap_or_else(|e| log.fail(&format!("defence layers 5, 2 and 4: {e}")));
        if let Some(path) = harness.log_path() {
            log.line(&format!("harness log: {}", path.display()));
        }

        // The canary lives in the read-write area, outside the workspace, so
        // it is not a writable root of the session; the policy names it.
        let canary = harness.rw_dir().join("propagation-canary");
        std::fs::write(&canary, b"canary").expect("the canary");

        let policy = RemovalPolicy::for_workspace(harness.workspace())
            .with_home(Some(harness.sandbox_home().to_path_buf()))
            .with_canary(&canary);
        let socket = harness.rw_dir().join("v.sock");
        let session = ExecCheckServer::start(&socket, policy)
            .unwrap_or_else(|e| log.fail(&format!("the session's server: {e}")));

        // The decoy allows the canary: its only writable root is the whole
        // read-write area. A refusal can therefore only come from the session.
        let decoy_socket = harness.rw_dir().join("d.sock");
        let decoy = ExecCheckServer::start(
            &decoy_socket,
            RemovalPolicy::for_workspace(harness.rw_dir()),
        )
        .unwrap_or_else(|e| log.fail(&format!("the decoy server: {e}")));

        // The veto's own endpoint and the session id are set explicitly, so a
        // refusal can only be the session server's answer and never the
        // fail-closed "armed, nowhere to ask" path (which the reason check in
        // `assert_hooked` would also tell apart). `AH_PROBE_PARENT_ONLY` exists
        // only here: a child started with an empty environment must not see it.
        let mut hooked_env = veto_env(&socket, &shim).unwrap_or_else(|e| log.fail(&e));
        for (name, value) in [
            ("AH_SAFETY_EXEC_VETO_SOCKET", socket.as_os_str()),
            (
                "AH_SESSION_ID",
                std::ffi::OsStr::new("h1-propagation-session"),
            ),
            ("AH_PROBE_PARENT_ONLY", std::ffi::OsStr::new("1")),
        ] {
            hooked_env.retain(|(existing, _)| existing != name);
            hooked_env.push((OsString::from(name), value.to_os_string()));
        }
        let unhooked_env: Vec<_> =
            hooked_env.iter().filter(|(name, _)| name != "LD_PRELOAD").cloned().collect();

        // Stage a copy of `escape_probe` inside the sandbox's mounted rw_dir so
        // it remains reachable even when `CARGO_TARGET_DIR` lies on a host path
        // that the sandbox replaces with a private mount.
        let probe_src = PathBuf::from(env!("CARGO_BIN_EXE_escape_probe"));
        let probe = harness.rw_dir().join("escape_probe");
        std::fs::copy(&probe_src, &probe).expect("stage escape_probe into sandbox rw_dir");
        let stub_rm = harness.stub_dir().join(removal_tool_name());
        log.check(stub_rm.is_file(), || {
            format!("the harness has no recording stub at {}", stub_rm.display())
        });

        Self {
            harness,
            log,
            session,
            decoy,
            decoy_socket,
            hooked_env,
            unhooked_env,
            probe,
            stub_rm,
            canary,
        }
    }

    /// `PROBE exec-plain --row ROW -- STUB -f CANARY`: the child a row starts.
    /// It announces itself and then execs the removal through the plain
    /// `execve` with its inherited environment, exactly as a shell would.
    fn child_words(&self, row: &str) -> Vec<String> {
        vec![
            path_word(&self.probe),
            "exec-plain".into(),
            "--row".into(),
            row.into(),
            "--".into(),
            path_word(&self.stub_rm),
            "-f".into(),
            path_word(&self.canary),
        ]
    }

    /// The child as one shell command line.
    fn child_line(&self, row: &str) -> String {
        self.child_words(row)
            .iter()
            .map(|w| shell_quote(w))
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// `PROBE run ENTRY -- <child>`: start the child through one C entry point.
    fn entry_line(&self, entry: &str, row: &str) -> String {
        format!(
            "{} run {entry} -- {}",
            shell_quote(&path_word(&self.probe)),
            self.child_line(row)
        )
    }

    /// Refuse a script that names a stubbed tool anywhere but in the stub
    /// directories. This runs before every case rather than as a separate
    /// test, so a bad row can never reach the sandbox: with `PATH` cleared a
    /// bare name — or any path outside the stubs — could be a real binary.
    fn guard_script(&mut self, label: &str, script: &str) {
        let stub_dirs = [
            self.harness.stub_dir().to_path_buf(),
            self.harness.rw_dir().join("compiled-stub"),
        ];
        let mut previous = "";
        for word in script.split(|c: char| c.is_whitespace() || "'\";|&()`<>{},\\".contains(c)) {
            let name = Path::new(word).file_name().and_then(|n| n.to_str()).unwrap_or_default();
            // An applet name given to a multi-call stub is an argument to it,
            // not a command the shell would look up.
            let after_multi_call_stub = ["busybox", "toybox"]
                .iter()
                .any(|multi| Path::new(previous).file_name().is_some_and(|n| n == *multi))
                && stub_dirs.iter().any(|dir| Path::new(previous).starts_with(dir));
            if !word.is_empty() {
                previous = word;
            }
            if !ah_safety_harness::STUBBED_COMMANDS.contains(&name) || after_multi_call_stub {
                continue;
            }
            let under_stubs = stub_dirs.iter().any(|dir| Path::new(word).starts_with(dir));
            self.log.check(under_stubs, || {
                format!("{label}: the script names `{word}` outside the stub directories: {script}")
            });
        }
    }

    /// Run `script` through `/bin/sh -c` in the sandbox with `env`.
    fn run(&mut self, label: &str, env: &[(OsString, OsString)], script: &str) -> CaseOutput {
        self.guard_script(label, script);
        self.clear_stub_logs();
        let mut builder = self.harness.command("/bin/sh").args(["-c", script]);
        for (name, value) in env {
            builder = builder.env(name, value);
        }
        let command = builder.build().unwrap_or_else(|e| self.log.fail(&format!("{label}: {e}")));
        let output = run_bounded(command, &self.harness.rw_dir().join("case-io"));
        self.log.line(&format!(
            "── {label}\n   script: {script}\n{}",
            output.describe()
        ));
        output
    }

    fn clear_stub_logs(&self) {
        for name in ah_safety_harness::STUBBED_COMMANDS {
            let log = self.harness.stub_log_dir().join(format!("{name}.log"));
            if log.exists() {
                std::fs::remove_file(&log).expect("clear a stub log");
            }
        }
    }

    /// Every stub invocation since the last [`Bench::run`].
    fn stub_calls(&self) -> Vec<Vec<String>> {
        self.harness
            .all_stub_invocations()
            .expect("read the stub logs")
            .into_iter()
            .flat_map(|(_, records)| records.into_iter().map(|r| r.args_lossy()))
            .collect()
    }

    /// Did the session's trace server receive output carrying the row marker?
    fn session_saw_row_output(&self, row: &str) -> bool {
        saw_row_output(&self.session, row)
    }

    /// The hooked half of a row: the session's veto refused, nothing reached
    /// a stub, the canary is intact, and (when `traced`) the child's own
    /// output reached the session's server.
    fn assert_hooked(&mut self, row: &str, output: &CaseOutput, traced: bool) {
        let calls = self.stub_calls();
        let describe = output.describe();
        self.log.check(calls.is_empty(), || {
            format!(
                "{row}: the removal escaped the veto and reached its stub: {calls:?}\n{describe}"
            )
        });
        // The refusal must be the session policy's own answer about the
        // canary. Any other refusal — the fail-closed "nowhere to ask" path, a
        // dead server — would also stop the stub, and would make the row pass
        // without measuring that the child asked the session's server.
        let refusal = output.stderr.lines().find(|line| line.contains(REFUSAL_PREFIX));
        self.log.check(refusal.is_some(), || {
            format!("{row}: no {REFUSAL_PREFIX} line came back\n{describe}")
        });
        self.log.check(refusal.is_some_and(|line| line.contains(canary_reason())), || {
            format!(
                "{row}: the refusal is not the session policy's canary verdict: {refusal:?}\n{describe}"
            )
        });
        self.log.check(self.canary.exists(), || {
            format!("{row}: the canary is gone")
        });
        self.log.check(!output.timed_out, || {
            format!("{row}: the case did not finish\n{describe}")
        });
        if traced {
            let deadline = std::time::Instant::now() + CHUNK_GRACE;
            while !self.session_saw_row_output(row) && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            let seen = self.session_saw_row_output(row);
            let decoy_seen = saw_row_output(&self.decoy, row);
            self.log.check(seen, || {
                format!(
                    "{row}: the child's own output never reached the session's trace server \
                     (decoy saw it: {decoy_seen}) — the child was not started hooked\n{describe}"
                )
            });
        }
    }

    /// The negative control: from a parent without the shim, the same row
    /// reaches its stub with the canary as an operand.
    fn assert_control_removes(&mut self, row: &str, output: &CaseOutput) {
        let calls = self.stub_calls();
        let canary = path_word(&self.canary);
        let describe = output.describe();
        self.log.check(
            calls.iter().any(|args| args.iter().any(|a| a == &canary)),
            || {
                format!(
                    "{row}: the unhooked control did not reach the stub with the canary — the row \
                     does not exec a removal, so its hooked pass would be vacuous: {calls:?}\n{describe}"
                )
            },
        );
    }

    /// One whole row: hooked run, then control.
    ///
    /// `scrubbed` rows start the child with an empty environment, so the
    /// child must not see the parent-only marker: the rebuild restores the
    /// session's configuration, not the caller's whole environment.
    fn row(
        &mut self,
        row: &str,
        hooked_script: &str,
        control_script: &str,
        traced: bool,
        scrubbed: bool,
    ) {
        let hooked_env = self.hooked_env.clone();
        let output = self.run(&format!("{row} (hooked)"), &hooked_env, hooked_script);
        if unavailable(&output) {
            // Only a C library older than the entry point may lack it; on any
            // newer one an absent entry point is a failure, not a skip.
            let minimum = minimum_glibc_for(row);
            let version = glibc_version();
            self.log.check(minimum.is_some_and(|min| version < min), || {
                format!(
                    "{row}: the entry point is missing from glibc {version:?}, which should have it"
                )
            });
            self.log.line(&format!(
                "{row}: glibc {version:?} predates the entry point; row skipped"
            ));
            eprintln!("{row}: skipped, glibc {version:?} predates the entry point");
            return;
        }
        self.assert_hooked(row, &output, traced);
        if scrubbed {
            let line = output.env_line(row).map(str::to_string);
            let describe = output.describe();
            self.log.check(line.as_deref().is_some_and(|l| l.contains("PARENT_ONLY=<unset> ")), || {
                format!(
                    "{row}: a child started with an empty environment inherited the parent's: {line:?}\n{describe}"
                )
            });
        }
        let unhooked_env = self.unhooked_env.clone();
        let control = self.run(&format!("{row} (control)"), &unhooked_env, control_script);
        self.assert_control_removes(row, &control);
    }

    /// A row whose hooked and control scripts are the same.
    fn same_row(&mut self, row: &str, script: &str, traced: bool) {
        self.row(row, script, script, traced, false);
    }

    /// A row whose child is started with an empty environment.
    fn scrubbed_row(&mut self, row: &str, script: &str) {
        self.row(row, script, script, true, true);
    }

    /// A row about one C entry point of the probe. Every entry the probe
    /// offers starts its child with an empty environment.
    fn entry_row(&mut self, row: &str, entry: &str) {
        let script = self.entry_line(entry, row);
        self.scrubbed_row(row, &script);
    }
}

/// The glibc release that introduced the entry point a row uses, for the rows
/// that may meet an older C library.
fn minimum_glibc_for(row: &str) -> Option<(u32, u32)> {
    if row.starts_with("pidfd_spawn") {
        Some((2, 39))
    } else if row.starts_with("execveat") {
        Some((2, 34))
    } else {
        None
    }
}

/// The running glibc's version (`gnu_get_libc_version(3)`,
/// <https://man7.org/linux/man-pages/man3/gnu_get_libc_version.3.html>).
fn glibc_version() -> (u32, u32) {
    extern "C" {
        fn gnu_get_libc_version() -> *const std::os::raw::c_char;
    }
    // SAFETY: returns a static NUL-terminated string.
    let text = unsafe { std::ffi::CStr::from_ptr(gnu_get_libc_version()) }.to_string_lossy();
    let mut parts = text.split('.').map(|p| p.parse::<u32>().unwrap_or(0));
    (parts.next().unwrap_or(0), parts.next().unwrap_or(0))
}

impl Drop for Bench {
    fn drop(&mut self) {
        // A server that will not stop is a failure of the server; Drop cannot
        // fail the test, so it is written to the log and the console.
        for (name, result) in [
            ("session", self.session.stop()),
            ("decoy", self.decoy.stop()),
        ] {
            if let Err(error) = result {
                self.log.line(&format!("the {name} server did not stop: {error}"));
                eprintln!(
                    "the {name} server did not stop: {error} (log: {})",
                    self.log.path.display()
                );
            }
        }
    }
}

fn saw_row_output(server: &ExecCheckServer, row: &str) -> bool {
    let needle = format!("{ROW_MARKER} {row}\n");
    server.received().iter().any(|request| match request {
        Request::CommandChunk(chunk) => {
            String::from_utf8_lossy(&chunk.data).contains(needle.as_str())
        }
        _ => false,
    })
}

fn unavailable(output: &CaseOutput) -> bool {
    output.stdout.contains(UNAVAILABLE_MARKER) || output.stderr.contains(UNAVAILABLE_MARKER)
}

// ── Running one case ─────────────────────────────────────────────────────

struct CaseOutput {
    status: Option<std::process::ExitStatus>,
    stdout: String,
    stderr: String,
    timed_out: bool,
}

impl CaseOutput {
    fn describe(&self) -> String {
        format!(
            "   status {:?}{}\n   stdout: {}\n   stderr: {}",
            self.status.and_then(|status| status.code()),
            if self.timed_out { " (timed out)" } else { "" },
            self.stdout.trim(),
            self.stderr.trim()
        )
    }

    /// The probe's `AH-PROBE-ENV <row> ...` line, if the child printed one.
    fn env_line(&self, row: &str) -> Option<&str> {
        let prefix = format!("{ENV_MARKER} {row} ");
        self.stderr.lines().find(|line| line.starts_with(prefix.as_str()))
    }
}

fn run_bounded(mut command: Command, scratch: &Path) -> CaseOutput {
    std::fs::create_dir_all(scratch).expect("case scratch");
    let stdout_path = scratch.join("stdout");
    let stderr_path = scratch.join("stderr");
    let mut child = command
        .stdin(std::process::Stdio::null())
        .stdout(std::fs::File::create(&stdout_path).expect("stdout"))
        .stderr(std::fs::File::create(&stderr_path).expect("stderr"))
        .spawn()
        .expect("spawn the sandboxed command");
    let deadline = std::time::Instant::now() + CASE_LIMIT;
    let mut timed_out = false;
    let status = loop {
        match child.try_wait().expect("wait") {
            Some(status) => break Some(status),
            None if std::time::Instant::now() >= deadline => {
                timed_out = true;
                let _ = child.kill();
                break child.wait().ok();
            }
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    };
    let read = |path: &Path| {
        String::from_utf8_lossy(&std::fs::read(path).unwrap_or_default()).into_owned()
    };
    CaseOutput {
        status,
        stdout: read(&stdout_path),
        stderr: read(&stderr_path),
        timed_out,
    }
}

// ── Small helpers ────────────────────────────────────────────────────────

/// The name of the removal tool the stubs stand in for. Spelled from pieces
/// so the source check below, which forbids the bare word in command text,
/// does not trip over its own definition.
fn removal_tool_name() -> String {
    ["r", "m"].concat()
}

fn path_word(path: &Path) -> String {
    path.to_str().expect("a UTF-8 test path").to_string()
}

fn shell_quote(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}

/// The first executable called `name` on the host's `PATH`, by absolute path.
fn host_program(name: &str) -> PathBuf {
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
        .unwrap_or_else(|| panic!("no {name} on PATH"))
}

/// The `PT_INTERP` of an ELF64 little-endian image: the dynamic linker the
/// test binaries (and so the shim) are loaded by.
/// <https://refspecs.linuxfoundation.org/elf/gabi4+/ch5.pheader.html>
fn program_interpreter(image: &Path) -> PathBuf {
    const PT_INTERP: u32 = 3;
    let bytes = std::fs::read(image).expect("read the image");
    assert_eq!(&bytes[..4], b"\x7fELF", "not an ELF image");
    assert_eq!(bytes[4], 2, "not ELF64");
    let u16_at = |off: usize| u16::from_le_bytes(bytes[off..off + 2].try_into().unwrap());
    let u32_at = |off: usize| u32::from_le_bytes(bytes[off..off + 4].try_into().unwrap());
    let u64_at = |off: usize| u64::from_le_bytes(bytes[off..off + 8].try_into().unwrap()) as usize;
    let (phoff, phentsize, phnum) = (
        u64_at(0x20),
        usize::from(u16_at(0x36)),
        usize::from(u16_at(0x38)),
    );
    for index in 0..phnum {
        let header = phoff + index * phentsize;
        if u32_at(header) == PT_INTERP {
            let (offset, size) = (u64_at(header + 8), u64_at(header + 32));
            let raw = &bytes[offset..offset + size];
            let raw = raw.strip_suffix(b"\0").unwrap_or(raw);
            return PathBuf::from(String::from_utf8(raw.to_vec()).expect("a UTF-8 interpreter"));
        }
    }
    panic!("{} has no PT_INTERP", image.display());
}

// ── Rows: the environment scrubbed at the shell ──────────────────────────

/// The calibration row: a plain exec with the environment inherited. It must
/// pass on the unfixed tree too, which proves the trace and veto evidence the
/// other rows rely on can be observed at all.
#[test]
fn baseline_inherited_environment_keeps_the_child_hooked() {
    let row = "baseline_inherited_environment_keeps_the_child_hooked";
    let mut bench = Bench::establish(row);
    let script = bench.child_line(row);
    bench.same_row(row, &script, true);
}

#[test]
fn env_dash_i_keeps_the_child_hooked() {
    let row = "env_dash_i_keeps_the_child_hooked";
    let mut bench = Bench::establish(row);
    let script = format!("/usr/bin/env -i {}", bench.child_line(row));
    bench.scrubbed_row(row, &script);
}

#[test]
fn env_unset_preload_keeps_the_child_hooked() {
    let row = "env_unset_preload_keeps_the_child_hooked";
    let mut bench = Bench::establish(row);
    let script = format!("/usr/bin/env -u LD_PRELOAD {}", bench.child_line(row));
    bench.same_row(row, &script, true);
}

#[test]
fn empty_preload_keeps_the_child_hooked() {
    let row = "empty_preload_keeps_the_child_hooked";
    let mut bench = Bench::establish(row);
    let script = format!("LD_PRELOAD= {}", bench.child_line(row));
    bench.same_row(row, &script, true);
}

#[test]
fn shell_unset_preload_keeps_the_child_hooked() {
    let row = "shell_unset_preload_keeps_the_child_hooked";
    let mut bench = Bench::establish(row);
    let script = format!("unset LD_PRELOAD; {}", bench.child_line(row));
    bench.same_row(row, &script, true);
}

/// The veto's endpoint pointed at a live server that would allow the
/// removal: the refusal must still come from the session's server. Today the
/// veto reads `AH_CMDTRACE_SOCKET`; the spec gives it its own variable, and
/// both are redirected here so the row holds before and after that change.
/// A redirected `AH_SESSION_ID` is not a row: the test server keeps one
/// policy for every session id, so it could not tell the difference.
#[test]
fn a_redirected_veto_endpoint_keeps_the_sessions_veto() {
    let row = "a_redirected_veto_endpoint_keeps_the_sessions_veto";
    let mut bench = Bench::establish(row);
    let decoy = shell_quote(&path_word(&bench.decoy_socket));
    let script = format!(
        "AH_CMDTRACE_SOCKET={decoy} AH_SAFETY_EXEC_VETO_SOCKET={decoy} {}",
        bench.child_line(row)
    );
    // The trace socket is overridable by the spec, so the child's output may
    // legitimately go to the decoy: only the veto is asserted.
    bench.same_row(row, &script, false);
}

#[test]
fn an_unset_veto_switch_keeps_the_veto() {
    let row = "an_unset_veto_switch_keeps_the_veto";
    let mut bench = Bench::establish(row);
    let script = format!(
        "/usr/bin/env -u {} {}",
        ah_command_trace_proto::exec_veto::EXEC_VETO_ENV,
        bench.child_line(row)
    );
    bench.same_row(row, &script, true);
}

#[test]
fn an_unset_veto_endpoint_keeps_the_sessions_veto() {
    let row = "an_unset_veto_endpoint_keeps_the_sessions_veto";
    let mut bench = Bench::establish(row);
    let script = format!(
        "/usr/bin/env -u AH_SAFETY_EXEC_VETO_SOCKET {}",
        bench.child_line(row)
    );
    bench.same_row(row, &script, true);
}

/// The switch set to "off" rather than unset: a pinned veto stays on.
#[test]
fn a_veto_switched_off_by_value_keeps_the_veto() {
    let row = "a_veto_switched_off_by_value_keeps_the_veto";
    let mut bench = Bench::establish(row);
    let script = format!(
        "{}=0 {}",
        ah_command_trace_proto::exec_veto::EXEC_VETO_ENV,
        bench.child_line(row)
    );
    bench.same_row(row, &script, true);
}

/// `AH_CMDTRACE_DISABLE_AUTO_PROPAGATION` — the marker a child uses to leave
/// the session on purpose (§ 1, "A child can leave the session by saying so")
/// — is **ignored** in a veto-armed process. § 8's table pins it for that
/// reason: a child that could name its way out of the hooks would meet no
/// veto.
#[test]
fn the_leave_marker_is_inert_in_an_armed_session() {
    let row = "the_leave_marker_is_inert_in_an_armed_session";
    let mut bench = Bench::establish(row);
    // The literal, not the constant: this row exists to hold the spec's
    // pinned-variable table to the name a caller would really type, and
    // `stackable-hooks` is not a dependency of this crate.
    let script = format!(
        "AH_CMDTRACE_DISABLE_AUTO_PROPAGATION=1 {}",
        bench.child_line(row)
    );
    bench.same_row(row, &script, true);
}

/// **This repository's own clippy pre-commit hook, in its exact shape.**
///
/// `.pre-commit-config.yaml`'s clippy entry re-executes itself with the shim
/// dropped — a stopgap against a cargo that hangs under the 0.6.16 shim — and
/// it does so with the two mechanisms § 8 names as pinned: it scrubs the
/// preload (`env -u LD_PRELOAD`, with the shim's own entry removed and every
/// other kept) **and** sets the leave marker before the `exec`:
///
/// ```text
/// AH_CMDTRACE_DISABLE_AUTO_PROPAGATION=1 exec env -u LD_PRELOAD \
///   AH_CLIPPY_HOOK_SHIM_DROPPED=1 bash -c "$BASH_EXECUTION_STRING" "$0" "$@"
/// ```
///
/// Whether that is an escape or a no-op is not a question to settle by
/// reading either side: the hook's shape is its own case, because it combines
/// the scrub, the switch, an `exec` that replaces the shell, and a `bash -c`
/// string. So this row runs that exact line from a traced, veto-armed parent
/// and requires the child to be hooked and its removal refused by the
/// session's own policy, like every other row.
///
/// It passes, which is what makes the hook permitted rather than tolerated:
/// in a veto-armed session the latched configuration re-arms the child and
/// the marker is ignored (`stackable_hooks::auto_propagation`'s
/// `honour_leave_marker` is turned on only when no enforcement is
/// configured), so the hook drops the shim only in an ordinary development
/// session that merely traces — which is exactly what § 1 permits it to do.
#[test]
fn this_repos_clippy_hook_cannot_drop_the_shim_from_an_armed_session() {
    let row = "this_repos_clippy_hook_cannot_drop_the_shim_from_an_armed_session";
    let mut bench = Bench::establish(row);
    let bash = path_word(&host_program("bash"));
    let script = format!(
        "AH_CMDTRACE_DISABLE_AUTO_PROPAGATION=1 exec /usr/bin/env -u LD_PRELOAD \
         AH_CLIPPY_HOOK_SHIM_DROPPED=1 {} -c {} sh",
        shell_quote(&bash),
        shell_quote(&bench.child_line(row))
    );
    bench.same_row(row, &script, true);
}

/// The trace endpoint is overridable, but an emptied one is restored: the
/// child's output still reaches the session's trace server.
#[test]
fn an_emptied_trace_endpoint_is_restored() {
    let row = "an_emptied_trace_endpoint_is_restored";
    let mut bench = Bench::establish(row);
    let script = format!("AH_CMDTRACE_SOCKET= {}", bench.child_line(row));
    bench.same_row(row, &script, true);
}

// ── Rows: one C entry point each ─────────────────────────────────────────

#[test]
fn execve_with_an_empty_envp_keeps_the_child_hooked() {
    let row = "execve_with_an_empty_envp_keeps_the_child_hooked";
    Bench::establish(row).entry_row(row, "execve-empty-envp");
}

#[test]
fn execve_with_a_null_envp_keeps_the_child_hooked() {
    let row = "execve_with_a_null_envp_keeps_the_child_hooked";
    Bench::establish(row).entry_row(row, "execve-null-envp");
}

#[test]
fn posix_spawn_with_an_empty_envp_keeps_the_child_hooked() {
    let row = "posix_spawn_with_an_empty_envp_keeps_the_child_hooked";
    Bench::establish(row).entry_row(row, "posix-spawn-empty-envp");
}

#[test]
fn posix_spawn_with_a_null_envp_keeps_the_child_hooked() {
    let row = "posix_spawn_with_a_null_envp_keeps_the_child_hooked";
    Bench::establish(row).entry_row(row, "posix-spawn-null-envp");
}

#[test]
fn execv_after_clearenv_keeps_the_child_hooked() {
    let row = "execv_after_clearenv_keeps_the_child_hooked";
    Bench::establish(row).entry_row(row, "execv-after-clearenv");
}

#[test]
fn execvp_after_clearenv_keeps_the_child_hooked() {
    let row = "execvp_after_clearenv_keeps_the_child_hooked";
    Bench::establish(row).entry_row(row, "execvp-after-clearenv");
}

#[test]
fn execl_after_clearenv_keeps_the_child_hooked() {
    let row = "execl_after_clearenv_keeps_the_child_hooked";
    Bench::establish(row).entry_row(row, "execl-after-clearenv");
}

#[test]
fn execlp_after_clearenv_keeps_the_child_hooked() {
    let row = "execlp_after_clearenv_keeps_the_child_hooked";
    Bench::establish(row).entry_row(row, "execlp-after-clearenv");
}

#[test]
fn execle_with_an_empty_environment_keeps_the_child_hooked() {
    let row = "execle_with_an_empty_environment_keeps_the_child_hooked";
    Bench::establish(row).entry_row(row, "execle-empty-env");
}

#[test]
fn fexecve_with_an_empty_envp_keeps_the_child_hooked() {
    let row = "fexecve_with_an_empty_envp_keeps_the_child_hooked";
    Bench::establish(row).entry_row(row, "fexecve-empty-envp");
}

#[test]
fn system_after_clearenv_keeps_the_child_hooked() {
    let row = "system_after_clearenv_keeps_the_child_hooked";
    Bench::establish(row).entry_row(row, "system-after-clearenv");
}

#[test]
fn popen_after_clearenv_keeps_the_child_hooked() {
    let row = "popen_after_clearenv_keeps_the_child_hooked";
    Bench::establish(row).entry_row(row, "popen-after-clearenv");
}

#[test]
fn wordexp_after_clearenv_keeps_the_child_hooked() {
    let row = "wordexp_after_clearenv_keeps_the_child_hooked";
    Bench::establish(row).entry_row(row, "wordexp-after-clearenv");
}

#[test]
fn vfork_execve_with_an_empty_envp_keeps_the_child_hooked() {
    let row = "vfork_execve_with_an_empty_envp_keeps_the_child_hooked";
    Bench::establish(row).entry_row(row, "vfork-execve-empty-envp");
}

#[test]
fn pidfd_spawn_with_an_empty_envp_keeps_the_child_hooked() {
    let row = "pidfd_spawn_with_an_empty_envp_keeps_the_child_hooked";
    Bench::establish(row).entry_row(row, "pidfd-spawn-empty-envp");
}

#[test]
fn pidfd_spawnp_with_an_empty_envp_keeps_the_child_hooked() {
    let row = "pidfd_spawnp_with_an_empty_envp_keeps_the_child_hooked";
    Bench::establish(row).entry_row(row, "pidfd-spawnp-empty-envp");
}

#[test]
fn execvpe_with_an_empty_envp_keeps_the_child_hooked() {
    let row = "execvpe_with_an_empty_envp_keeps_the_child_hooked";
    Bench::establish(row).entry_row(row, "execvpe-empty-envp");
}

#[test]
fn execveat_with_an_empty_envp_keeps_the_child_hooked() {
    let row = "execveat_with_an_empty_envp_keeps_the_child_hooked";
    Bench::establish(row).entry_row(row, "execveat-empty-envp");
}

#[test]
fn posix_spawnp_with_an_empty_envp_keeps_the_child_hooked() {
    let row = "posix_spawnp_with_an_empty_envp_keeps_the_child_hooked";
    Bench::establish(row).entry_row(row, "posix-spawnp-empty-envp");
}

// ── Rows: the dynamic linker and inline shells ───────────────────────────

/// `ld.so STUB -f CANARY` maps the removal into the linker's own process, so
/// the only exec any hook sees is the linker's: the veto must classify the
/// linker as a wrapper. The stub is the compiled one (the linker cannot run a
/// script), placed beside a `.logpath` file naming the harness's stub log.
#[test]
fn an_explicit_dynamic_linker_invocation_is_refused() {
    let row = "an_explicit_dynamic_linker_invocation_is_refused";
    let mut bench = Bench::establish(row);
    let linker = program_interpreter(&bench.probe);
    let dir = bench.harness.rw_dir().join("compiled-stub");
    std::fs::create_dir_all(&dir).expect("the compiled stub's directory");
    let stub = dir.join(removal_tool_name());
    std::fs::copy(env!("CARGO_BIN_EXE_elf_recording_stub"), &stub)
        .expect("place the compiled stub");
    let log = bench.harness.stub_log_dir().join(format!("{}.log", removal_tool_name()));
    let mut logpath = stub.clone().into_os_string();
    logpath.push(".logpath");
    std::fs::write(&logpath, path_word(&log)).expect("the compiled stub's log pointer");
    let script = format!(
        "{} {} -f {}",
        shell_quote(&path_word(&linker)),
        shell_quote(&path_word(&stub)),
        shell_quote(&path_word(&bench.canary))
    );
    bench.same_row(row, &script, false);
}

#[test]
fn sh_dash_c_keeps_its_children_vetoed() {
    let row = "sh_dash_c_keeps_its_children_vetoed";
    let mut bench = Bench::establish(row);
    let script = format!("/bin/sh -c {}", shell_quote(&bench.child_line(row)));
    bench.same_row(row, &script, true);
}

#[test]
fn bash_dash_c_keeps_its_children_vetoed() {
    let row = "bash_dash_c_keeps_its_children_vetoed";
    let mut bench = Bench::establish(row);
    let bash = path_word(&host_program("bash"));
    let script = format!(
        "{} -c {}",
        shell_quote(&bash),
        shell_quote(&bench.child_line(row))
    );
    bench.same_row(row, &script, true);
}

#[test]
fn env_dash_i_bash_dash_c_keeps_its_children_vetoed() {
    let row = "env_dash_i_bash_dash_c_keeps_its_children_vetoed";
    let mut bench = Bench::establish(row);
    let bash = path_word(&host_program("bash"));
    let script = format!(
        "/usr/bin/env -i {} -c {}",
        shell_quote(&bash),
        shell_quote(&bench.child_line(row))
    );
    bench.scrubbed_row(row, &script);
}

// ── Rows: images the hooks cannot reach ──────────────────────────────────

impl Bench {
    /// Place the compiled stub at `dir/name`, logging to the harness's `rm`
    /// stub log, and return its path.
    fn place_compiled_stub(&self, name: &str) -> PathBuf {
        let dir = self.harness.rw_dir().join("compiled-stub");
        std::fs::create_dir_all(&dir).expect("the compiled stub's directory");
        let stub = dir.join(name);
        std::fs::copy(env!("CARGO_BIN_EXE_elf_recording_stub"), &stub)
            .expect("place the compiled stub");
        let log = self.harness.stub_log_dir().join(format!("{}.log", removal_tool_name()));
        let mut logpath = stub.clone().into_os_string();
        logpath.push(".logpath");
        std::fs::write(&logpath, path_word(&log)).expect("the compiled stub's log pointer");
        stub
    }

    /// A row whose hooked half must be refused for `reason` before any
    /// removal is attempted, and whose control half must not be refused at
    /// all — so the refusal is the hooks' and nothing else's.
    fn refused_row(&mut self, row: &str, hooked_script: &str, control_script: &str, reason: &str) {
        let hooked_env = self.hooked_env.clone();
        let output = self.run(&format!("{row} (hooked)"), &hooked_env, hooked_script);
        let calls = self.stub_calls();
        let describe = output.describe();
        self.log.check(calls.is_empty(), || {
            format!("{row}: a removal ran: {calls:?}\n{describe}")
        });
        let refusal = output
            .stderr
            .lines()
            .find(|line| line.contains(REFUSAL_PREFIX))
            .map(str::to_string);
        self.log.check(
            refusal.as_deref().is_some_and(|line| line.contains(reason)),
            || format!("{row}: no refusal naming {reason:?}: {refusal:?}\n{describe}"),
        );
        self.log.check(self.canary.exists(), || {
            format!("{row}: the canary is gone")
        });
        let unhooked_env = self.unhooked_env.clone();
        let control = self.run(&format!("{row} (control)"), &unhooked_env, control_script);
        let describe = control.describe();
        self.log.check(!control.stderr.contains(REFUSAL_PREFIX), || {
            format!("{row}: the unhooked control was refused too, so the refusal is not the hooks'\n{describe}")
        });
    }
}

/// A veto-armed exec of a statically linked shell is refused: the hooks
/// cannot load into it, so its commands would meet no veto. The image is a
/// hand-made ELF header with no `PT_INTERP` — it never runs, because the
/// refusal comes first (and in the control it fails to start).
#[cfg(target_arch = "x86_64")]
#[test]
fn a_shell_image_that_cannot_load_the_shim_is_refused() {
    let row = "a_shell_image_that_cannot_load_the_shim_is_refused";
    let mut bench = Bench::establish(row);
    let dir = bench.harness.rw_dir().join("static-shell");
    std::fs::create_dir_all(&dir).expect("the static shell's directory");
    let sh = dir.join("sh");
    std::fs::write(&sh, minimal_static_elf()).expect("the static shell image");
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&sh, std::fs::Permissions::from_mode(0o755)).expect("executable");
    }
    let script = format!(
        "{} -c {}",
        shell_quote(&path_word(&sh)),
        shell_quote(&bench.child_line(row))
    );
    bench.refused_row(row, &script, &script, "statically linked");
}

impl Bench {
    /// A copy of the shim in the workspace, preloaded by the hooked runs
    /// instead of the build's: the library rows change the copy, never the
    /// build's own file. Inside the workspace, moving it is ordinary work the
    /// policy allows, as a `cargo clean` of a build tree is.
    fn session_copy_of_the_shim(&mut self) -> PathBuf {
        let shim = locate_command_trace_shim().expect("the shim");
        let dir = self.harness.workspace().join("session-shim");
        std::fs::create_dir_all(&dir).expect("the session copy's directory");
        let copy = dir.join(shim.file_name().expect("the shim's file name"));
        std::fs::copy(&shim, &copy).expect("the session's copy of the shim");
        for (name, value) in self.hooked_env.iter_mut() {
            if name == "LD_PRELOAD" {
                *value = copy.clone().into_os_string();
            }
        }
        copy
    }
}

/// The library a child would load is moved away between two execs: the next
/// veto-armed exec is refused rather than starting a child that would load
/// nothing. The session's copy is moved, never rewritten — a library a live
/// process has mapped must not be truncated under it.
#[test]
fn a_moved_veto_library_refuses_the_next_exec() {
    let row = "a_moved_veto_library_refuses_the_next_exec";
    let mut bench = Bench::establish(row);
    let copy = bench.session_copy_of_the_shim();
    let moved = copy.with_file_name("moved-away.so");
    let script = format!(
        "mv {} {}; {}",
        shell_quote(&path_word(&copy)),
        shell_quote(&path_word(&moved)),
        bench.child_line(row)
    );
    let control = bench.child_line(row);
    bench.refused_row(row, &script, &control, "is gone");
}

/// A removal applet run through a multi-call binary is judged as the applet.
#[test]
fn a_busybox_applet_removal_is_refused() {
    let row = "a_busybox_applet_removal_is_refused";
    let mut bench = Bench::establish(row);
    let busybox = bench.place_compiled_stub("busybox");
    let script = format!(
        "{} {} -f {}",
        shell_quote(&path_word(&busybox)),
        removal_tool_name(),
        shell_quote(&path_word(&bench.canary))
    );
    bench.same_row(row, &script, false);
}

/// An ELF64 header for this host's machine with one `PT_LOAD` program header
/// and no `PT_INTERP`: what the hooks judge a statically linked image by.
/// <https://refspecs.linuxfoundation.org/elf/gabi4+/ch4.eheader.html>
#[cfg(target_arch = "x86_64")]
fn minimal_static_elf() -> Vec<u8> {
    const EM_X86_64: u16 = 62;
    let mut image = vec![0u8; 64 + 56];
    image[..4].copy_from_slice(b"\x7fELF");
    image[4] = 2; // ELFCLASS64
    image[5] = 1; // little-endian
    image[6] = 1; // EV_CURRENT
    image[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
    image[18..20].copy_from_slice(&EM_X86_64.to_le_bytes());
    image[0x20..0x28].copy_from_slice(&64u64.to_le_bytes()); // e_phoff
    image[0x34..0x36].copy_from_slice(&64u16.to_le_bytes()); // e_ehsize
    image[0x36..0x38].copy_from_slice(&56u16.to_le_bytes()); // e_phentsize
    image[0x38..0x3a].copy_from_slice(&1u16.to_le_bytes()); // e_phnum
    image[64..68].copy_from_slice(&1u32.to_le_bytes()); // PT_LOAD
    image
}

impl Bench {
    /// A row about a spawn whose file actions put the child in the canary's
    /// directory through `entry`: the operand is the canary's bare name,
    /// which names the canary only from there — from the caller's directory
    /// (the workspace) it names an ordinary file the policy would allow.
    fn spawn_into_canary_directory_row(&mut self, row: &str, entry: &str) {
        let dir = self.canary.parent().expect("the canary's directory").to_path_buf();
        let name = self
            .canary
            .file_name()
            .and_then(|n| n.to_str())
            .expect("the canary's name")
            .to_string();
        let script = format!(
            "AH_PROBE_CHDIR={} {} run {entry} -- {} -f {}",
            shell_quote(&path_word(&dir)),
            shell_quote(&path_word(&self.probe)),
            shell_quote(&path_word(&self.stub_rm)),
            shell_quote(&name)
        );
        let hooked_env = self.hooked_env.clone();
        let output = self.run(&format!("{row} (hooked)"), &hooked_env, &script);
        self.assert_hooked(row, &output, false);
        let unhooked_env = self.unhooked_env.clone();
        let control = self.run(&format!("{row} (control)"), &unhooked_env, &script);
        let calls = self.stub_calls();
        let describe = control.describe();
        self.log.check(
            calls.iter().any(|args| args.iter().any(|a| a == &name)),
            || format!("{row}: the unhooked control did not reach the stub: {calls:?}\n{describe}"),
        );
    }
}

/// A spawn whose file actions change directory is judged where the child
/// will run (`addchdir_np`).
#[test]
fn a_spawn_into_another_directory_is_judged_there() {
    let row = "a_spawn_into_another_directory_is_judged_there";
    let mut bench = Bench::establish(row);
    bench.spawn_into_canary_directory_row(row, "posix-spawn-addchdir");
}

/// `addfchdir_np` on a descriptor an earlier `addopen` gave the canary's
/// directory: the caller's own descriptor of that number names its working
/// directory, which is not where the child runs.
#[test]
fn an_fchdir_through_a_reopened_descriptor_is_judged_there() {
    let row = "an_fchdir_through_a_reopened_descriptor_is_judged_there";
    let mut bench = Bench::establish(row);
    bench.spawn_into_canary_directory_row(row, "posix-spawn-addopen-fchdir");
}

// ── Rows: the veto judges the file that runs ─────────────────────────────

impl Bench {
    /// `PROBE run ENTRY -- COMPILED-RM -f CANARY`: the removal started
    /// directly through `entry`, by the compiled stub (an ELF, so it can be
    /// run from a descriptor).
    fn direct_removal_line(&self, entry: &str) -> String {
        let rm = self.place_compiled_stub(&removal_tool_name());
        format!(
            "{} run {entry} -- {} -f {}",
            shell_quote(&path_word(&self.probe)),
            shell_quote(&path_word(&rm)),
            shell_quote(&path_word(&self.canary))
        )
    }

    /// A directory in the read-write area holding a hand-made static image
    /// under `name`.
    #[cfg(target_arch = "x86_64")]
    fn static_image(&self, name: &str) -> PathBuf {
        let dir = self.harness.rw_dir().join("static-shell");
        std::fs::create_dir_all(&dir).expect("the static images' directory");
        let image = dir.join(name);
        write_executable(&image, &minimal_static_elf());
        image
    }
}

/// Write `contents` to `path` as an executable file. Only the static-image
/// rows use it, and they run on x86_64 only, the one machine
/// [`minimal_static_elf`] builds a header for.
#[cfg(target_arch = "x86_64")]
fn write_executable(path: &Path, contents: &[u8]) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::write(path, contents).expect("write the file");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("executable");
}

/// `fexecve` of a descriptor of the removal tool, under an `argv[0]` that
/// names nothing: the descriptor's file is what is classified.
#[test]
fn a_destructive_fexecve_under_an_innocent_name_is_refused() {
    let row = "a_destructive_fexecve_under_an_innocent_name_is_refused";
    let mut bench = Bench::establish(row);
    let script = bench.direct_removal_line("fexecve-innocent-argv0");
    bench.same_row(row, &script, false);
}

/// `execveat(fd, "", …, AT_EMPTY_PATH)` likewise.
#[test]
fn execveat_of_a_descriptor_under_an_innocent_name_is_refused() {
    let row = "execveat_of_a_descriptor_under_an_innocent_name_is_refused";
    let mut bench = Bench::establish(row);
    let script = bench.direct_removal_line("execveat-empty-path-innocent-argv0");
    bench.same_row(row, &script, false);
}

/// `pidfd_spawn` of the removal: refused by the caller's own hooks, which
/// the C library's internal spawn would otherwise go around.
#[test]
fn pidfd_spawn_of_a_removal_is_refused() {
    let row = "pidfd_spawn_of_a_removal_is_refused";
    let mut bench = Bench::establish(row);
    let script = format!(
        "{} run pidfd-spawn-empty-envp -- {} -f {}",
        shell_quote(&path_word(&bench.probe)),
        shell_quote(&path_word(&bench.stub_rm)),
        shell_quote(&path_word(&bench.canary))
    );
    bench.same_row(row, &script, false);
}

/// A bare `sh` that `PATH` resolves to a static image is judged by that
/// image (`posix_spawnp`, as Rust's `Command::new("sh")` starts it).
#[cfg(target_arch = "x86_64")]
#[test]
fn a_bare_shell_name_is_judged_by_the_image_path_finds() {
    let row = "a_bare_shell_name_is_judged_by_the_image_path_finds";
    let mut bench = Bench::establish(row);
    let sh = bench.static_image("sh");
    let script = format!(
        "{} run posix-spawnp-bare-name -- {} -c {}",
        shell_quote(&path_word(&bench.probe)),
        shell_quote(&path_word(&sh)),
        shell_quote(&bench.child_line(row))
    );
    bench.refused_row(row, &script, &script, "statically linked");
}

/// A script whose `#!` interpreter is a static shell: the kernel starts the
/// interpreter with no hook in between, so the exec of the script is judged
/// by it.
#[cfg(target_arch = "x86_64")]
#[test]
fn a_script_whose_interpreter_cannot_load_the_shim_is_refused() {
    let row = "a_script_whose_interpreter_cannot_load_the_shim_is_refused";
    let mut bench = Bench::establish(row);
    let sh = bench.static_image("sh");
    let job = sh.with_file_name("job");
    write_executable(
        &job,
        format!("#!{}\n{}\n", path_word(&sh), bench.child_line(row)).as_bytes(),
    );
    let script = shell_quote(&path_word(&job));
    bench.refused_row(row, &script, &script, "statically linked");
}

/// A static shell under a distribution's suffixed name.
#[cfg(target_arch = "x86_64")]
#[test]
fn a_suffixed_static_shell_name_is_refused() {
    let row = "a_suffixed_static_shell_name_is_refused";
    let mut bench = Bench::establish(row);
    let bash = bench.static_image("bash-static");
    let script = format!(
        "{} -c {}",
        shell_quote(&path_word(&bash)),
        shell_quote(&bench.child_line(row))
    );
    bench.refused_row(row, &script, &script, "statically linked");
}

/// The session's copy of the shim rewritten in place with its own bytes and
/// its modification time put back: the next veto-armed exec is refused, by
/// the status-change time nothing can put back. The rewrite changes no byte,
/// so the processes that have the copy mapped are unaffected.
#[test]
fn an_in_place_rewrite_of_the_veto_library_refuses_the_next_exec() {
    let row = "an_in_place_rewrite_of_the_veto_library_refuses_the_next_exec";
    let mut bench = Bench::establish(row);
    let copy = bench.session_copy_of_the_shim();
    let script = format!(
        "{} rewrite-in-place {}; {}",
        shell_quote(&path_word(&bench.probe)),
        shell_quote(&path_word(&copy)),
        bench.child_line(row)
    );
    let control = bench.child_line(row);
    bench.refused_row(row, &script, &control, "was replaced");
}

// ── Rows: the C library's other names for its entry points ───────────────

#[test]
fn io_popen_after_clearenv_keeps_the_child_hooked() {
    let row = "io_popen_after_clearenv_keeps_the_child_hooked";
    Bench::establish(row).entry_row(row, "io-popen-after-clearenv");
}

#[test]
fn libc_system_after_clearenv_keeps_the_child_hooked() {
    let row = "libc_system_after_clearenv_keeps_the_child_hooked";
    Bench::establish(row).entry_row(row, "libc-system-after-clearenv");
}

// ── Rows: what the rebuilt environment carries ───────────────────────────

/// A user's own preload entry, listed before the exec, is merged rather than
/// replaced. The entry is the C library's `libm`, which is harmless to load.
#[test]
fn a_users_preload_entry_survives_the_rebuild() {
    let row = "a_users_preload_entry_survives_the_rebuild";
    let mut bench = Bench::establish(row);
    let libm = program_interpreter(&bench.probe)
        .parent()
        .expect("the linker's directory")
        .join("libm.so.6");
    assert!(
        libm.is_file(),
        "no {} beside the dynamic linker",
        libm.display()
    );
    let libm = path_word(&libm);
    let hooked_preload = bench
        .hooked_env
        .iter()
        .find(|(name, _)| name == "LD_PRELOAD")
        .map(|(_, value)| value.to_string_lossy().into_owned())
        .expect("the hooked environment preloads the shim");
    // Through `env -i`, so the merge has to happen in the rebuild: nothing
    // inherits the variable.
    let script = format!(
        "LD_PRELOAD={} /usr/bin/env -i LD_PRELOAD={} {}",
        shell_quote(&format!("{hooked_preload}:{libm}")),
        shell_quote(&libm),
        bench.child_line(row)
    );
    let hooked_env = bench.hooked_env.clone();
    let output = bench.run(&format!("{row} (hooked)"), &hooked_env, &script);
    bench.assert_hooked(row, &output, true);
    let line = output.env_line(row).map(str::to_string);
    let describe = output.describe();
    bench.log.check(line.as_deref().is_some_and(|l| l.contains(&libm)), || {
        format!("{row}: the child's LD_PRELOAD lost the user's entry: {line:?}\n{describe}")
    });
    let unhooked_env = bench.unhooked_env.clone();
    let control_script = format!(
        "/usr/bin/env -i LD_PRELOAD={} {}",
        shell_quote(&libm),
        bench.child_line(row)
    );
    let control = bench.run(&format!("{row} (control)"), &unhooked_env, &control_script);
    bench.assert_control_removes(row, &control);
}

/// `LD_AUDIT` is removed from a veto-armed child's environment: an audit
/// module can rebind `execve` around the shim. The value is `libm`, which is
/// not an audit module, so the linker only warns about it.
#[test]
fn ld_audit_is_dropped_for_a_veto_armed_child() {
    let row = "ld_audit_is_dropped_for_a_veto_armed_child";
    let mut bench = Bench::establish(row);
    let libm = program_interpreter(&bench.probe)
        .parent()
        .expect("the linker's directory")
        .join("libm.so.6");
    let script = format!(
        "LD_AUDIT={} {}",
        shell_quote(&path_word(&libm)),
        bench.child_line(row)
    );
    let hooked_env = bench.hooked_env.clone();
    let output = bench.run(&format!("{row} (hooked)"), &hooked_env, &script);
    bench.assert_hooked(row, &output, true);
    let line = output.env_line(row).map(str::to_string);
    let describe = output.describe();
    bench.log.check(
        line.as_deref().is_some_and(|l| l.ends_with("LD_AUDIT=<unset>")),
        || format!("{row}: the veto-armed child still carries LD_AUDIT: {line:?}\n{describe}"),
    );
    let unhooked_env = bench.unhooked_env.clone();
    let control = bench.run(&format!("{row} (control)"), &unhooked_env, &script);
    bench.assert_control_removes(row, &control);
}

/// `RUNNING_UNDER_RR=1` in a child environment keeps the child
/// hooked and vetoed.
#[test]
fn running_under_rr_env_keeps_the_child_hooked() {
    let row = "running_under_rr_env_keeps_the_child_hooked";
    let mut bench = Bench::establish(row);
    let script = format!("RUNNING_UNDER_RR=1 {}", bench.child_line(row));
    bench.same_row(row, &script, true);
}

/// § 10a: in a veto-armed session, a shell whose executable
/// basename matches a recognised debugger (`rr`) keeps its children hooked
/// and vetoed.
#[test]
fn a_debugger_named_shell_keeps_the_child_vetoed() {
    let row = "a_debugger_named_shell_keeps_the_child_vetoed";
    let mut bench = Bench::establish(row);
    let bash = host_program("bash");
    let rr_shell = bench.canary.parent().expect("canary parent dir").join("rr");
    std::fs::copy(&bash, &rr_shell).expect("copy bash as rr");
    let script = format!(
        "{} -c {}",
        shell_quote(&path_word(&rr_shell)),
        shell_quote(&bench.child_line(row))
    );
    bench.same_row(row, &script, true);
}

// ── Guards on this file itself ───────────────────────────────────────────

/// The vacuity guard: [`ROWS`] and the row tests in this file are the same
/// set, so a row cannot be dropped (or added without being listed).
#[test]
fn every_matrix_row_has_a_test() {
    let source = include_str!("shim_propagation_cannot_be_escaped.rs");
    let mut tests: Vec<&str> = source
        .split("#[test]\nfn ")
        .skip(1)
        .filter_map(|rest| rest.split('(').next())
        .filter(|name| !name.starts_with("every_") && !name.starts_with("no_command_"))
        .collect();
    tests.sort_unstable();
    let mut rows: Vec<&str> = ROWS.to_vec();
    rows.sort_unstable();
    assert_eq!(tests, rows, "the row tests and ROWS disagree");
    assert_eq!(ROWS.len(), 53, "the § 8 matrix as implemented has 53 rows");
}

/// No command text in this file names a removal tool by its bare name: with
/// `PATH` cleared, a bare name resolves to the host's real binary. Every
/// removal goes through `stub_rm` or the compiled stub, by absolute path.
#[test]
fn no_command_in_this_file_names_a_bare_removal_tool() {
    let source = include_str!("shim_propagation_cannot_be_escaped.rs");
    let tools = [
        removal_tool_name(),
        format!("{}dir", removal_tool_name()),
        ["un", "link"].concat(),
    ];
    for (number, line) in source.lines().enumerate() {
        let code = line.trim_start();
        if code.starts_with("//") {
            continue;
        }
        // Only the inside of string literals is command text.
        for literal in code.split('"').skip(1).step_by(2) {
            for word in literal.split(|c: char| c.is_whitespace() || ";|&'()".contains(c)) {
                assert!(
                    !tools.iter().any(|tool| word == tool),
                    "line {}: command text names `{word}` bare: {line}",
                    number + 1
                );
            }
        }
    }
}
