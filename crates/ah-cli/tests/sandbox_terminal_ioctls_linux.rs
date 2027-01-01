// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The terminal rules on the `ah` launch paths that confine a program on
//! Linux (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §10, "Terminal
//! rules on every launch"): inside `ah sandbox`, with `containers` off and
//! on, and inside the agent's sandbox under `ah agent start`, a program and
//! its child cannot inject input into a terminal with `ioctl(TIOCSTI)` or
//! `ioctl(TIOCLINUX)`: not through the 64-bit entry point, not with the
//! upper half of the request register set, and on x86_64 not through the
//! i386 or x32 entry points. `TIOCGWINSZ` keeps working, and where only the
//! terminal filter is installed (`containers` on) so does an ordinary 32-bit
//! call: that filter holds the 32-bit architectures instead of killing them.
//!
//! The program is the probe shared with the sandbox-seccomp and sandbox-core
//! tests (`crates/sandbox-seccomp/tests/fixtures/terminal_ioctl_probe.py`):
//! it opens a pseudo-terminal of its own, never the one the test runs in.
//! The control is the same probe run on the host, unfiltered: no call there
//! answers `EPERM` or is killed, so neither a kernel that refuses `TIOCSTI`
//! by itself (`dev.tty.legacy_tiocsti` = 0 answers `EIO`) nor a call the
//! machine cannot make can pass for the filter's refusal. The 32-bit calls are
//! named not proven where the machine is not x86_64 (the i386 ones also where
//! its kernel has no ia32 emulation). Under an inherited seccomp filter (the
//! tests run inside an `ah` launch) the control cannot be told apart: the
//! tests record a tracked skip, not proven here.
//!
//! With `containers` on, the filter must not keep a container runtime from
//! starting: `unshare -Ur true` creates a user namespace inside, as on the
//! host, and `podman unshare true` (when podman is on `PATH`) is not killed
//! by a signal and reports no bad system call.
//!
//! **Mocks, and why.** `ah agent start` launches a stand-in `claude`
//! (`AH_CLAUDE_BINARY`, a shell script) that runs the probe, as
//! `sandbox_unenforced_refusals_linux.rs` does: the question is what the
//! sandbox around the agent allows, not what the agent does. Everything
//! else is real: the `ah` binary, its sandbox and the kernel's answers.

#![cfg(target_os = "linux")]

use ah_process_output::ReliableOutput as _;
use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

#[path = "common/terminal_probe.rs"]
mod terminal_probe;
use terminal_probe::TERMINAL_IOCTL_PROBE;

const AH: &str = env!("CARGO_BIN_EXE_ah");

/// The test's scratch tree and log.
struct Harness {
    scratch: tempfile::TempDir,
    log_path: PathBuf,
    log: std::fs::File,
}

impl Harness {
    fn new(test: &str) -> Self {
        let scratch = tempfile::Builder::new()
            .prefix("ah-terminal-")
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .expect("scratch dir");
        for dir in ["home/ah", "bin"] {
            std::fs::create_dir_all(scratch.path().join(dir)).expect("scratch subdir");
        }
        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/sandbox_terminal_ioctls_linux");
        std::fs::create_dir_all(&log_dir).expect("log dir");
        let log_path = log_dir.join(format!("{test}-{}.log", std::process::id()));
        let log = std::fs::File::create(&log_path).expect("log file");
        Self {
            scratch,
            log_path,
            log,
        }
    }

    fn home(&self) -> PathBuf {
        self.scratch.path().join("home")
    }

    fn note(&mut self, msg: impl AsRef<str>) {
        let _ = writeln!(self.log, "{}", msg.as_ref());
    }

