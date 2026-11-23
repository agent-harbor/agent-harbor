// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A library constructor that waits for a thread calling `close` finishes
//! under the shim.
//!
//! Spec: `specs/Command-Execution-Tracing.md` § "2. Fail-Open Connection
//! Strategy" (a hook on a thread with no connection does not touch the
//! connection's thread-local slot) and `crates/stackable-hooks/DESIGN.md`,
//! Linux, item 2 (the real function is resolved when the hooks register).
//! Issue: `issues/2026-11-06-the-dotnet-sdk-hangs-at-startup-under-the-command-trace-shim.org`,
//! closed once fixed; the fixing commit added its cause section.
//!
//! Every `dotnet` SDK command hung at start-up under the shim. CoreCLR
//! `dlopen`s `liblttng-ust.so.0`, whose constructor starts listener threads
//! and waits for them; a listener's first act is to `close` a socket. `dlopen`
//! holds glibc's `GL(dl_load_lock)` for the whole of a constructor, and the
//! shim's `close` hook took that lock on the listener thread, so each waited
//! for the other:
//!
//! * the hook looked in the thread's recorder-connection slot, a
//!   `thread_local` with a destructor, whose first access on a thread
//!   registers the destructor with `__cxa_thread_atexit_impl`, which locks
//!   `GL(dl_load_lock)`;
//! * and, when no thread of the process had called `close` yet, the hook
//!   layer looked the real `close` up with `dlsym` on that first call, which
//!   locks it too.
//!
//! The cases run `support/constructor_thread_close_main.c`, which `dlopen`s
//! `support/constructor_thread_close_lib.c`, whose constructor starts a
//! thread that `close`s a socket and joins it: LTTng-UST's wait without its
//! timing. Before the fixes this deadlocks on every run, so a single run per
//! case is evidence; the program runs in its own process group, killed at
//! [`CASE_LIMIT`], so a hang fails the case instead of the run. `close-first`
//! (the main thread has closed a descriptor before the `dlopen`, as `dotnet`
//! has) isolates the first mechanism; `no-close-first` adds the second.
//!
//! Why a crate integration test (`docs/contributors/Designing-Automated-Tests.md`):
//! the defect is in how the built `cdylib` behaves inside another process's
//! dynamic loader, which no unit test of the shim's functions can reach; the
//! user-facing boundary is "a program run under the preloaded shim", and that
//! is what each case runs. Stand-ins, and why: the C program and library
//! replace `dotnet` and LTTng-UST, which are not in the development
//! environment and whose hang depended on LTTng-UST's start-up timing; the
//! two files keep exactly the shape that matters (a constructor inside
//! `dlopen` waiting for a new thread whose first call is `close`). The
//! recorder socket, where one is named, is a path nobody listens on: the shim
//! fails open there, and these cases are about start-up, not reports. The
//! shim, the C library, its dynamic loader and the processes are real.

#![cfg(target_os = "linux")]

use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ah_process_output::ReliableOutput;

/// The program's bound. It finishes in milliseconds; before the fix it never
/// did.
const CASE_LIMIT: Duration = Duration::from_secs(10);

/// The fixtures, built once per case into its temporary directory.
struct Fixture {
    dir: tempfile::TempDir,
    program: PathBuf,
    library: PathBuf,
}

impl Fixture {
    fn build() -> Self {
        // Short: the recorder socket path lives here and `sun_path` holds 108
        // bytes.
        let dir = tempfile::Builder::new().prefix("ctorclose").tempdir().expect("temp dir");
        let support = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support");
        let library = dir.path().join("libconstructor_thread_close.so");
        let program = dir.path().join("constructor_thread_close");
        compile(
            &support.join("constructor_thread_close_lib.c"),
            &["-shared", "-fPIC", "-pthread"],
            &library,
            &[],
        );
        compile(
            &support.join("constructor_thread_close_main.c"),
            &[],
            &program,
            &["-ldl"],
        );
        Self {
            dir,
            program,
            library,
        }
    }

    /// Run the program in `mode` (`close-first` or `no-close-first`) with
    /// `preload` and, when `recorder` is set, `AH_CMDTRACE_SOCKET` naming a
    /// path nobody listens on. `None`: killed at [`CASE_LIMIT`].
    fn run(&self, mode: &str, preload: Option<&Path>, recorder: bool) -> Outcome {
        let tag = format!(
            "{mode}-{}-{}",
            if preload.is_some() { "shim" } else { "bare" },
            if recorder { "recorder" } else { "norecorder" }
        );
        let stderr_log = self.dir.path().join(format!("{tag}.stderr"));
        let mut command = Command::new(&self.program);
        command
            .arg(&self.library)
            .arg(mode)
            .env_clear()
            .env("AH_CMDTRACE_LOG", "0")
            .env("HOME", self.dir.path())
            .env("PATH", "/usr/bin:/bin")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&stderr_log).expect("stderr log"))
            .process_group(0);
        if let Some(shim) = preload {
            // The program checks that the loader really loaded it (exit 15
            // otherwise), so a skipped preload cannot pass a case.
            command
                .env("LD_PRELOAD", shim)
                .env("CONSTRUCTOR_THREAD_CLOSE_EXPECT_PRELOADED", shim);
        }
        if recorder {
            command.env(
                "AH_CMDTRACE_SOCKET",
                self.dir.path().join("nobody-listens.sock"),
            );
        }
        let started = Instant::now();
        let mut child = command.spawn().expect("spawn the program");
        let pgid = child.id() as libc::pid_t;
        let exit_code = loop {
            if let Some(status) = child.try_wait().expect("wait") {
                break Some(status.code().unwrap_or(-1));
            }
            if started.elapsed() >= CASE_LIMIT {
                let mut log =
                    std::fs::OpenOptions::new().append(true).open(&stderr_log).expect("stderr log");
                let _ = std::io::Write::write_all(&mut log, thread_snapshot(pgid).as_bytes());
                // SAFETY: signals the program's own process group.
                unsafe { libc::kill(-pgid, libc::SIGKILL) };
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        Outcome {
            tag,
            exit_code,
            elapsed: started.elapsed(),
            stderr_log,
        }
    }
}

