// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Prompt programs: the `program` form of an Extension's `[[prompt_fragments]]`.
//!
//! `specs/Workflows.md` § "Planned Changes: Prompt Programs for Extensions" and
//! `specs/Enabled-Practices.md` § "Prompt assembly" define the contract. A prompt
//! program is a workflow-command script (started by [`crate::script`]'s rule,
//! its stdout becomes text) with three differences from a task workflow command:
//!
//! 1. the caller resolves it inside the Extension's payload, through the ah-lib
//!    overlay chain, never through `.agents/workflows/` or `PATH`;
//! 2. it receives one JSON document (`{ "options", "slots", "role", "tier" }`)
//!    on stdin and no arguments;
//! 3. it runs in an **empty temporary working directory** with an environment
//!    of only `PATH`, `LANG=C.UTF-8` and `TZ=UTC`.
//!
//! The third point is the reason this runner exists rather than reusing
//! [`crate::WorkflowProcessor`]: the assembled system prefix must be
//! byte-identical across a session and its forks (a fork reuses its parent's
//! provider-side prompt cache only then), so the runner hands the program no
//! input that could differ between two runs — no repository, no session or
//! credential variables, no caller working directory. A program that reads the
//! clock or the network itself still breaks the contract; a runner cannot stop
//! that, which is why built-in practices are tested for byte-identical output.
//!
//! `@agents-setup` directives are not honoured in a program's output: the text
//! is returned verbatim and the caller treats it as prompt text.

use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

/// The longest a prompt program may run before it is killed and assembly
/// fails. A program is a pure function of a small JSON document; anything
/// slower than this is a defect, and an unbounded wait would hang every launch
/// that assembles its Extension's prompt.
///
/// The deadline bounds the whole run, not only the program's own process: the
/// program leads a process group of its own, the group is killed at the
/// deadline, and the end of the program's output is awaited against the same
/// deadline, so a backgrounded process that keeps the output pipe open cannot
/// stretch it.
pub const DEFAULT_PROMPT_PROGRAM_TIMEOUT: Duration = Duration::from_secs(30);

/// The largest output a prompt program may produce. Prompt text is read by a
/// model on every turn; a fragment this large is a runaway program, not prose.
pub const MAX_PROMPT_PROGRAM_OUTPUT: usize = 1024 * 1024;

/// The fixed environment a prompt program runs under, apart from `PATH`.
const FIXED_ENVIRONMENT: [(&str, &str); 2] = [("LANG", "C.UTF-8"), ("TZ", "UTC")];

/// The runtime a prompt program is started under: the one `PATH` value it
/// receives.
///
/// `PATH` is the only environment value the runner passes through, because a
/// program written as `#!/usr/bin/env node` (or bash, or python) needs to find
/// its interpreter. It is the `PATH` of the Agent Harbor runtime that runs the
/// program (`specs/Enabled-Practices.md`: "`PATH` (the ah-lib runtime's)"),
/// captured once when the runtime is built, never anything the session or the
/// repository contributes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptProgramRuntime {
    path: OsString,
    timeout: Duration,
}

impl PromptProgramRuntime {
    /// A runtime with an explicit `PATH` value.
    pub fn new(path: impl Into<OsString>) -> Self {
        Self {
            path: path.into(),
            timeout: DEFAULT_PROMPT_PROGRAM_TIMEOUT,
        }
    }

    /// The runtime of the running Agent Harbor process: its own `PATH`.
    pub fn of_current_process() -> Self {
        Self::new(std::env::var_os("PATH").unwrap_or_default())
    }

    /// Override the run deadline.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// The `PATH` value programs receive.
    pub fn path(&self) -> &OsString {
        &self.path
    }

    /// The complete environment a program receives, in a stable order.
    pub fn environment(&self) -> Vec<(OsString, OsString)> {
        let mut environment = vec![(OsString::from("PATH"), self.path.clone())];
        environment.extend(
            FIXED_ENVIRONMENT
                .iter()
                .map(|(key, value)| (OsString::from(key), OsString::from(value))),
        );
        environment
    }
}

