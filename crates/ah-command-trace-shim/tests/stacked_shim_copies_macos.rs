// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Two copies of the command-trace shim inserted into one process on macOS.
//!
//! Spec: `specs/Command-Execution-Tracing.md` § "Several copies of the shim";
//! `crates/stackable-hooks/DESIGN.md`, macOS, "Several copies". Found as
//! the `acp_client` cell of `crates/ah-cli/tests/live_anti_halting_record.rs`
//! (issue
//! `2026-11-08-on-macos-live-anti-halting-concludes-an-mcp-server-and-misses-an-acp-agents-stall`,
//! resolved and removed; see the history of `issues/`): an ACP agent given
//! one shim by its client and another by the recorder's propagation died
//! with `SIGSEGV` at its first command.
//!
//! dyld chains the interposers of one function: every image's calls reach
//! the copy loaded last, and each copy's own calls reach the other one. With
//! both copies running hooks, the spawn hook of one probed the target image
//! with a `posix_spawn` that the other copy's hooks took, whose probe the
//! first copy's took, until the stack overflowed. Spawning a SIP-protected
//! shell (`/bin/zsh`) is what makes the hook probe, so the helper does that.
//!
//! Each case runs **this test binary** with `DYLD_INSERT_LIBRARIES` naming
//! the shim (and, in the two-copy cases, a second file of it, in either
//! order) and a recorder listening. The helper is a constructor, so it runs
//! before libtest's `main`: it spawns `/bin/zsh -c 'exit 0'` and this binary
//! again (a child that loads both copies itself and only exits), and exits
//! with their statuses. The test checks that the helper finished, and that
//! the recorder got the same number of `CommandStart` and `CommandEnd`
//! events for each process as with one copy: a process with two copies is
//! reported once, not once per copy.
//!
//! A further case inserts one copy and has the helper `dlopen` the second file
//! before it spawns anything: a copy loaded after the process started, which
//! the load-time election cannot see among the images dyld loaded with the
//! process. It used to consider itself the active copy beside the one already
//! active, and the shell's spawn overflowed the stack as with two inserted
//! copies before the guard.
//!
//! The last case stands in for a copy built before copies kept their role in
//! a `__DATA,__stk_copy_role` section: a small C library, compiled here,
//! with the shim's install name, the propagation registry and an
//! `__interpose` tuple for `posix_spawn` that forwards the call, and no role
//! section. The election cannot read or claim its role, so it is elected by
//! load order as before: the shim inserted after it is active and reports
//! each process as one copy does; the shim inserted before it is inactive
//! and the calls dyld sends to the older copy pass it by.
//!
//! Nothing is mocked: the shim, dyld, the processes and the recorder (the
//! in-tree `ah-command-trace-server` behind its `TestServer`, which records
//! every request it serves) are real.

#![cfg(target_os = "macos")]

use std::collections::BTreeMap;
use std::ffi::CString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ah_command_trace_proto::Request;
use ah_command_trace_server::test_utils::TestServer;

/// Selects the helper: `parent` (spawns the two children), `dlopen-parent`
/// (loads [`DLOPEN_COPY_ENV`]'s file first, then does what `parent` does) or
/// `child`.
const HELPER_ENV: &str = "AH_TEST_STACKED_SHIM_COPIES_HELPER";

/// The second copy of the shim that the `dlopen-parent` helper loads.
const DLOPEN_COPY_ENV: &str = "AH_TEST_STACKED_SHIM_COPIES_DLOPEN";

/// The argument the parent gives the child, by which its events are told
/// apart from the parent's (both run this binary).
const CHILD_ARG: &str = "stacked-shim-copies-child";

/// Exit codes for a failed precondition, so a broken helper is not mistaken
/// for the shim's doing.
const EXIT_SPAWN_FAILED: i32 = 91;
const EXIT_CHILD_FAILED: i32 = 92;
const EXIT_DLOPEN_FAILED: i32 = 93;

/// The bound on one case: well under a second when healthy.
const CASE_LIMIT: Duration = Duration::from_secs(30);

/// How long the recorder's request count must stay unchanged, after the
/// helper exited, before the events are counted.
const EVENTS_SETTLE: Duration = Duration::from_millis(500);
const EVENTS_LIMIT: Duration = Duration::from_secs(10);

#[ctor::ctor]
fn stacked_shim_copies_helper() {
    let Some(mode) = std::env::var_os(HELPER_ENV) else {
        return;
    };
    let code = match mode.to_str() {
        Some("parent") => helper::parent(),
        Some("dlopen-parent") => helper::dlopen_copy().unwrap_or_else(helper::parent),
        Some("child") => 0,
        _ => EXIT_SPAWN_FAILED,
    };
    // SAFETY: ends the helper through the hooked libc `exit`, as a program's
    // `main` returning would.
    unsafe { libc::exit(code) };
}