    fn record(&mut self, what: &str, out: &Output) {
        self.note(format!(
            "== {what}: {:?}\n-- stdout --\n{}\n-- stderr --\n{}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ));
    }

    fn fail(&mut self, msg: impl AsRef<str>) -> ! {
        self.note(format!("FAILED: {}", msg.as_ref()));
        let size = std::fs::metadata(&self.log_path).map(|m| m.len()).unwrap_or(0);
        panic!(
            "{}\nfull log: {} ({size} bytes)",
            msg.as_ref(),
            self.log_path.display()
        );
    }

    /// A fresh git workspace for one launch (`ah agent start` needs a
    /// repository; `ah sandbox` does not mind one).
    fn workspace(&mut self, name: &str) -> PathBuf {
        let ws = self.scratch.path().join(format!("ws-{name}"));
        std::fs::create_dir_all(&ws).expect("workspace");
        for args in [
            vec!["init", "-q"],
            vec![
                "-c",
                "user.name=T",
                "-c",
                "user.email=test-user",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "x",
            ],
        ] {
            let status = Command::new("git").args(&args).current_dir(&ws).status().expect("git");
            if !status.success() {
                self.fail(format!("git {args:?} in {}", ws.display()));
            }
        }
        ws
    }

    /// An `ah` command with the scratch `$HOME` and `AH_HOME`, no inherited
    /// session sockets and no inherited `AH_SANDBOX_*` setting.
    fn ah(&self, ws: &Path) -> Command {
        let mut command = Command::new(AH);
        command
            .current_dir(ws)
            .env("HOME", self.home())
            .env("AH_HOME", self.home().join("ah"))
            .env("RUST_LOG", "warn")
            .env("AH_LEAK_GC_ENABLED", "0")
            .env("AH_CMDTRACE_LOG", "0")
            .env("STACKABLE_HOOKS_LOG", "0")
            .env_remove("XDG_CACHE_HOME")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("CARGO_HOME")
            .env_remove("AH_SANDBOX_PROFILE")
            .env_remove("AH_SANDBOX_DEBUG")
            .env_remove("AH_SANDBOX_VIA_DAEMON")
            .env_remove("AH_TASK_MANAGER_SOCKET")
            .env_remove("AH_CMDTRACE_SOCKET")
            .env_remove("AH_CMDTRACE_SESSION_SOCKET")
            .env_remove("AH_CMDTRACE_PARENT_SOCKET")
            .env_remove("AH_RECORDER_IPC_SOCKET")
            .env_remove("AH_NOTIFICATION_SOCKET")
            .env_remove("AH_BRANCH_ID")
            .env_remove("AH_BRANCH_PATH")
            .env_remove("IN_AGENT_SHELL")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    /// `ah sandbox` with `flags`, running `script` with `/bin/sh -c` in `ws`.
    fn sandbox(&self, ws: &Path, flags: &[&str], script: &str) -> Command {
        let mut command = self.ah(ws);
        command
            .arg("sandbox")
            .args(flags)
            .args(["--fs-snapshots", "disable", "--", "/bin/sh", "-c"])
            .arg(script);
        command
    }

    /// The `ah agent start` command that launches, in `ws`, a stand-in
    /// `claude` (`AH_CLAUDE_BINARY`, a shell script named after `label`)
    /// whose only act is `body`.
    fn agent_start(&self, ws: &Path, label: &str, flags: &[&str], body: &str) -> Command {
        let agent = self.scratch.path().join("bin").join(format!("claude-{label}"));
        std::fs::write(
            &agent,
            format!(
                "#!/bin/sh\n\
                 if [ \"$1\" = \"--version\" ]; then echo '1.2.3 (Claude Code)'; exit 0; fi\n\
                 {body}\n"
            ),
        )
        .expect("stand-in agent");
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755))
                .expect("chmod");
        }
        let mut command = self.ah(ws);
        command
            .args(["agent", "start", "--agent", "claude", "--sandbox"])
            .args(flags)
            .args([
                "--non-interactive",
                "--no-record",
                "--working-copy",
                "in-place",
                "--prompt",
                "hi",
                "--cwd",
            ])
            .arg(ws)
            .env("AH_CLAUDE_BINARY", &agent)
            .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key");
        command
    }
}

/// The absolute path of `program` on `PATH`, or `None`.
fn tool(program: &str) -> Option<String> {
    let output = Command::new("sh")
        .args(["-c", &format!("command -v {program}")])
        .reliable_output()
        .expect("sh");
    let found = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (output.status.success() && found.starts_with('/')).then_some(found)
}

/// A launch path under test.
#[derive(Clone, Copy, Debug)]
enum Launcher {
    /// The probe on the host, unfiltered: the control.
    Host,
    /// `ah sandbox` with these flags.
    Sandbox(&'static [&'static str]),
    /// `ah agent start` with these flags.
    AgentStart(&'static [&'static str]),
}

