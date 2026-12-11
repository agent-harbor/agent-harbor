// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A server takes its secrets out of its own environment at start-up
//! (`ah_proc_contain::server_secrets::take_at_server_start`), so a process it
//! starts inherits none of them however it was built, and `/proc/<pid>/environ`
//! of the server holds none of their bytes.
//!
//! Why this target has its own `main` (`harness = false`): the removal is sound
//! only in a process with one thread, and refuses otherwise. A libtest test
//! always runs on a thread of its own, so a test function can only ever see the
//! refusal. Here the "server" is this executable re-run with the variables
//! planted: its `main` sees the helper variable first, before anything starts a
//! thread, does what a server's `main` does and reports. The trials themselves
//! run under libtest-mimic, which nextest lists and runs like any test binary.
//!
//! No mock: the server is a real process started with the secrets in its
//! environment block, its child is a real `cat /proc/self/environ` spawned with
//! no scrub at all, and the server's own `/proc/<pid>/environ` is read by this
//! process while the server is alive. Linux only, as the removal is.

// The re-run's helper (Linux only) is the one user of `ReliableOutput`,
// `Read` and `Write`; elsewhere they would be unused imports.
#[cfg(target_os = "linux")]
use ah_process_output::ReliableOutput as _;
use ah_process_output::ReliableWaitWithOutput as _;
use std::io::BufRead as _;
#[cfg(target_os = "linux")]
use std::io::{Read as _, Write as _};
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// Set on the re-run: which helper to be.
const HELPER_ENV: &str = "AH_START_REMOVAL_HELPER_MODE";
/// What every planted secret holds, so a leak is a substring search.
const PLANTED: &str = "planted-server-secret-value";
/// What the `replaced` helper sets `AH_JWT_SECRET` to after start.
const REPLACED: &str = "replaced-server-secret-value";

fn main() {
    #[cfg(target_os = "linux")]
    if let Some(mode) = std::env::var_os(HELPER_ENV) {
        // SAFETY of what follows: nothing has started a thread yet.
        helper(&mode.to_string_lossy());
        return;
    }
    let args = libtest_mimic::Arguments::from_args();
    let trials = if cfg!(target_os = "linux") {
        vec![
            libtest_mimic::Trial::test(
                "t_no_process_the_server_starts_inherits_its_secrets",
                no_process_the_server_starts_inherits_its_secrets,
            ),
            libtest_mimic::Trial::test(
                "t_a_server_with_another_thread_keeps_its_secrets_and_says_why",
                a_server_with_another_thread_keeps_its_secrets_and_says_why,
            ),
            libtest_mimic::Trial::test(
                "t_a_secret_set_again_after_start_is_erased_where_the_process_started_with_it",
                a_secret_set_again_after_start_is_erased_where_the_process_started_with_it,
            ),
        ]
    } else {
        Vec::new()
    };
    libtest_mimic::run(&args, trials).exit();
}

/// The re-run's part. `remove`: a server's `main`. `threaded`: the same, after
/// starting a thread, as a server that started its runtime first would be.
/// `replaced`: the same, after setting `AH_JWT_SECRET` again, as a launcher
/// that rewrites its own environment before it serves does.
#[cfg(target_os = "linux")]
fn helper(mode: &str) {
    use ah_proc_contain::server_secrets::{StartRemoval, take_at_server_start_reporting, var};
    let mut out = std::io::stdout().lock();
    let _parked = (mode == "threaded").then(|| {
        let (sender, receiver) = std::sync::mpsc::channel::<()>();
        let thread = std::thread::spawn(move || {
            let _ = receiver.recv();
        });
        (sender, thread)
    });
    if mode == "replaced" {
        // The C library's environment now points at a new string; the block
        // the kernel copied the environment into at `execve`, which
        // `/proc/<pid>/environ` shows, still holds the value it started with.
        // SAFETY: nothing has started a thread yet.
        unsafe { std::env::set_var("AH_JWT_SECRET", REPLACED) };
    }
    let mut report = Vec::new();
    let outcome = take_at_server_start_reporting(&mut report);
    let outcome = match outcome {
        StartRemoval::Removed { names } => format!("removed {names}"),
        StartRemoval::NothingToRemove => "nothing".to_string(),
        StartRemoval::LeftInPlace { reason } => format!("left: {reason}"),
    };
    writeln!(out, "outcome: {outcome}").unwrap();
    writeln!(out, "report: {}", String::from_utf8_lossy(&report).trim()).unwrap();
    writeln!(
        out,
        "var: {}",
        var("AH_JWT_SECRET").unwrap_or_else(|_| "unset".into())
    )
    .unwrap();
    // A child spawned with no scrub at all, as a forgotten site would spawn it.
    let child = Command::new("cat")
        .arg("/proc/self/environ")
        .reliable_output()
        .expect("run cat");
    writeln!(
        out,
        "child: {}",
        String::from_utf8_lossy(&child.stdout).replace('\0', " ")
    )
    .unwrap();
    writeln!(out, "ready").unwrap();
    out.flush().unwrap();
    // Alive until the test has read `/proc/<pid>/environ`: it closes stdin.
    let _ = std::io::stdin().read_to_end(&mut Vec::new());
}

/// The test's log, one per trial (the repository's test logging rule).
fn log_path(trial: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("ah-proc-contain-tests");
    std::fs::create_dir_all(&dir).expect("create the log directory");
    dir.join(format!("{trial}.log"))
}

/// What the re-run as `mode` printed, and its `/proc/<pid>/environ` read while
/// it was alive.
struct Server {
    lines: Vec<String>,
    environ: String,
    log: PathBuf,
}