mod helper {
    use super::*;

    extern "C" {
        static environ: *const *mut libc::c_char;
    }

    /// `posix_spawn` `argv` with the process environment and wait for it;
    /// its exit code, or [`EXIT_CHILD_FAILED`].
    fn spawn_and_wait(argv: &[&str]) -> i32 {
        let args: Vec<CString> = argv.iter().map(|arg| CString::new(*arg).unwrap()).collect();
        let mut pointers: Vec<*mut libc::c_char> =
            args.iter().map(|arg| arg.as_ptr() as *mut libc::c_char).collect();
        pointers.push(std::ptr::null_mut());
        let mut pid: libc::pid_t = 0;
        // SAFETY: NUL-terminated argv and the process's own environment.
        let rc = unsafe {
            libc::posix_spawn(
                &mut pid,
                args[0].as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                pointers.as_ptr(),
                environ,
            )
        };
        if rc != 0 {
            return EXIT_SPAWN_FAILED;
        }
        let mut status = 0;
        // SAFETY: waits for the child spawned above.
        if unsafe { libc::waitpid(pid, &mut status, 0) } != pid || !libc::WIFEXITED(status) {
            return EXIT_CHILD_FAILED;
        }
        libc::WEXITSTATUS(status)
    }

    /// Load the second copy of the shim named by [`DLOPEN_COPY_ENV`]; `Some`
    /// exit code when that fails.
    pub(super) fn dlopen_copy() -> Option<i32> {
        let path = std::env::var_os(DLOPEN_COPY_ENV)?;
        let Ok(path) = CString::new(std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str()))
        else {
            return Some(EXIT_DLOPEN_FAILED);
        };
        // SAFETY: a NUL-terminated path; the handle is kept open for the
        // rest of the process, as a library a program loads would be.
        let handle = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW) };
        handle.is_null().then_some(EXIT_DLOPEN_FAILED)
    }

    /// Spawn a SIP-protected shell (the image the spawn hook probes) and
    /// this binary as the `child`; 0 when both exit 0.
    pub(super) fn parent() -> i32 {
        let shell = spawn_and_wait(&["/bin/zsh", "-c", "exit 0"]);
        if shell != 0 {
            return shell;
        }
        let Ok(exe) = std::env::current_exe() else {
            return EXIT_SPAWN_FAILED;
        };
        std::env::set_var(HELPER_ENV, "child");
        spawn_and_wait(&[&exe.display().to_string(), CHILD_ARG])
    }
}

/// The shim under test: `AH_CMDTRACE_SHIM` (the nextest setup script's), or
/// the one built next to this test.
fn shim() -> PathBuf {
    ah_safety_harness::locate_command_trace_shim().expect("the built shim")
}

fn wait_for_socket(socket: &Path) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while std::os::unix::net::UnixStream::connect(socket).is_err() {
        assert!(Instant::now() < deadline, "the recorder never listened");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Which process an event is about, as the cases compare them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Role {
    Parent,
    Shell,
    Child,
    Other,
}

/// The `CommandStart` and `CommandEnd` events per process, and what the
/// helper exited with.
#[derive(Debug)]
struct Run {
    status: Option<i32>,
    stderr: String,
    /// (role, "start" | "end") → events.
    counts: BTreeMap<(Role, &'static str), usize>,
}

/// Run the parent helper with `DYLD_INSERT_LIBRARIES=<inserted joined by :>`
/// and a live recorder; with `loaded_later`, the helper loads that file with
/// `dlopen` first.
fn run_case(inserted: &[&Path], loaded_later: Option<&Path>) -> Run {
    let dir = tempfile::Builder::new().prefix("shimcopies").tempdir().expect("temp dir");
    let socket = dir.path().join("rec.sock");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).expect("isolated home");

    let server = TestServer::new(&socket);
    let serving = server.clone();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("recorder runtime");
        let _ = runtime.block_on(serving.run());
    });
    wait_for_socket(&socket);

    let insert = inserted
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(":");
    let stderr_path = dir.path().join("stderr");
    let exe = std::env::current_exe().expect("this test binary");
    let mut helper = Command::new(&exe);
    helper.env_clear();
    match loaded_later {
        Some(copy) => helper.env(HELPER_ENV, "dlopen-parent").env(DLOPEN_COPY_ENV, copy),
        None => helper.env(HELPER_ENV, "parent"),
    };
    let mut child = helper
        .env("AH_CMDTRACE_SOCKET", &socket)
        .env("AH_CMDTRACE_LOG", "0")
        .env("DYLD_INSERT_LIBRARIES", &insert)
        .env("HOME", &home)
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&stderr_path).expect("stderr file"))
        .spawn()
        .expect("spawn the helper");
    let parent_pid = child.id();
    let deadline = Instant::now() + CASE_LIMIT;
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "DYLD_INSERT_LIBRARIES={insert}, dlopen {loaded_later:?}: the helper did not finish \
                 in {CASE_LIMIT:?}"
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    };

    // Count once the recorder has stopped receiving.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("query runtime");
    let started = Instant::now();
    let mut seen = 0;
    let mut stable_since = Instant::now();
    let requests = loop {
        let requests = runtime.block_on(server.get_requests());
        if requests.len() != seen {
            seen = requests.len();
            stable_since = Instant::now();
        } else if stable_since.elapsed() >= EVENTS_SETTLE || started.elapsed() >= EVENTS_LIMIT {
            break requests;
        }
        std::thread::sleep(Duration::from_millis(50));
    };

    // Every message about a process carries its `command_id`
    // (`ah_command_trace_proto::command_id_for_pid`); a `CommandEnd` has no pid.
    let mut roles: BTreeMap<u64, Role> = BTreeMap::new();
    for request in &requests {
        if let Request::CommandStart(start) = request {
            let executable = String::from_utf8_lossy(&start.executable).into_owned();
            let child_arg = start.args.iter().any(|arg| arg.as_slice() == CHILD_ARG.as_bytes());
            let role = if start.pid == parent_pid {
                Role::Parent
            } else if executable.ends_with("/zsh") {
                Role::Shell
            } else if child_arg {
                Role::Child
            } else {
                Role::Other
            };
            roles.insert(start.command_id, role);
        }
    }
    let mut counts = BTreeMap::new();
    for request in &requests {
        let (id, kind) = match request {
            Request::CommandStart(start) => (start.command_id, "start"),
            Request::CommandEnd(end) => (end.command_id, "end"),
            _ => continue,
        };
        let role = roles.get(&id).copied().unwrap_or(Role::Other);
        *counts.entry((role, kind)).or_insert(0) += 1;
    }
    Run {
        status: status.code(),
        stderr: std::fs::read_to_string(&stderr_path).unwrap_or_default(),
        counts,
    }
}

