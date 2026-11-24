// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A test kills only the PIDs it started: never by program name, by
//! command-line pattern, or by parentage.
//!
//! `pkill -f <pattern>` and `killall <name>` signal every process on the host
//! whose name or whole command line matches, not just the test's own. On a
//! fleet host the command lines include long-running agent sessions, whose
//! prompts sit in their argv, so any pattern can reach them: on 2026-11-13
//! a `pkill -f nothing` on home-pc ended every agent session whose prompt
//! contained that word. `pkill -P <pid>` is scoped to one parent, but once
//! that parent has exited its PID can name an unrelated process, whose
//! children it would then kill; and a `pgrep` result fed to `kill` is any of
//! these in two steps.
//!
//! See `issues/2026-11-13-tests-kill-processes-by-command-line-pattern.org`.
//!
//! The tests here:
//! - scan the workspace's test code for `pkill`, `killall` and `pgrep`, so a
//!   new kill by name, pattern or parentage fails here;
//! - check the scanner itself on the forms the earlier tests used;
//! - check the cleanup helpers that replaced them: [`RecordedProcess`] never
//!   signals a PID that now names another process, and
//!   [`PrivateDaemon::stop`] never signals a PID whose environment does not
//!   name its namespace.

// PIDs and signals (`common/recorded_process.rs` signals through `libc`).
#![cfg(unix)]

#[path = "common/failure_log.rs"]
mod failure_log;
#[path = "common/private_daemon.rs"]
mod private_daemon;
#[path = "common/recorded_process.rs"]
mod recorded_process;

use std::path::{Path, PathBuf};

use failure_log::FailureLog;

/// What the scan looks for on a line that is not a comment: `pkill`,
/// `killall` or `pgrep` as a word -- a program name, a path to one
/// (`/usr/bin/pkill`), or a command inside a generated script. `pgrep` is
/// flagged on its own because its result is what a two-step kill feeds to
/// `kill`, on the same line or a later one (`child=$(pgrep -P "$stuck")`, then
/// `kill $child`); a lookup that kills nothing is allowed by name below.
fn kill_by_selector() -> regex::Regex {
    regex::Regex::new(r"\b(pkill|killall|pgrep)\b").expect("the kill-selector pattern compiles")
}

/// A line that runs its command in a disposable guest VM through the
/// computer-use scripts' `vm` helper (`sshpass … ssh` into the guest), so a
/// `pkill` there reaches only that guest.
fn guest_vm_call() -> regex::Regex {
    regex::Regex::new(r#"\bvm\s+["'].*\b(pkill|killall|pgrep)\b"#)
        .expect("the guest-call pattern compiles")
}

/// Whether `line` (of a file of `kind`) is only a comment, which the scan
/// skips: describing the rule, or the kill a test no longer makes, is fine.
fn is_comment(line: &str, kind: &str) -> bool {
    let line = line.trim_start();
    match kind {
        "rs" | "js" | "mjs" => line.starts_with("//"),
        _ => line.starts_with('#'),
    }
}

/// Lines the scan matches that make no kill on the host, each with the
/// reason. An entry that stops matching fails the scan too, so the list
/// cannot go stale.
const ALLOWED: &[(&str, &str, &str)] = &[
    (
        "crates/ah-harness-vm/tests/live_e2e_session_via_lr3_image.rs",
        r#"Never stop servers by name (`pkill -f "ah server"`)"#,
        "prose inside the manual procedure the test checks, warning against the kill",
    ),
    (
        "crates/ah-harness-vm/tests/live_e2e_session_via_lr3_image.rs",
        r#"for by_name in ["pkill", "killall"] {"#,
        "the assertion that the manual procedure never stops a process by name",
    ),
    (
        "crates/ah-remote-session/tests/m7_resilience.rs",
        r#"let pgrep = format!("pgrep -f '[s]leep {marker}' || true");"#,
        "a read-only probe for an orphan, run on the test's own sshd; nothing is killed with it",
    ),
    (
        "crates/ah-remote-session/tests/m7_resilience.rs",
        "probe.exec(&pgrep,",
        "runs that read-only probe",
    ),
    (
        "tests/computer-use/run_linux_computer_use_suite.sh",
        r#"for pid in $(pgrep -u "$(id -u)"); do"#,
        "selects only processes whose XDG_RUNTIME_DIR is the run's own mktemp directory",
    ),
    (
        "tests/computer-use/parity_linux_guiassert_substrate.sh",
        r#"for pid in $(pgrep -u "$(id -u)"); do"#,
        "selects only processes whose XDG_RUNTIME_DIR is the run's own mktemp directory",
    ),
    (
        "tests/computer-use/support/macos_executor_lib.sh",
        r#"sudo pkill -f "$app" >/dev/null 2>&1 || true"#,
        "inside the GUEST heredoc piped to `vm \"… bash -s\"`: runs in the disposable guest VM",
    ),
];

/// The extensions scanned. A file without one is scanned when its first line
/// is a `#!` naming a shell or Python.
const SCANNED_EXTENSIONS: &[&str] = &["rs", "sh", "bash", "py", "js", "mjs"];

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("the workspace root resolves")
}