impl Server {
    fn line(&self, key: &str) -> &str {
        self.lines
            .iter()
            .find_map(|line| line.strip_prefix(&format!("{key}: ")))
            .unwrap_or_else(|| panic!("no `{key}` line; see {}", self.log.display()))
    }
}

fn run_server(mode: &str, trial: &str) -> Server {
    let log = log_path(trial);
    // A clean environment, so the server holds exactly the planted secrets
    // whatever the test runner's environment holds.
    let mut child = Command::new(std::env::current_exe().expect("this test"))
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env(HELPER_ENV, mode)
        // The rule's names, the list's, and what must stay.
        .env("AH_JWT_SECRET", PLANTED)
        .env("AH_SOMETHING_TOKEN", PLANTED)
        .env("AH_SERVING_DATABASE_URL", PLANTED)
        .env("STRIPE_SECRET_KEY", PLANTED)
        .env("AH_SESSION_ID", "kept-session-id")
        .env("GH_TOKEN", "kept-forge-token")
        .env("AH_TEST_SWITCH_KEY", "kept-test-switch")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start the server");
    let pid = child.id();
    let mut lines = Vec::new();
    let stdout = child.stdout.take().expect("stdout");
    for line in std::io::BufReader::new(stdout).lines() {
        let line = line.expect("read the server");
        let ready = line == "ready";
        lines.push(line);
        if ready {
            break;
        }
    }
    let environ = std::fs::read(format!("/proc/{pid}/environ"))
        .map(|bytes| String::from_utf8_lossy(&bytes).replace('\0', " "))
        .unwrap_or_else(|error| format!("<unreadable: {error}>"));
    drop(child.stdin.take());
    let output = child.reliable_wait_with_output().expect("wait for the server");
    let _ = std::fs::write(
        &log,
        format!(
            "{}\n--- /proc/{pid}/environ\n{environ}\n--- stderr\n{}",
            lines.join("\n"),
            String::from_utf8_lossy(&output.stderr)
        ),
    );
    assert!(
        output.status.success(),
        "the server failed; see {}",
        log.display()
    );
    Server {
        lines,
        environ,
        log,
    }
}

fn no_process_the_server_starts_inherits_its_secrets() -> Result<(), libtest_mimic::Failed> {
    let server = run_server(
        "remove",
        "t_no_process_the_server_starts_inherits_its_secrets",
    );
    let log = server.log.display();
    let child = server.line("child");
    // Vacuity guards: the child's environment and the server's were read, and
    // hold what the removal leaves alone.
    for kept in ["kept-session-id", "kept-forge-token", "kept-test-switch"] {
        if !child.contains(kept) || !server.environ.contains(kept) {
            return Err(format!("`{kept}` should have stayed; see {log}").into());
        }
    }
    if server.line("outcome") != "removed 4" {
        return Err(format!("the server did not take its 4 secrets; see {log}").into());
    }
    if child.contains(PLANTED) {
        return Err(format!("a child inherited a server secret; see {log}").into());
    }
    // Not even the names, emptied: the variables are gone from the
    // environment, not only their values from memory.
    for name in [
        "AH_JWT_SECRET=",
        "AH_SOMETHING_TOKEN=",
        "AH_SERVING_DATABASE_URL=",
        "STRIPE_SECRET_KEY=",
    ] {
        if child.split(' ').any(|entry| entry.starts_with(name)) {
            return Err(format!("a child inherited the variable {name}; see {log}").into());
        }
    }
    if server.environ.contains(PLANTED) {
        return Err(
            format!("/proc/<server>/environ still holds a secret's bytes; see {log}").into(),
        );
    }
    if server.line("var") != PLANTED {
        return Err(format!("the server can no longer read its secret; see {log}").into());
    }
    Ok(())
}

fn a_server_with_another_thread_keeps_its_secrets_and_says_why() -> Result<(), libtest_mimic::Failed>
{
    let server = run_server(
        "threaded",
        "t_a_server_with_another_thread_keeps_its_secrets_and_says_why",
    );
    let log = server.log.display();
    if !server.line("outcome").starts_with("left: the process already has 2 threads") {
        return Err(format!("a threaded server changed its environment; see {log}").into());
    }
    if !server.line("report").contains("the server's secrets stay in its environment") {
        return Err(format!("the fallback was not reported; see {log}").into());
    }
    // The fallback really leaves them: what the per-site scrub is still for.
    if !server.line("child").contains(PLANTED) || server.line("var") != PLANTED {
        return Err(format!("the fallback did not leave the secrets in place; see {log}").into());
    }
    Ok(())
}

/// A secret set again after start lives in a new string, while
/// `/proc/<pid>/environ` shows the block the kernel copied the environment
/// into at `execve`, which still holds the value the process started with.
/// The removal erases that value too, and the server still reads the one it
/// held last.
fn a_secret_set_again_after_start_is_erased_where_the_process_started_with_it()
-> Result<(), libtest_mimic::Failed> {
    let server = run_server(
        "replaced",
        "t_a_secret_set_again_after_start_is_erased_where_the_process_started_with_it",
    );
    let log = server.log.display();
    if server.line("outcome") != "removed 4" {
        return Err(format!("the server did not take its 4 secrets; see {log}").into());
    }
    // Vacuity guard: the server holds the value it was set to after start, so
    // the value it started with is no longer where its environment points.
    if server.line("var") != REPLACED {
        return Err(format!("the secret was not set again; see {log}").into());
    }
    if server.environ.contains(PLANTED) {
        return Err(format!(
            "/proc/<server>/environ still holds the value the server started with; see {log}"
        )
        .into());
    }
    let child = server.line("child");
    if child.contains(PLANTED) || child.contains(REPLACED) {
        return Err(format!("a child inherited a server secret; see {log}").into());
    }
    Ok(())
}