/// How one run ended.
struct Outcome {
    tag: String,
    /// `None`: it hit [`CASE_LIMIT`] and was killed.
    exit_code: Option<i32>,
    elapsed: Duration,
    stderr_log: PathBuf,
}

impl Outcome {
    fn describe(&self) -> String {
        let size = std::fs::metadata(&self.stderr_log).map(|m| m.len()).unwrap_or(0);
        format!(
            "{}: exit {:?} after {:?} (None = deadlocked and killed at {CASE_LIMIT:?}; 2-5 = the \
             constructor failed, 10-14 = the program did, 15 = the shim was not loaded, see \
             tests/support/constructor_thread_close_*.c); log: {} ({size} bytes)\n{}",
            self.tag,
            self.exit_code,
            self.elapsed,
            self.stderr_log.display(),
            std::fs::read_to_string(&self.stderr_log).unwrap_or_default().trim()
        )
    }
}

/// Compile `source` into `output` with the development environment's C
/// compiler (`$CC`, else `cc`).
fn compile(source: &Path, flags: &[&str], output: &Path, libs: &[&str]) {
    let compiler = std::env::var_os("CC").unwrap_or_else(|| "cc".into());
    let result = Command::new(&compiler)
        .args(["-O1", "-Wall", "-Werror"])
        .args(flags)
        .arg("-o")
        .arg(output)
        .arg(source)
        .args(libs)
        .reliable_output()
        .unwrap_or_else(|e| {
            panic!(
                "the fixture needs a C compiler ({}): {e}",
                Path::new(&compiler).display()
            )
        });
    assert!(
        result.status.success(),
        "compiling {} failed:\n{}",
        source.display(),
        String::from_utf8_lossy(&result.stderr)
    );
}

/// One line per thread of each process in group `pgid`: its state, the
/// kernel function it waits in and its system call (202 is `futex` on
/// x86-64), so a hang's log shows that the threads were stuck on locks.
fn thread_snapshot(pgid: libc::pid_t) -> String {
    let mut snapshot = format!("[test] deadline reached; process group {pgid}:\n");
    let read = |path: String| std::fs::read_to_string(path).unwrap_or_default().trim().to_owned();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return snapshot;
    };
    for pid in entries.flatten().filter_map(|e| e.file_name().to_str()?.parse::<i32>().ok()) {
        let stat = read(format!("/proc/{pid}/stat"));
        let Some((_, rest)) = stat.rsplit_once(')') else {
            continue;
        };
        if rest.split_whitespace().nth(2).and_then(|f| f.parse::<i32>().ok()) != Some(pgid) {
            continue;
        }
        let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) else {
            continue;
        };
        for tid in tasks.flatten().filter_map(|e| e.file_name().to_str()?.parse::<i32>().ok()) {
            let task = format!("/proc/{pid}/task/{tid}");
            let state = read(format!("{task}/stat"))
                .rsplit_once(')')
                .and_then(|(_, rest)| rest.split_whitespace().next().map(str::to_owned))
                .unwrap_or_default();
            snapshot.push_str(&format!(
                "  pid {pid} tid {tid} state {state} wchan {} syscall [{}]\n",
                read(format!("{task}/wchan")),
                read(format!("{task}/syscall")),
            ));
        }
    }
    snapshot
}

fn shim() -> PathBuf {
    ah_safety_harness::locate_command_trace_shim().expect("the built shim")
}

/// Sanity check of the fixture: without the shim the constructor's thread
/// closes its socket and the program exits 0, in both modes. A failure of a
/// case below is then the shim's.
#[test]
fn a_constructor_waiting_for_a_closing_thread_finishes_without_the_shim() {
    let fixture = Fixture::build();
    for mode in ["close-first", "no-close-first"] {
        let outcome = fixture.run(mode, None, false);
        assert_eq!(outcome.exit_code, Some(0), "{}", outcome.describe());
    }
}

/// The `dotnet` case: the main thread has closed descriptors before it
/// `dlopen`s a library whose constructor waits for a thread whose first call
/// is `close`. The shim's `close` hook on that thread must not register the
/// recorder-connection slot's thread-local destructor, which takes the loader
/// lock the constructor's `dlopen` holds. With and without a recorder named.
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn a_constructor_waiting_for_a_thread_that_closes_a_descriptor_finishes_under_the_shim() {
    let fixture = Fixture::build();
    let shim = shim();
    for recorder in [false, true] {
        let outcome = fixture.run("close-first", Some(&shim), recorder);
        if outcome.exit_code != Some(0) {
            let description = outcome.describe();
            let _ = fixture.dir.keep();
            panic!("{description}");
        }
    }
}

/// The same with no `close` in the process before the thread's: the hook
/// layer must have resolved the real `close` before the first call, since
/// `dlsym` takes the same loader lock.
///
/// @spec crates/stackable-hooks/DESIGN.md
#[test]
fn a_constructor_thread_making_the_first_close_of_the_process_finishes_under_the_shim() {
    let fixture = Fixture::build();
    let outcome = fixture.run("no-close-first", Some(&shim()), false);
    if outcome.exit_code != Some(0) {
        let description = outcome.describe();
        let _ = fixture.dir.keep();
        panic!("{description}");
    }
}