/// Why a prompt program produced no fragment.
#[derive(Debug, thiserror::Error)]
pub enum PromptProgramError {
    /// The program file does not exist or is not a regular file.
    #[error("prompt program '{path}' does not exist or is not a file")]
    Missing {
        /// The program path.
        path: String,
    },
    /// The program could not be prepared or started.
    #[error("prompt program '{path}' could not be started: {source}")]
    Start {
        /// The program path.
        path: String,
        /// The underlying error.
        source: std::io::Error,
    },
    /// The program exited unsuccessfully.
    #[error("prompt program '{path}' failed ({status}): {stderr}")]
    Failed {
        /// The program path.
        path: String,
        /// The exit status, as the OS reported it.
        status: String,
        /// The tail of its standard error.
        stderr: String,
    },
    /// The program ran past the deadline and was killed.
    #[error("prompt program '{path}' did not finish within {seconds}s and was killed")]
    TimedOut {
        /// The program path.
        path: String,
        /// The deadline, in seconds.
        seconds: u64,
    },
    /// The program's output is not prompt text.
    #[error("prompt program '{path}' produced unusable output: {reason}")]
    Output {
        /// The program path.
        path: String,
        /// What is wrong with it.
        reason: String,
    },
}

/// Run one prompt program and return its standard output.
///
/// `input` is written to the program's stdin as compact JSON. The caller builds
/// it from ordered maps, so the bytes are a function of the input's content.
///
/// # Errors
///
/// Every failure is an error: a missing program, a start failure, a non-zero
/// exit, a timeout, output that is not UTF-8 or exceeds
/// [`MAX_PROMPT_PROGRAM_OUTPUT`]. Assembly fails on any of them rather than
/// silently dropping the fragment (`specs/Enabled-Practices.md`: "program
/// failures … fail assembly").
pub fn run_prompt_program(
    program: &Path,
    input: &serde_json::Value,
    runtime: &PromptProgramRuntime,
) -> Result<String, PromptProgramError> {
    let display = program.display().to_string();
    if !program.is_file() {
        return Err(PromptProgramError::Missing { path: display });
    }
    let start_error = |source: std::io::Error| PromptProgramError::Start {
        path: display.clone(),
        source,
    };
    crate::script::ensure_executable(program).map_err(start_error)?;
    let stdin_bytes = serde_json::to_vec(input)
        .map_err(|error| start_error(std::io::Error::other(error.to_string())))?;

    // An empty directory of its own, removed with the guard. Nothing the
    // caller's working directory holds is visible from here.
    let workdir = tempfile::Builder::new()
        .prefix("ah-prompt-program-")
        .tempdir()
        .map_err(start_error)?;

    let invocation = crate::script::script_invocation(program);
    let mut command = Command::new(&invocation.program);
    command
        .args(&invocation.leading_args)
        .current_dir(workdir.path())
        .env_clear()
        .envs(runtime.environment())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    own_process_group(&mut command);
    let mut child = command.spawn().map_err(start_error)?;
    let timed_out = || PromptProgramError::TimedOut {
        path: display.clone(),
        seconds: runtime.timeout.as_secs(),
    };

    // Feed stdin and drain both pipes on their own threads, so a program that
    // writes more than a pipe buffer before reading its input cannot deadlock
    // against this process. None of the threads is joined: a reader finishes
    // only when every process holding its pipe has exited, which a program can
    // postpone indefinitely by backgrounding a child, so each result is
    // received against the deadline instead and a thread still blocked when
    // the deadline passes ends once the killed group releases the pipe.
    let mut stdin = child.stdin.take();
    std::thread::spawn(move || {
        if let Some(stdin) = stdin.as_mut() {
            // A program that exits without reading its input closes the pipe;
            // that is its business, not a runner failure.
            let _ = stdin.write_all(&stdin_bytes);
        }
    });
    let stdout = spawn_reader(child.stdout.take());
    let stderr = spawn_reader(child.stderr.take());

    // One deadline bounds the whole run: the program's own exit, and then the
    // end of its output, which a grandchild still holding the pipe would
    // otherwise defer past it.
    let deadline = Instant::now() + runtime.timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(None) => {
                kill_process_group(&mut child);
                return Err(timed_out());
            }
            Err(error) => {
                kill_process_group(&mut child);
                return Err(start_error(error));
            }
        }
    };
    let stdout = receive_until(&stdout, deadline);
    let stderr = receive_until(&stderr, deadline);
    // Nothing the program started may outlive the run: whatever is left of its
    // group is killed whether or not it still holds the output.
    kill_process_group(&mut child);
    let (Some(stdout), Some(stderr)) = (stdout, stderr) else {
        return Err(timed_out());
    };

    if !status.success() {
        let stderr = String::from_utf8_lossy(&stderr);
        let tail: String =
            stderr.chars().rev().take(2000).collect::<Vec<_>>().into_iter().rev().collect();
        return Err(PromptProgramError::Failed {
            path: display,
            status: status.to_string(),
            stderr: tail.trim().to_string(),
        });
    }
    if stdout.len() > MAX_PROMPT_PROGRAM_OUTPUT {
        return Err(PromptProgramError::Output {
            path: display,
            reason: format!("more than {MAX_PROMPT_PROGRAM_OUTPUT} bytes"),
        });
    }
    String::from_utf8(stdout).map_err(|_| PromptProgramError::Output {
        path: display,
        reason: "standard output is not UTF-8".to_string(),
    })
}