/// Two copies of the shim, in either order, run a process that spawns a
/// SIP-protected shell and a traced child, and report each process as one
/// copy does.
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn two_copies_of_the_shim_run_a_process_and_report_it_once() {
    let shim = shim();
    // A second file is a second image to dyld, as cargo's `deps/` artifact
    // and its copy one level up are.
    let dir = tempfile::tempdir().expect("temporary directory");
    let copy = dir.path().join(shim.file_name().expect("the shim's file name"));
    std::fs::copy(&shim, &copy).expect("copy the shim");

    let single = run_case(&[&shim], None);
    assert_eq!(
        single.status,
        Some(0),
        "one copy of the shim must run the helper (91: spawn failed, 92: a child failed), \
         stderr: {}",
        single.stderr
    );
    for role in [Role::Parent, Role::Shell, Role::Child] {
        assert!(
            single.counts.get(&(role, "start")).copied().unwrap_or(0) > 0,
            "with one copy the recorder must see a CommandStart for the {role:?}: {:?}",
            single.counts
        );
    }

    for order in [
        [shim.as_path(), copy.as_path()],
        [copy.as_path(), shim.as_path()],
    ] {
        let run = run_case(&order, None);
        assert_eq!(
            run.status,
            Some(0),
            "the helper must run with DYLD_INSERT_LIBRARIES={}:{} (None: killed by a signal, \
             SIGSEGV before the fix), stderr: {}",
            order[0].display(),
            order[1].display(),
            run.stderr
        );
        assert_eq!(
            run.counts,
            single.counts,
            "with DYLD_INSERT_LIBRARIES={}:{} each process must be reported as with one copy \
             (per process and event: two copies, one copy)",
            order[0].display(),
            order[1].display(),
        );
    }
}

/// A second copy of the shim loaded with `dlopen` after the process started
/// goes inactive beside the copy already active: the process runs a
/// SIP-protected shell and a traced child, and each is reported as with one
/// copy.
///
/// Fails before the late copy deferred to the active one: the helper is
/// killed by a signal (`SIGSEGV`, the stack overflowed between the copies).
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn a_copy_of_the_shim_loaded_later_with_dlopen_defers_to_the_active_one() {
    let shim = shim();
    let dir = tempfile::tempdir().expect("temporary directory");
    let copy = dir.path().join(shim.file_name().expect("the shim's file name"));
    std::fs::copy(&shim, &copy).expect("copy the shim");

    let single = run_case(&[&shim], None);
    assert_eq!(
        single.status,
        Some(0),
        "one copy of the shim must run the helper, stderr: {}",
        single.stderr
    );
    let run = run_case(&[&shim], Some(&copy));
    assert_eq!(
        run.status,
        Some(0),
        "the helper must run with {} inserted and {} loaded with dlopen (None: killed by a \
         signal; 93: dlopen failed), stderr: {}",
        shim.display(),
        copy.display(),
        run.stderr
    );
    assert_eq!(
        run.counts,
        single.counts,
        "with {} inserted and {} loaded with dlopen each process must be reported as with one \
         copy (per process and event: two copies, one copy)",
        shim.display(),
        copy.display(),
    );
}