/// The kind of a file the scan reads (`rs`, `sh`, `py`, …), if it reads it.
fn scanned_kind(path: &Path) -> Option<String> {
    if let Some(ext) = path.extension().and_then(|ext| ext.to_str()) {
        return SCANNED_EXTENSIONS.contains(&ext).then(|| ext.to_string());
    }
    let mut first = String::new();
    let file = std::fs::File::open(path).ok()?;
    std::io::BufRead::read_line(&mut std::io::BufReader::new(file), &mut first).ok()?;
    let shebang = first.strip_prefix("#!")?;
    if shebang.contains("python") {
        Some("py".to_string())
    } else if shebang.contains("sh") {
        Some("sh".to_string())
    } else {
        None
    }
}

/// Every scanned file under `dir`, recursively, with its kind, skipping build
/// output and links.
fn collect(dir: &Path, out: &mut Vec<(PathBuf, String)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            if path.file_name().is_some_and(|name| name == "target" || name == "node_modules") {
                continue;
            }
            collect(&path, out);
        } else if file_type.is_file() {
            if let Some(kind) = scanned_kind(&path) {
                out.push((path, kind));
            }
        }
    }
}

/// The test code the rule covers: every crate's `tests` directory and the
/// top-level `tests` tree.
fn scanned_files(root: &Path) -> Vec<(PathBuf, String)> {
    let mut files = Vec::new();
    for krate in std::fs::read_dir(root.join("crates")).expect("read crates/").flatten() {
        collect(&krate.path().join("tests"), &mut files);
    }
    collect(&root.join("tests"), &mut files);
    files.sort();
    files
}

/// One matched line: `path:line: text`.
#[derive(Debug)]
struct Hit {
    path: String,
    line: usize,
    text: String,
}

/// Every line of `text` (from a file of `kind`) the scan flags: not a
/// comment, a match for the kill selector, and not a guest VM call.
fn hits_in(path: &str, kind: &str, text: &str) -> Vec<Hit> {
    let selector = kill_by_selector();
    let guest = guest_vm_call();
    text.lines()
        .enumerate()
        .filter(|(_, line)| {
            !is_comment(line, kind) && selector.is_match(line) && !guest.is_match(line)
        })
        .map(|(index, line)| Hit {
            path: path.to_string(),
            line: index + 1,
            text: line.trim().to_string(),
        })
        .collect()
}

#[test]
fn test_code_never_kills_by_name_pattern_or_parentage() {
    let mut log = FailureLog::new("kill_only_started_pids", "scan");
    let root = workspace_root();
    // This file names every form it looks for (the pattern, the samples the
    // scanner is checked on), and makes no kill by any of them.
    let this_file = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/kill_only_started_pids.rs")
        .canonicalize()
        .expect("this test's own source resolves");
    let files = scanned_files(&root);
    assert!(
        files.len() > 100,
        "the scan found only {} test files under {}; is the workspace layout what it expects?",
        files.len(),
        root.display()
    );

    let mut used = vec![false; ALLOWED.len()];
    let mut offenders = Vec::new();
    for (file, kind) in &files {
        if file.canonicalize().is_ok_and(|file| file == this_file) {
            continue;
        }
        let Ok(bytes) = std::fs::read(file) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        let relative = file.strip_prefix(&root).unwrap_or(file).to_string_lossy().into_owned();
        for hit in hits_in(&relative, kind, &text) {
            let allowed = ALLOWED
                .iter()
                .position(|(path, fragment, _)| *path == hit.path && hit.text.contains(fragment));
            match allowed {
                Some(index) => used[index] = true,
                None => offenders.push(hit),
            }
        }
    }
    log.note(&format!(
        "scanned {} files under {}",
        files.len(),
        root.display()
    ));

    let stale: Vec<_> = ALLOWED
        .iter()
        .zip(&used)
        .filter(|(_, used)| !**used)
        .map(|((path, fragment, _), _)| format!("{path}: {fragment}"))
        .collect();
    let report: Vec<_> = offenders
        .iter()
        .map(|hit| format!("{}:{}: {}", hit.path, hit.line, hit.text))
        .collect();
    log.note(&format!(
        "offenders:\n{}\nstale allowlist entries:\n{}",
        report.join("\n"),
        stale.join("\n")
    ));

    assert!(
        offenders.is_empty(),
        "test code kills by program name, command-line pattern or parentage; a test kills only \
         the PIDs it started (record the PID and its start time: \
         crates/ah-cli/tests/common/recorded_process.rs, scripts/lib/test-started-processes.sh):\n{}",
        report.join("\n")
    );
    assert!(
        stale.is_empty(),
        "allowlist entries that no longer match a line:\n{}",
        stale.join("\n")
    );
}

