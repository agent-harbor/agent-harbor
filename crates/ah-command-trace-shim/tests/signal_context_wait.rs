// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The shim's wait hooks are safe to run inside a `SIGCHLD` handler.
//!
//! Spec: `specs/Command-Execution-Tracing.md` § "9. Signal-context safety".
//! Issue:
//! `issues/2026-11-04-the-command-trace-shim-allocates-in-sigchld-context-and-aborts-bash.org`.
//!
//! bash reaps its children from its `SIGCHLD` handler (`sigchld_handler` →
//! `waitchld` → `waitpid`). The shim's `waitpid` hook used to build and send
//! the reaped child's `CommandEnd` right there: it allocated, took locks and
//! could connect to the recorder. When the signal had interrupted the program
//! inside `malloc` or `free`, glibc aborted with heap corruption
//! (`malloc(): unaligned fastbin chunk`, `malloc_consolidate(): invalid chunk
//! size`, ...), or the corruption surfaced later in a plain allocation.
//!
//! `a_sigchld_handler_that_reaps_children_never_corrupts_the_heap` runs **this
//! test binary** as the program under the shim, like
//! `recorder_fd_ownership.rs`. The helper is a constructor, so it runs
//! single-threaded before libtest's `main`, which is the case glibc's
//! allocator does not lock in and the one bash is in. It installs a `SIGCHLD`
//! handler that reaps with `waitpid(-1, WNOHANG)` through the hooked entry
//! point, then forks short-lived children (blocking `SIGCHLD` around `fork`,
//! as bash does) while its main loop does nothing but allocate, grow and free
//! heap blocks, so almost every signal lands inside the allocator. Each child
//! exits at once with its own exit code. The test asserts that the helper
//! exits cleanly and that the recorder received every child's `CommandEnd`
//! with that child's exit code: reporting from a signal handler must stay
//! complete, not just stop crashing.
//!
//! `bash_reaping_process_substitutions_under_a_live_recorder_does_not_abort`
//! is the reproduction from the issue, with bash itself.

#![cfg(target_os = "linux")]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use ah_command_trace_proto::{Request, command_id_for_pid};
use ah_command_trace_server::test_utils::TestServer;

/// Selects the helper; its value is the number of children to fork.
const HELPER_ENV: &str = "AH_TEST_SIGCHLD_HELPER_CHILDREN";
/// Where the helper writes one `pid exit_code` line per child it forked.
const RECORD_ENV: &str = "AH_TEST_SIGCHLD_HELPER_RECORD";

/// Children the helper forks. Enough that, before the fix, the handler
/// interrupts the allocator many hundreds of times per run.
const CHILDREN: usize = 3000;

/// `TestServer::run` serves for 30 s; every case must end well inside that.
const CASE_LIMIT: Duration = Duration::from_secs(25);

/// Exit codes the helper reports a failed precondition with.
const EXIT_BAD_ENV: i32 = 92;
const EXIT_SETUP_FAILED: i32 = 93;
const EXIT_NOT_ALL_REAPED: i32 = 94;

#[ctor::ctor]
fn sigchld_helper() {
    let Some(children) = std::env::var_os(HELPER_ENV) else {
        return;
    };
    let code = helper::run(&children.to_string_lossy());
    // SAFETY: ends the helper process through the hooked libc `exit`, as a
    // C program's `main` returning would.
    unsafe { libc::exit(code) };
}

mod helper {
    use super::*;
    use std::io::Write;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static REAPED: AtomicUsize = AtomicUsize::new(0);

    /// bash's `waitchld`, reduced: reap every child that has ended, through
    /// the hooked `waitpid`, without blocking.
    extern "C" fn on_sigchld(_signal: libc::c_int) {
        // SAFETY: errno is saved and restored around the handler's calls, as
        // a handler must; waitpid is async-signal-safe.
        unsafe {
            let errno = *libc::__errno_location();
            let mut status = 0;
            while libc::waitpid(-1, &mut status, libc::WNOHANG) > 0 {
                REAPED.fetch_add(1, Ordering::Relaxed);
            }
            *libc::__errno_location() = errno;
        }
    }

    /// The exit code of the `index`th child: nonzero and different from its
    /// neighbours, so a misattributed `CommandEnd` shows.
    pub(super) fn exit_code_of(index: usize) -> i32 {
        (index % 250) as i32 + 1
    }

    /// Allocation churn: blocks of many sizes, grown by `realloc` and freed
    /// out of order, so the allocator's bins and fastbins are in constant
    /// use when a signal arrives.
    fn churn(rounds: usize, seed: &mut u64) {
        for _ in 0..rounds {
            let mut blocks: Vec<Vec<u8>> = Vec::with_capacity(16);
            for _ in 0..16 {
                *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let size = 16 + (*seed >> 33) as usize % 2048;
                let mut block = Vec::with_capacity(size / 2);
                block.extend(std::iter::repeat_n(0xa5u8, size));
                blocks.push(block);
            }
            for i in (0..blocks.len()).step_by(2) {
                blocks[i].clear();
                blocks[i].shrink_to_fit();
            }
            std::hint::black_box(&blocks);
        }
    }