/// Read a pipe to its end on a thread of its own, keeping at most one byte
/// more than the output limit so an oversized output is detected without
/// holding all of it. The bytes arrive on the returned channel once the pipe
/// reaches end of file.
fn spawn_reader(pipe: Option<impl Read + Send + 'static>) -> Receiver<Vec<u8>> {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let Some(pipe) = pipe else {
            let _ = sender.send(Vec::new());
            return;
        };
        let mut bytes = Vec::new();
        let mut limited = pipe.take(MAX_PROMPT_PROGRAM_OUTPUT as u64 + 1);
        let _ = limited.read_to_end(&mut bytes);
        // Drain the rest so the program never blocks on a full pipe.
        let _ = std::io::copy(&mut limited.into_inner(), &mut std::io::sink());
        // The receiver is gone when the run already timed out.
        let _ = sender.send(bytes);
    });
    receiver
}

/// A reader's bytes, or `None` when its pipe is still held open at `deadline`.
fn receive_until(receiver: &Receiver<Vec<u8>>, deadline: Instant) -> Option<Vec<u8>> {
    receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())).ok()
}

/// Start the program as the leader of a new process group (its process-group
/// id is its pid), so [`kill_process_group`] reaches everything it starts
/// that does not deliberately leave the group.
#[cfg(unix)]
fn own_process_group(command: &mut Command) {
    use std::os::unix::process::CommandExt as _;
    command.process_group(0);
}

/// Windows has no process groups to start the program in; only the program
/// itself is killed there (see [`kill_process_group`]).
#[cfg(not(unix))]
fn own_process_group(_command: &mut Command) {}