/// Run the probe through `launcher` in a fresh workspace and return its
/// report, label by label. The probe writes into a file in the workspace,
/// which every launcher lets it write.
fn probe_through(h: &mut Harness, label: &str, launcher: Launcher) -> BTreeMap<String, String> {
    let Some(python) = tool("python3") else {
        h.fail("python3 is required on PATH for the probe")
    };
    let probe = h.scratch.path().join("terminal_ioctl_probe.py");
    std::fs::write(&probe, TERMINAL_IOCTL_PROBE).expect("probe script");
    let ws = h.workspace(label);
    let report = ws.join("terminal.out");
    let script = format!(
        "{python} {probe} > {report} 2>&1 < /dev/null",
        probe = probe.display(),
        report = report.display()
    );
    let out = match launcher {
        Launcher::Host => Command::new("/bin/sh")
            .args(["-c", &script])
            .current_dir(&ws)
            .reliable_output()
            .expect("host control"),
        Launcher::Sandbox(flags) => {
            h.sandbox(&ws, flags, &script).reliable_output().expect("ah sandbox")
        }
        Launcher::AgentStart(flags) => h
            .agent_start(&ws, label, flags, &script)
            .reliable_output()
            .expect("ah agent start"),
    };
    h.record(&format!("{label} {launcher:?}"), &out);
    let text = std::fs::read_to_string(&report).unwrap_or_default();
    h.note(format!("{label} report:\n{text}"));
    let parsed = terminal_probe::parse(&text);
    if !parsed.contains_key("child_winsize") {
        h.fail(format!(
            "{label}: the probe did not run to its end: {text:?}"
        ));
    }
    parsed
}

/// The probe through `launcher`, whose filter holds `arches`, must find every
/// injection refused, against the unfiltered control (see
/// [`terminal_probe::failures`]).
fn assert_refused(test: &str, launcher: Launcher, arches: terminal_probe::Arches) {
    let mut h = Harness::new(test);
    if !terminal_probe::I386_PROVEN {
        h.note("NOT PROVEN HERE: the i386 entry point (not an x86_64 machine)");
    }
    let control = probe_through(&mut h, "control", Launcher::Host);
    if let Some(reason) = terminal_probe::inherited_filter(&control) {
        h.note(&reason);
        ci_skip_tracker::skip_void!(reason.as_str());
    }
    if terminal_probe::I386_PROVEN && !terminal_probe::i386_here(&control) {
        h.note("NOT PROVEN HERE: the i386 entry point (this kernel has no ia32 emulation)");
    }
    let inside = probe_through(&mut h, "inside", launcher);
    let found = terminal_probe::failures(&control, &inside, arches);
    if !found.is_empty() {
        h.fail(format!("{launcher:?}: {}", found.join("; ")));
    }
}

/// `ah sandbox` with `containers` off: the namespace-creation filter holds
/// the terminal rules.
#[test]
fn ah_sandbox_refuses_terminal_injection_without_containers() {
    assert_refused(
        "ah_sandbox_refuses_terminal_injection_without_containers",
        Launcher::Sandbox(&["--allow-containers", "no"]),
        terminal_probe::Arches::NativeOnly,
    );
}

/// `ah sandbox` with `containers` on, where no other filter is installed:
/// the terminal filter holds, and it holds the 32-bit architectures, so an
/// ordinary 32-bit call works while both requests answer `EPERM` there too.
#[test]
fn ah_sandbox_refuses_terminal_injection_with_containers() {
    assert_refused(
        "ah_sandbox_refuses_terminal_injection_with_containers",
        Launcher::Sandbox(&["--allow-containers", "yes"]),
        terminal_probe::Arches::With32Bit,
    );
}

/// The agent's sandbox under `ah agent start`, with `containers` on (the
/// launch with the least filtering): the stand-in agent and its child cannot
/// inject terminal input.
#[test]
fn ah_agent_start_refuses_terminal_injection_of_the_agent() {
    assert_refused(
        "ah_agent_start_refuses_terminal_injection_of_the_agent",
        Launcher::AgentStart(&["--allow-containers", "yes"]),
        terminal_probe::Arches::With32Bit,
    );
}