/// A stand-in for a copy of the shim built before the role section: the
/// shim's install name (so the election takes it for a copy of the shim),
/// the propagation registry every stackable-hooks build exports (with the
/// layout of `PropagationRegistry`, since a shim inserted after it uses the
/// first registry in the process), and a `posix_spawn` interposer that says
/// once on stderr that it ran and forwards the call. It has no
/// `__DATA,__stk_copy_role` section.
const OLDER_COPY_SOURCE: &str = r#"
#include <pthread.h>
#include <spawn.h>
#include <sys/types.h>
#include <unistd.h>

struct registry { pthread_mutex_t lock; void *head; };
struct registry __STACKABLE_PROPAGATION_REGISTRY = { PTHREAD_MUTEX_INITIALIZER, 0 };

static int announced;

static int older_posix_spawn(pid_t *pid, const char *path, const void *actions,
                             const void *attr, char *const argv[], char *const envp[]) {
    if (!announced) {
        static const char line[] = "older-copy-dispatched-posix_spawn\n";
        announced = 1;
        write(2, line, sizeof line - 1);
    }
    return posix_spawn(pid, path, actions, attr, argv, envp);
}

__attribute__((used, section("__DATA,__interpose")))
static const struct { const void *replacement; const void *replacee; } interposers[] = {
    { (const void *)older_posix_spawn, (const void *)posix_spawn },
};
"#;

/// What the older copy writes on stderr when a `posix_spawn` reaches it.
const OLDER_COPY_MARKER: &str = "older-copy-dispatched-posix_spawn";

/// Compile [`OLDER_COPY_SOURCE`] into `dir` as a library with the file and
/// install name of `shim`, and return its path.
fn build_older_copy(dir: &Path, shim: &Path) -> PathBuf {
    use ah_process_output::ReliableOutput;
    let name = shim.file_name().expect("the shim's file name");
    let library = dir.join(name);
    let source = dir.join("older_copy.c");
    std::fs::write(&source, OLDER_COPY_SOURCE).expect("write the older copy's source");
    let compile = Command::new("cc")
        .args(["-dynamiclib", "-O1", "-install_name"])
        .arg(&library)
        .arg("-o")
        .arg(&library)
        .arg(&source)
        .reliable_output()
        .expect("run cc");
    assert!(
        compile.status.success(),
        "cc failed to build the older copy ({}): {}",
        compile.status,
        String::from_utf8_lossy(&compile.stderr)
    );
    library
}

/// A copy built before the role section is elected by load order, as before
/// the section existed: inserted before the shim, the shim is active and
/// each process is reported as with one copy; inserted after it, the shim is
/// inactive, the calls reach the older copy and the shim reports nothing.
///
/// Fails if a copy without the section is read as running its hooks: the
/// shim inserted after it then goes inactive and reports nothing.
///
/// @spec specs/Command-Execution-Tracing.md
#[test]
fn a_copy_built_before_the_role_section_is_elected_by_load_order() {
    let shim = shim();
    let dir = tempfile::tempdir().expect("temporary directory");
    let older = build_older_copy(dir.path(), &shim);

    let single = run_case(&[&shim], None);
    assert_eq!(
        single.status,
        Some(0),
        "one copy of the shim must run the helper, stderr: {}",
        single.stderr
    );
    assert!(
        !single.counts.is_empty(),
        "one copy must report the processes"
    );

    let shim_last = run_case(&[&older, &shim], None);
    assert_eq!(
        shim_last.status,
        Some(0),
        "the helper must run with the older copy inserted before the shim (None: killed by a \
         signal), stderr: {}",
        shim_last.stderr
    );
    assert_eq!(
        shim_last.counts, single.counts,
        "with the older copy inserted first the shim, loaded last, must be active and report \
         each process as with one copy (per process and event: with the older copy, alone)"
    );

    let older_last = run_case(&[&shim, &older], None);
    assert_eq!(
        older_last.status,
        Some(0),
        "the helper must run with the older copy inserted after the shim, stderr: {}",
        older_last.stderr
    );
    assert!(
        older_last.stderr.contains(OLDER_COPY_MARKER),
        "with the older copy inserted last the helper's spawns must reach it, or this case \
         proves nothing, stderr: {}",
        older_last.stderr
    );
    assert!(
        older_last.counts.is_empty(),
        "with the older copy inserted last the shim must be inactive and report nothing: {:?}",
        older_last.counts
    );
}