#[test]
fn the_scan_flags_each_form_the_earlier_tests_used() {
    let mut log = FailureLog::new("kill_only_started_pids", "scanner");
    // Each line is (a stand-in for) what one of the tests the issue names ran
    // before it was fixed, or another spelling of the same kill.
    let flagged = [
        ("rs", r#"        let _ = Command::new("pkill")"#),
        ("rs", r#"const SYSTEM_PKILL: &str = "/usr/bin/pkill";"#),
        ("rs", r#"             pkill -P \"$stuck\"\n\"#),
        (
            "rs",
            r#"             subprocess.run(['/usr/bin/pkill', '-P', str(stalled.pid)])\n\"#,
        ),
        (
            "rs",
            r#"spawn('/usr/bin/pkill', ['-P', String(stalled.pid)], {{ stdio: 'ignore' }});"#,
        ),
        // The two-line form: the lookup here, the `kill $child` on a later line.
        ("rs", r#"             child=$(pgrep -P \"$stuck\")\n\"#),
        ("sh", "pkill -f nothing 2>/dev/null"),
        ("sh", "killall fixture"),
        ("sh", "pgrep -f 'sleep 600' | xargs kill"),
        ("sh", r#"kill -9 $(pgrep -f "ah server")"#),
        ("sh", "kill `pgrep fixture`"),
        // Host-side, even in a computer-use script: not inside a `vm` call.
        ("sh", r#"sudo pkill -f "$app" >/dev/null 2>&1 || true"#),
    ];
    for (kind, line) in flagged {
        log.note(&format!("must flag: {line}"));
        assert_eq!(
            hits_in("sample", kind, line).len(),
            1,
            "the scan must flag: {line}"
        );
    }

    let clean = [
        (
            "rs",
            "// a test used to `pkill -f` its root; it kills recorded PIDs now",
        ),
        ("rs", "/// `pkill -P <shell>` found the sleep before"),
        ("sh", "# never pkill here"),
        (
            "rs",
            r#"Command::new("kill").args(["-TERM", &pid.to_string()])"#,
        ),
        ("rs", "let pkill_count = 0;"),
        ("sh", r#"kill "$stuck""#),
        (
            "sh",
            r#"vm "sudo pkill -f '$fixture_app' >/dev/null 2>&1; true" >/dev/null 2>&1"#,
        ),
        (
            "sh",
            r#"if vm 'pgrep -f "VoiceOver Quickstart" >/dev/null' 2>/dev/null; then"#,
        ),
    ];
    for (kind, line) in clean {
        log.note(&format!("must not flag: {line}"));
        assert!(
            hits_in("sample", kind, line).is_empty(),
            "the scan must not flag: {line}"
        );
    }
}

#[test]
fn a_stat_line_yields_its_start_time_whatever_the_process_name() {
    use recorded_process::start_time_from_stat;
    let mut log = FailureLog::new("kill_only_started_pids", "stat-parse");

    // proc_pid_stat(5): pid (comm) state ppid pgrp session tty_nr tpgid flags
    // minflt cminflt majflt cmajflt utime stime cutime cstime priority nice
    // num_threads itrealvalue starttime … -- starttime is field 22.
    let after_comm = "S 1 2 2 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 987654321 1000 50";
    for comm in ["sleep", "a) (b c", ") ) )", "x (y) z)"] {
        let line = format!("4242 ({comm}) {after_comm}\n");
        log.note(&line);
        assert_eq!(
            start_time_from_stat(&line),
            Some(987654321),
            "comm {comm:?}"
        );
    }
    assert_eq!(
        start_time_from_stat("4242 (cut) S 1 2"),
        None,
        "a truncated line has no start time"
    );
    assert_eq!(start_time_from_stat("no parenthesis at all"), None);
}

/// A `sleep` this test started, killed and reaped by its own handle however
/// the test ends.
#[cfg(target_os = "linux")]
struct OwnSleep(std::process::Child);

#[cfg(target_os = "linux")]
impl OwnSleep {
    fn start(env: Option<(&str, &Path)>) -> Self {
        let mut command = std::process::Command::new("sleep");
        command
            .arg("600")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if let Some((name, value)) = env {
            command.env(name, value);
        }
        Self(command.spawn().expect("start a sleep"))
    }

    fn pid(&self) -> u32 {
        self.0.id()
    }

    /// Whether it has exited, waiting up to `timeout`, *without* reaping it:
    /// an exited child stays a zombie (`/proc/<pid>/stat` state `Z`), so its
    /// PID cannot be reused while anything still holds it.
    fn exited_within(&self, timeout: std::time::Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let stat =
                std::fs::read_to_string(format!("/proc/{}/stat", self.pid())).unwrap_or_default();
            let state = stat.rfind(')').and_then(|end| stat[end + 1..].split_whitespace().next());
            if state == Some("Z") {
                return true;
            }
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}

/// How long a process that must *not* have been signalled is watched for
/// exiting. Generous on purpose: if a guard is broken the signal is already
/// sent, and on a loaded host its delivery can still take a while to show.
#[cfg(target_os = "linux")]
const NOT_SIGNALLED_WITHIN: std::time::Duration = std::time::Duration::from_secs(2);

#[cfg(target_os = "linux")]
impl Drop for OwnSleep {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_recorded_process_is_not_signalled_once_its_pid_names_another_process() {
    use recorded_process::RecordedProcess;
    let mut log = FailureLog::new("kill_only_started_pids", "recorded-process");

    let sleep = OwnSleep::start(None);
    let start = RecordedProcess::current_start_time(sleep.pid()).expect("the sleep's start time");
    let own_start =
        RecordedProcess::current_start_time(std::process::id()).expect("this test's start time");
    log.note(&format!(
        "sleep {} started at {start}; this test at {own_start}",
        sleep.pid()
    ));
    // A process started after this one cannot have started earlier: a parse
    // that read the wrong field would rarely satisfy this.
    assert!(
        start >= own_start,
        "the sleep's start time {start} precedes this test's {own_start}"
    );

    // What a cleanup holds after the process it recorded exited and its PID
    // went to another one: the same PID, an earlier start time.
    let reused = RecordedProcess::from_parts(sleep.pid(), start.saturating_sub(1));
    assert!(
        !reused.is_running(),
        "a record with another start time names no running process"
    );
    assert!(
        !reused.kill(),
        "a record whose PID now names another process sends no signal"
    );
    assert!(
        !sleep.exited_within(NOT_SIGNALLED_WITHIN),
        "the process now holding the PID was signalled"
    );

    let recorded = RecordedProcess::from_parts(sleep.pid(), start);
    assert!(recorded.is_running());
    assert!(recorded.kill(), "the recorded process itself is signalled");
    assert!(
        sleep.exited_within(std::time::Duration::from_secs(10)),
        "the recorded process ended"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_private_daemon_stop_signals_only_a_process_of_its_namespace() {
    let mut log = FailureLog::new("kill_only_started_pids", "private-daemon");
    let dir = tempfile::tempdir().expect("a temporary directory");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).expect("create the namespace home");
    let daemon = private_daemon::PrivateDaemon::new(&home);

    // A PID file left by a daemon that is gone, its PID now naming a process
    // of another namespace (a sibling path) or of none: neither is signalled.
    let sibling = dir.path().join("homec");
    for env in [None, Some(("AH_HOME", sibling.as_path()))] {
        let stranger = OwnSleep::start(env);
        log.note(&format!("stranger {} with AH_HOME {env:?}", stranger.pid()));
        std::fs::write(daemon.pid_file(), stranger.pid().to_string()).expect("write the PID file");
        daemon.stop();
        assert!(
            !stranger.exited_within(NOT_SIGNALLED_WITHIN),
            "stop() signalled a process outside its namespace (AH_HOME {env:?})"
        );
    }

    // The namespace's own daemon (its environment names this home) is. The
    // stop runs to its end before the test reaps the process, so the PID is
    // never free while stop() may still signal it.
    let own = OwnSleep::start(Some(("AH_HOME", home.as_path())));
    log.note(&format!("own daemon stand-in {}", own.pid()));
    std::fs::write(daemon.pid_file(), format!("{{\"pid\": {}}}", own.pid()))
        .expect("write the PID file");
    let stopper = std::thread::spawn(move || {
        daemon.stop();
        daemon
    });
    let stopped = own.exited_within(std::time::Duration::from_secs(10));
    let daemon = stopper.join().expect("stop() returns");
    assert!(stopped, "stop() did not stop the namespace's daemon");
    drop(own);
    drop(daemon);
}