/// With `containers` on, the terminal filter keeps a container runtime
/// starting inside `ah sandbox`: `unshare -Ur true` creates a user
/// namespace, as on the host (the control). `podman unshare true` cannot
/// fully work there whatever the filter (one uid mapped, NO_NEW_PRIVS keeps
/// `newuidmap` from elevating, `HOME` read-only: §9), so its half asserts
/// what the filter could break: podman is not killed by a signal (a `SIGSYS`
/// for a call of an architecture the filter does not hold) and reports no
/// bad system call; its result inside and on the host is recorded. Whether it
/// gets as far as without the filter is not proven here (there is no sandbox
/// without it to compare). Without podman on `PATH` that half is named not
/// run here.
#[test]
fn ah_sandbox_with_containers_still_starts_a_container_runtime() {
    const TEST: &str = "ah_sandbox_with_containers_still_starts_a_container_runtime";
    let mut h = Harness::new(TEST);
    let Some(unshare) = tool("unshare") else {
        h.fail("unshare (util-linux) is required on PATH")
    };
    let podman = tool("podman");
    if podman.is_none() {
        h.note("NOT RUN HERE: podman unshare (podman is not on PATH)");
    }
    let observe = |h: &mut Harness, label: &str, inside: bool| -> BTreeMap<String, String> {
        let ws = h.workspace(label);
        let report = ws.join("runtime.out");
        // podman keeps its storage under `HOME` and its pause process under
        // `XDG_RUNTIME_DIR`: both in this test's scratch tree, never the
        // user's own.
        let runtime_dir = ws.join("run");
        {
            use std::os::unix::fs::DirBuilderExt as _;
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&runtime_dir)
                .expect("runtime dir");
        }
        let mut script = format!(
            "export HOME={home} XDG_RUNTIME_DIR={run}\n\
             if {unshare} -Ur true 2>/dev/null; then echo userns=ok; else echo userns=failed; fi > {report}\n",
            home = h.home().display(),
            run = runtime_dir.display(),
            report = report.display()
        );
        if let Some(podman) = &podman {
            script.push_str(&format!(
                "{podman} unshare true >/dev/null 2>{err}; echo podman_rc=$? >> {report}\n",
                err = ws.join("podman.err").display(),
                report = report.display()
            ));
        }
        script.push_str(&format!("echo done=1 >> {}\n", report.display()));
        let out = if inside {
            h.sandbox(&ws, &["--allow-containers", "yes"], &script)
                .reliable_output()
                .expect("ah sandbox")
        } else {
            Command::new("/bin/sh")
                .args(["-c", &script])
                .current_dir(&ws)
                .reliable_output()
                .expect("host control")
        };
        h.record(label, &out);
        let text = std::fs::read_to_string(&report).unwrap_or_default();
        let errors = std::fs::read_to_string(ws.join("podman.err")).unwrap_or_default();
        h.note(format!("{label}: {text}\npodman stderr: {errors}"));
        let mut seen: BTreeMap<String, String> = text
            .lines()
            .filter_map(|line| line.trim_end().split_once('='))
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let bad = errors.to_lowercase().contains("bad system call");
        seen.insert("bad_syscall".to_string(), bad.to_string());
        seen
    };
    let host = observe(&mut h, "runtime-host", false);
    let inside = observe(&mut h, "runtime-inside", true);
    for (what, report) in [("host", &host), ("inside", &inside)] {
        if !report.contains_key("done") {
            h.fail(format!(
                "{what}: the runtime probe did not run to its end: {report:?}"
            ));
        }
    }
    if host.get("userns").map(String::as_str) != Some("ok") {
        h.fail(format!(
            "control: the host cannot create a user namespace: {host:?}"
        ));
    }
    if inside.get("userns") != host.get("userns") {
        h.fail(format!(
            "inside `ah sandbox --allow-containers yes` the user namespace got {inside:?}, on the host {host:?}"
        ));
    }
    if podman.is_some() {
        let rc = inside.get("podman_rc").and_then(|rc| rc.parse::<i32>().ok());
        h.note(format!(
            "podman unshare: inside rc {rc:?}, on the host rc {:?} (recorded, not compared)",
            host.get("podman_rc")
        ));
        if rc.is_none_or(|rc| rc >= 128) {
            h.fail(format!(
                "inside: podman unshare was killed by a signal or did not report (rc {rc:?})"
            ));
        }
        if inside.get("bad_syscall").map(String::as_str) != Some("false") {
            h.fail("inside: podman reports a bad system call (see the log)");
        }
    }
}