    pub(super) fn run(children: &str) -> i32 {
        let (Ok(children), Some(record)) =
            (children.parse::<usize>(), std::env::var_os(RECORD_ENV))
        else {
            return EXIT_BAD_ENV;
        };
        // SAFETY: plain signal-mask and handler setup in a single-threaded
        // process; the handler is async-signal-safe.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_sigchld as *const () as usize;
            action.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut action.sa_mask);
            if libc::sigaction(libc::SIGCHLD, &action, std::ptr::null_mut()) != 0 {
                return EXIT_SETUP_FAILED;
            }
        }
        let mut sigchld: libc::sigset_t = unsafe { std::mem::zeroed() };
        // SAFETY: initialises a local signal set.
        unsafe {
            libc::sigemptyset(&mut sigchld);
            libc::sigaddset(&mut sigchld, libc::SIGCHLD);
        }

        let mut forked: Vec<(libc::pid_t, i32)> = Vec::with_capacity(children);
        let mut seed = 0x9e3779b97f4a7c15u64;
        for index in 0..children {
            let code = exit_code_of(index);
            // SAFETY: bash's `make_child` pattern: SIGCHLD is blocked across
            // fork so the handler never runs between the fork and the
            // parent's bookkeeping. The child only makes the exit system call.
            let pid = unsafe {
                libc::sigprocmask(libc::SIG_BLOCK, &sigchld, std::ptr::null_mut());
                let pid = libc::fork();
                if pid == 0 {
                    libc::syscall(libc::SYS_exit_group, code);
                }
                libc::sigprocmask(libc::SIG_UNBLOCK, &sigchld, std::ptr::null_mut());
                pid
            };
            if pid < 0 {
                return EXIT_SETUP_FAILED;
            }
            forked.push((pid, code));
            churn(8, &mut seed);
        }

        let deadline = Instant::now() + Duration::from_secs(15);
        while REAPED.load(Ordering::Relaxed) < children {
            if Instant::now() >= deadline {
                return EXIT_NOT_ALL_REAPED;
            }
            churn(8, &mut seed);
        }

        let mut lines = String::new();
        for (pid, code) in &forked {
            lines.push_str(&format!("{pid} {code}\n"));
        }
        let Ok(mut file) = std::fs::File::create(record) else {
            return EXIT_SETUP_FAILED;
        };
        if file.write_all(lines.as_bytes()).is_err() {
            return EXIT_SETUP_FAILED;
        }
        0
    }
}

/// A recorder for one case, serving on its own thread and runtime.
struct Recorder {
    server: TestServer,
    socket: PathBuf,
    dir: tempfile::TempDir,
}