/// Kill the program's whole process group and reap the program.
///
/// `SIGKILL` to the negative pid reaches every process still in the group the
/// program leads, which is what closes an output pipe a backgrounded
/// grandchild held open. When the program has already been reaped the group id
/// names only the processes it left behind: Linux and macOS do not hand out a
/// pid that is still some group's id. A group with no members left answers
/// `ESRCH`, which is ignored; its id could name an unrelated group only if the
/// pid space wrapped around to exactly this number, and the new process made
/// itself a group leader, in the instant between the reap and this call.
#[cfg(unix)]
fn kill_process_group(child: &mut Child) {
    if let Ok(pgid) = libc::pid_t::try_from(child.id()) {
        // SAFETY: `kill` takes plain integers and has no memory-safety
        // preconditions; the program was started with `process_group(0)`, so
        // `-pgid` names its group and no other.
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Kill and reap the program. Without process groups a process the program
/// started survives it on Windows; the deadline still bounds the run because
/// the output is received against it, never joined.
#[cfg(not(unix))]
fn kill_process_group(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn write_program(dir: &Path, name: &str, body: &str) -> std::path::PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, body).expect("write program");
        path
    }

    /// The runner's three guarantees, observed from inside a program: the
    /// environment is exactly `PATH`, `LANG` and `TZ`; the working directory
    /// is empty and is not the caller's; stdin carries the input document.
    /// A failing exit and a timeout are errors, never empty text.
    ///
    /// @tag ah-workflows
    /// @tag unit
    #[test]
    fn test_prompt_program_runs_isolated_and_fails_loudly() {
        let dir = tempfile::tempdir().expect("tempdir");
        // `wc -l | tr -d ' '`: BSD `wc` pads its count to a fixed width, so on
        // macOS the unquoted substitution word-split into two `echo` arguments
        // and printed `cwd-entries: 0` -- which this test then read as a
        // non-empty working directory. GNU `wc` prints `0` with no padding, so
        // the same assertion passed on Linux and failed on aarch64-darwin.
        let program = write_program(
            dir.path(),
            "probe.sh",
            "#!/bin/sh\nenv | sort\necho cwd-entries:$(ls -A | wc -l | tr -d ' ')\ncat\n",
        );
        let runtime = PromptProgramRuntime::new("/usr/bin:/bin:/run/current-system/sw/bin");
        let input = serde_json::json!({"role": "reviewer", "tier": "lite"});
        let output = run_prompt_program(&program, &input, &runtime).expect("program runs");
        let names: Vec<&str> = output
            .lines()
            .take_while(|line| !line.starts_with("cwd-entries:"))
            .filter_map(|line| line.split_once('=').map(|(key, _)| key))
            .collect();
        // `sh` may export `PWD`/`SHLVL` itself; nothing else may appear.
        for name in &names {
            assert!(
                matches!(
                    *name,
                    "PATH" | "LANG" | "TZ" | "PWD" | "SHLVL" | "OLDPWD" | "_"
                ),
                "unexpected variable {name} in the program environment:\n{output}"
            );
        }
        assert!(output.contains("LANG=C.UTF-8") && output.contains("TZ=UTC"));
        assert!(
            output.contains("cwd-entries:0"),
            "the working directory is empty:\n{output}"
        );
        assert!(output.trim_end().ends_with(r#"{"role":"reviewer","tier":"lite"}"#));

        let failing = write_program(dir.path(), "fail.sh", "#!/bin/sh\necho oops >&2\nexit 3\n");
        let error = run_prompt_program(&failing, &input, &runtime).expect_err("a failing exit");
        assert!(error.to_string().contains("oops"), "{error}");

        let slow = write_program(dir.path(), "slow.sh", "#!/bin/sh\nsleep 5\n");
        let error = run_prompt_program(
            &slow,
            &input,
            &runtime.clone().with_timeout(Duration::from_millis(200)),
        )
        .expect_err("a timeout");
        assert!(
            matches!(error, PromptProgramError::TimedOut { .. }),
            "{error}"
        );

        let missing = run_prompt_program(&dir.path().join("absent.sh"), &input, &runtime)
            .expect_err("a missing program");
        assert!(matches!(missing, PromptProgramError::Missing { .. }));
    }
    /// Whether `pid` names a live process: `ps` lists it and it is not a
    /// zombie (a reparented, killed process may linger as one until its new
    /// parent reaps it, and a zombie runs nothing and holds no pipe).
    fn process_alive(pid: &str) -> bool {
        let output = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", pid])
            .output()
            .expect("run ps");
        let state = String::from_utf8_lossy(&output.stdout).trim().to_string();
        !state.is_empty() && !state.starts_with('Z')
    }

    /// Poll [`process_alive`] until it answers `false` or `within` elapses.
    fn gone_within(pid: &str, within: Duration) -> bool {
        let until = Instant::now() + within;
        while Instant::now() < until {
            if !process_alive(pid) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        !process_alive(pid)
    }

    /// The deadline bounds the whole run, not just the program's own process:
    /// a program that exits at once but leaves `sleep 600` in the background
    /// holding its standard output fails assembly as timed out within the
    /// deadline (instead of hanging until the grandchild closes the pipe), and
    /// the grandchild does not survive the run. A grandchild that does not
    /// hold the output is killed too, after a successful run.
    ///
    /// @tag ah-workflows
    /// @tag unit
    #[test]
    fn test_prompt_program_deadline_kills_a_backgrounded_grandchild_holding_stdout() {
        let dir = tempfile::tempdir().expect("tempdir");
        let runtime = PromptProgramRuntime::new("/usr/bin:/bin:/run/current-system/sw/bin")
            .with_timeout(Duration::from_secs(1));
        let input = serde_json::json!({"role": "reviewer", "tier": "lite"});

        // The program prints, backgrounds a long sleep that inherits stdout,
        // records the sleep's pid outside its (empty, temporary) working
        // directory, and exits 0 straight away.
        let holding_pid = dir.path().join("holding.pid");
        let holding = write_program(
            dir.path(),
            "holding.sh",
            &format!(
                "#!/bin/sh\necho partial\nsleep 600 &\necho $! > '{}'\n",
                holding_pid.display()
            ),
        );
        let started = Instant::now();
        let error = run_prompt_program(&holding, &input, &runtime)
            .expect_err("a grandchild holding stdout must not let the run outlive its deadline");
        let elapsed = started.elapsed();
        assert!(
            matches!(error, PromptProgramError::TimedOut { .. }),
            "the run fails as timed out, not with partial output: {error}"
        );
        assert!(
            elapsed < Duration::from_secs(10),
            "the 1 s deadline bounded the run, which took {elapsed:?}"
        );
        // The script records its grandchild's pid as its third statement, and
        // the deadline can cut it down before it gets there: on a runner
        // finishing 21194 tests the file was never written and this read
        // failed with NotFound (run 44300242055, job 134807678926). That is
        // not the product failing -- it means the premise of the rest of this
        // test, a grandchild holding stdout, never came to exist, and there
        // is nothing to assert about it. Wait briefly for the file, and say
        // so if it never arrives rather than reporting it as a failure.
        let recorded = Instant::now();
        while !holding_pid.exists() && recorded.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(50));
        }
        if !holding_pid.exists() {
            // `specs/Logging-Guidelines.md` allows a print in a test; the
            // lint does not distinguish test code, so the allow goes on a
            // block, as elsewhere in this repository for exactly this.
            #[allow(clippy::disallowed_methods)] // test-only skip diagnostic
            {
                eprintln!(
                    "the deadline cut the program down before it recorded its grandchild's \
                     pid ({elapsed:?} elapsed); the kill is asserted above, the \
                     grandchild's death cannot be"
                );
            }
            return;
        }
        let pid = std::fs::read_to_string(&holding_pid).expect("the program recorded its sleep");
        let pid = pid.trim();
        assert!(!pid.is_empty(), "the program recorded a pid");
        assert!(
            gone_within(pid, Duration::from_secs(5)),
            "the backgrounded `sleep 600` (pid {pid}) survived the timed-out run"
        );

        // A grandchild with its output redirected does not hold the pipe, so
        // the run succeeds; it is still killed with the program's group.
        let detached_pid = dir.path().join("detached.pid");
        let detached = write_program(
            dir.path(),
            "detached.sh",
            &format!(
                "#!/bin/sh\nsleep 600 >/dev/null 2>&1 &\necho $! > '{}'\necho done\n",
                detached_pid.display()
            ),
        );
        // Not `runtime`: its 1 s deadline is the *subject* of the case above and
        // merely incidental here, where the program exits at once and the
        // assertion is about the grandchild being killed anyway. On a shared CI
        // runner forking a shell, writing the pid file and draining the pipe
        // overran that second, so the run this case needs to succeed came back
        // `TimedOut { seconds: 1 }`. The deadline it does not test gets room.
        let patient = PromptProgramRuntime::new("/usr/bin:/bin:/run/current-system/sw/bin")
            .with_timeout(Duration::from_secs(30));
        let output = run_prompt_program(&detached, &input, &patient).expect("the program succeeds");
        assert_eq!(output, "done\n");
        let pid = std::fs::read_to_string(&detached_pid).expect("the program recorded its sleep");
        let pid = pid.trim();
        assert!(
            gone_within(pid, Duration::from_secs(5)),
            "the backgrounded `sleep 600` (pid {pid}) survived the successful run"
        );
    }
}