impl Recorder {
    fn start(prefix: &str) -> Self {
        let dir = tempfile::Builder::new().prefix(prefix).tempdir().expect("temp dir");
        let socket = dir.path().join("rec.sock");
        assert!(
            socket.as_os_str().len() < 100,
            "socket path too long for sun_path: {}",
            socket.display()
        );
        std::fs::create_dir_all(dir.path().join("home")).expect("isolated home");
        let server = TestServer::new(&socket);
        let serving = server.clone();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("recorder runtime");
            let _ = runtime.block_on(serving.run());
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        while std::os::unix::net::UnixStream::connect(&socket).is_err() {
            assert!(Instant::now() < deadline, "the recorder never listened");
            std::thread::sleep(Duration::from_millis(10));
        }
        Self {
            server,
            socket,
            dir,
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// A command that runs `program` under the shim, connected to this
    /// recorder, in an otherwise empty environment.
    fn command(&self, program: &Path) -> Command {
        let shim = ah_safety_harness::locate_command_trace_shim().expect("the built shim");
        let mut command = Command::new(program);
        command
            .env_clear()
            .env("AH_CMDTRACE_SOCKET", &self.socket)
            .env("AH_CMDTRACE_LOG", "0")
            .env("LD_PRELOAD", &shim)
            .env("HOME", self.path("home"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(self.path("stderr")).expect("stderr file"));
        command
    }

    fn stderr(&self) -> String {
        String::from_utf8_lossy(&std::fs::read(self.path("stderr")).unwrap_or_default())
            .into_owned()
    }

    /// The exit code of every `CommandEnd` received so far, by command id.
    fn command_ends(&self) -> HashMap<u64, u32> {
        let runtime = tokio::runtime::Builder::new_current_thread().build().expect("runtime");
        runtime
            .block_on(self.server.get_requests())
            .into_iter()
            .filter_map(|request| match request {
                Request::CommandEnd(end) => Some((end.command_id, end.exit_code)),
                _ => None,
            })
            .collect()
    }
}

/// Wait for `child` until `CASE_LIMIT`; a child still running then (a
/// deadlock in the allocator) is killed and reported as `None`.
fn wait_bounded(child: &mut std::process::Child) -> Option<ExitStatus> {
    let deadline = Instant::now() + CASE_LIMIT;
    loop {
        if let Some(status) = child.try_wait().expect("wait") {
            return Some(status);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The last lines of `text`, for a failure message that stays short.
fn tail(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(8)..].join("\n    ")
}

/// A `SIGCHLD` handler that reaps through the hooked `waitpid` while the
/// program is inside the allocator neither corrupts the heap nor loses a
/// child's `CommandEnd`.
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn a_sigchld_handler_that_reaps_children_never_corrupts_the_heap() {
    let recorder = Recorder::start("sigchld");
    let record = recorder.path("children");
    let mut child = recorder
        .command(&std::env::current_exe().expect("this test binary"))
        .env(HELPER_ENV, CHILDREN.to_string())
        .env(RECORD_ENV, &record)
        .spawn()
        .expect("spawn the helper under the shim");
    let status = wait_bounded(&mut child);

    let stderr = recorder.stderr();
    let status = status.unwrap_or_else(|| {
        panic!(
            "the helper hung for {CASE_LIMIT:?} (a deadlock inside the allocator)\n    stderr: {}",
            tail(&stderr)
        )
    });
    assert!(
        status.success(),
        "the helper did not exit cleanly: {status} (SIGABRT is glibc's heap-corruption \
         abort; 93: setup failed, 94: not every child was reaped)\n    stderr: {}",
        tail(&stderr)
    );

    let expected: Vec<(u64, u32)> = std::fs::read_to_string(&record)
        .expect("the helper's record of its children")
        .lines()
        .map(|line| {
            let (pid, code) = line.split_once(' ').expect("pid code");
            (
                command_id_for_pid(pid.parse().expect("pid")),
                code.parse().expect("code"),
            )
        })
        .collect();
    assert_eq!(
        expected.len(),
        CHILDREN,
        "the helper's record is incomplete"
    );

    // The recorder handles each frame asynchronously; give the last ones a
    // bounded moment to land.
    let deadline = Instant::now() + Duration::from_secs(10);
    let (missing, wrong) = loop {
        let ends = recorder.command_ends();
        let missing: Vec<u64> = expected
            .iter()
            .filter(|(id, _)| !ends.contains_key(id))
            .map(|(id, _)| *id)
            .collect();
        let wrong: Vec<(u64, u32, u32)> = expected
            .iter()
            .filter_map(|&(id, code)| match ends.get(&id) {
                Some(&got) if got != code => Some((id, code, got)),
                _ => None,
            })
            .collect();
        if (missing.is_empty() && wrong.is_empty()) || Instant::now() >= deadline {
            break (missing, wrong);
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(
        missing.is_empty(),
        "{} of {CHILDREN} children reaped in the SIGCHLD handler have no CommandEnd \
         (first: {:?})",
        missing.len(),
        &missing[..missing.len().min(5)]
    );
    assert!(
        wrong.is_empty(),
        "CommandEnd carried the wrong exit code (id, expected, got): {:?}",
        &wrong[..wrong.len().min(5)]
    );
}

/// The reproduction from the issue: bash reaping its process-substitution
/// children from its `SIGCHLD` handler, under the shim with a live recorder.
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn bash_reaping_process_substitutions_under_a_live_recorder_does_not_abort() {
    let bash = which("bash").expect("bash on PATH");
    let recorder = Recorder::start("sigchld-bash");
    let mut child = recorder
        .command(&bash)
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .arg("-c")
        .arg(
            // Fewer rounds on a loaded host, where 3000 take longer than the
            // recorder serves.
            "for i in $(seq 1 3000); do \
               [ \"$SECONDS\" -lt 15 ] || break; \
               mapfile -t x < <(printf '%s\\n' a b c d e f g h); \
             done; \
             [ \"${#x[@]}\" -eq 8 ]",
        )
        .spawn()
        .expect("spawn bash under the shim");
    let status = wait_bounded(&mut child);
    let stderr = recorder.stderr();
    let status = status.unwrap_or_else(|| {
        panic!(
            "bash hung for {CASE_LIMIT:?}\n    stderr: {}",
            tail(&stderr)
        )
    });
    assert!(
        status.success(),
        "bash did not finish cleanly under the shim: {status}\n    stderr: {}",
        tail(&stderr)
    );
}

fn which(program: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(program))
        .find(|candidate| candidate.is_file())
}
