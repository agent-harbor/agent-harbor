// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Sandbox Profiles SBP-M4: a sandbox setting no Linux `local` launch path
//! enforces is refused before anything is launched, naming the field, never
//! silently ignored (`specs/Sandboxing/Sandbox-Spec.md` § "Backend
//! admission"; `milestones/2026-09-29-Sandbox-Profiles.milestones.org`,
//! SBP-M4).
//!
//! Each case runs the real `ah` binary, `ah sandbox` or `ah agent start`,
//! with one setting at a value its launch path was measured not to enforce
//! (from inside the sandbox, against an unconfined control): `vms = false`
//! (no launcher reads it), `debug = false` (ptrace is not denied), a
//! `mmap-exec` policy other than `allow` or an allowlist (no launcher reads
//! them). The setting comes from a flag, from an `AH_SANDBOX_*` variable or
//! from the user configuration. Each must exit `2` with
//! `sandbox_field_not_enforced`, the field's name and "not enforced on this
//! backend yet", and the command it was given must not have run: it would
//! have created a marker file in the workspace, and the marker is absent.
//!
//! Controls: the same launch with no setting runs the command (the marker
//! appears), so an absent marker is the refusal, not a command that could
//! never run; and the values the path enforces are admitted and run:
//! `--tmpfs-size` and `--allow-containers no` on both paths, `--allow-kvm
//! yes`, and `--no-escape`, whose refusal waits on the REST `local-sandbox`
//! substrate's specification. `ah_sandbox_enforces_tmpfs_size` and
//! `ah_agent_start_enforces_tmpfs_size` observe a value admitted because it
//! is enforced: each path's private `/tmp` refuses a write beyond
//! `--tmpfs-size` that it takes at the default size, and the host takes.
//! `containers_false_denies_user_namespaces_on_both_paths` observes the
//! other: under `containers = false` neither path's sandbox lets the
//! workload create a user namespace, which it creates under `containers =
//! true` and on the host.
//!
//! `a_hidden_or_overlaid_place_is_refused_in_the_dynamic_mode_before_launching`
//! and `a_task_that_drops_a_hidden_or_overlaid_place_is_refused` hold the same
//! for `--blacklist` / `blacklist-paths` and `--overlay` / `overlay-paths`,
//! which only the static mode applies (`sandbox_keys_conflict`).
//!
//! **Mocks, and why.** `ah agent start` launches a stand-in `claude`
//! (`AH_CLAUDE_BINARY`, a shell script) whose only act is to create the
//! marker or run a probe, as `agent_start_configured_limits_linux.rs` does:
//! the question is whether the launch reaches the agent at all, and what the
//! sandbox around it allows, not what the agent does. Everything else is real:
//! the `ah` binary, the resolver, admission, and for the controls the
//! sandbox and its delegated cgroup.
//!
//! Run with `just test-rust-package-focused ah-cli -E
//! "binary_id(=ah-cli::sandbox_unenforced_refusals_linux)"`.

#![cfg(target_os = "linux")]

use ah_process_output::ReliableOutput as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const AH: &str = env!("CARGO_BIN_EXE_ah");

/// The file the launched command creates in its workspace.
const MARKER: &str = "launched.marker";

/// The test's scratch tree and log.
struct Harness {
    scratch: tempfile::TempDir,
    log_path: PathBuf,
    log: std::fs::File,
}

impl Harness {
    fn new(test: &str) -> Self {
        let scratch = tempfile::Builder::new()
            .prefix("ah-unenforced-")
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .expect("scratch dir");
        for dir in ["home/ah", "bin"] {
            std::fs::create_dir_all(scratch.path().join(dir)).expect("scratch subdir");
        }
        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/sandbox_unenforced_refusals_linux");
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

    /// Write (or, with `None`, remove) the user configuration `ah` reads
    /// (`$AH_HOME/config.toml`).
    fn user_config(&self, toml: Option<&str>) {
        let path = self.home().join("ah").join("config.toml");
        match toml {
            Some(text) => std::fs::write(&path, text).expect("user configuration"),
            None => {
                let _ = std::fs::remove_file(&path);
            }
        }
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
}

/// Where a setting comes from.
#[derive(Clone, Copy, Debug)]
enum Source<'a> {
    /// Command-line flags.
    Flags(&'a [&'a str]),
    /// An environment variable and its value.
    Env(&'a str, &'a str),
    /// The user configuration's text.
    Config(&'a str),
}

/// A launch path under test.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Launcher {
    Sandbox,
    AgentStart,
}

/// The `ah agent start` command that launches, in `ws`, a stand-in `claude`
/// (`AH_CLAUDE_BINARY`, a shell script named after `label`) whose only act
/// is `body`.
fn agent_start(h: &Harness, ws: &Path, label: &str, flags: &[&str], body: &str) -> Command {
    let agent = h.scratch.path().join("bin").join(format!("claude-{label}"));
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
        std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let mut command = h.ah(ws);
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

/// Run one launch of `path` with `source` in a fresh workspace; the command
/// it runs creates [`MARKER`] there. Returns the output and whether the
/// marker exists afterwards.
fn launch(h: &mut Harness, label: &str, path: Launcher, source: Source<'_>) -> (Output, bool) {
    let ws = h.workspace(label);
    let marker = ws.join(MARKER);
    let (flags, env, config): (&[&str], Option<(&str, &str)>, Option<&str>) = match source {
        Source::Flags(flags) => (flags, None, None),
        Source::Env(name, value) => (&[], Some((name, value)), None),
        Source::Config(text) => (&[], None, Some(text)),
    };
    h.user_config(config);
    let touch = format!("touch {}", marker.display());
    let mut command = match path {
        Launcher::Sandbox => {
            let mut command = h.ah(&ws);
            command
                .arg("sandbox")
                .args(flags)
                .args(["--fs-snapshots", "disable", "--", "/bin/sh", "-c"])
                .arg(touch);
            command
        }
        Launcher::AgentStart => agent_start(h, &ws, label, flags, &touch),
    };
    if let Some((name, value)) = env {
        command.env(name, value);
    }
    let out = command.reliable_output().expect("ah");
    h.record(&format!("{path:?} [{label}] {source:?}"), &out);
    h.user_config(None);
    (out, marker.exists())
}

/// The launch must be refused naming `field`, and nothing launched.
fn expect_refused(h: &mut Harness, label: &str, path: Launcher, source: Source<'_>, field: &str) {
    let (out, launched) = launch(h, label, path, source);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    if launched {
        h.fail(format!(
            "{path:?} {source:?}: the command ran, so the setting was ignored rather than refused"
        ));
    }
    if out.status.code() != Some(2) {
        h.fail(format!(
            "{path:?} {source:?}: exit {:?}, not 2 (sandbox_field_not_enforced)",
            out.status
        ));
    }
    for needle in [
        "sandbox_field_not_enforced",
        &format!("`{field}`"),
        "not enforced on this backend yet",
    ] {
        if !stderr.contains(needle) {
            h.fail(format!(
                "{path:?} {source:?}: stderr does not name {needle:?}: {stderr}"
            ));
        }
    }
}

/// The launch must run its command.
fn expect_launched(h: &mut Harness, label: &str, path: Launcher, source: Source<'_>) {
    let (out, launched) = launch(h, label, path, source);
    if !launched || !out.status.success() {
        h.fail(format!(
            "{path:?} {source:?}: exit {:?}, marker {launched}; the control must run its \
             command (vacuity)",
            out.status
        ));
    }
}

/// `out` is a refusal of `key` for `entry`: exit 2, and stderr names the
/// setting, the entry and `instead`.
fn require_path_list_refusal(
    h: &mut Harness,
    what: &str,
    out: &Output,
    key: &str,
    entry: &str,
    instead: &str,
) {
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    if out.status.code() != Some(2) {
        h.fail(format!(
            "{what}: exit {:?}, not 2 (sandbox_keys_conflict): {stderr}",
            out.status
        ));
    }
    for needle in [
        "sandbox_keys_conflict",
        &format!("sandbox.{key} names {entry:?}"),
        instead,
    ] {
        if !stderr.contains(needle) {
            h.fail(format!("{what}: stderr does not name {needle:?}: {stderr}"));
        }
    }
}

/// The two lists and their flags.
const PATH_LISTS: [(&str, &str); 2] = [
    ("blacklist-paths", "--blacklist"),
    ("overlay-paths", "--overlay"),
];

/// A launch in the dynamic mode, the default, whose settings hide or overlay a
/// place is refused before its command runs, on both launch paths and by the
/// direct launcher (also a detached one, by the command itself), whether a
/// flag, the user's configuration or an administrator's file names the place.
/// Controls: the same launch with an empty list runs its command, and one whose
/// configuration selects the static mode is not refused for the list.
#[test]
fn a_hidden_or_overlaid_place_is_refused_in_the_dynamic_mode_before_launching() {
    let mut h = Harness::new("path_lists_dynamic");
    let place = h.scratch.path().join("place");
    std::fs::create_dir_all(&place).expect("the named place");
    let place = place.to_str().expect("UTF-8").to_string();
    for (key, flag) in PATH_LISTS {
        let config = format!("[sandbox]\n{key} = [{place:?}]\n");
        let empty = format!("[sandbox]\n{key} = []\n");
        for path in [Launcher::Sandbox, Launcher::AgentStart] {
            for (source, given) in [
                ("flag", Source::Flags(&[flag, &place])),
                ("config", Source::Config(&config)),
            ] {
                let label = format!("{key}-{path:?}-{source}");
                let (out, launched) = launch(&mut h, &label, path, given);
                if launched {
                    h.fail(format!("{label}: the command ran without the setting"));
                }
                require_path_list_refusal(&mut h, &label, &out, key, &place, "static mode");
            }
            expect_launched(
                &mut h,
                &format!("{key}-{path:?}-empty"),
                path,
                Source::Config(&empty),
            );
            let label = format!("{key}-{path:?}-static");
            let fixed = format!("[sandbox]\nmode = \"static\"\n{key} = [{place:?}]\n");
            let (out, _) = launch(&mut h, &label, path, Source::Config(&fixed));
            let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
            if stderr.contains("sandbox_keys_conflict") {
                h.fail(format!(
                    "{label}: refused in the mode that applies it: {stderr}"
                ));
            }
        }

        // An administrator's file, with no flag and no user configuration.
        let managed = h.scratch.path().join(format!("managed-{key}.toml"));
        std::fs::write(&managed, &config).expect("the managed configuration");
        for path in [Launcher::Sandbox, Launcher::AgentStart] {
            let what = format!("{key}-{path:?}-managed");
            let ws = h.workspace(&what);
            let touch = format!("touch {}", ws.join(MARKER).display());
            let mut command = match path {
                Launcher::Sandbox => {
                    let mut command = h.ah(&ws);
                    command
                        .args(["sandbox", "--fs-snapshots", "disable", "--"])
                        .args(["/bin/sh", "-c"])
                        .arg(touch);
                    command
                }
                Launcher::AgentStart => agent_start(&h, &ws, &what, &[], &touch),
            };
            let out = command.env("AH_MANAGED_CONFIG", &managed).reliable_output().expect("ah");
            h.record(&what, &out);
            if ws.join(MARKER).exists() {
                h.fail(format!("{what}: the command ran without the setting"));
            }
            require_path_list_refusal(&mut h, &what, &out, key, &place, "static mode");
        }

        // The direct launcher, which would detach: the command itself refuses.
        let ws = h.workspace(&format!("{key}-detached"));
        let out = h
            .ah(&ws)
            .args(["claude", "--detach", "--working-copy", "in-place", flag])
            .arg(&place)
            .arg("hi")
            .env("AH_CLAUDE_BINARY", h.scratch.path().join("no-such-agent"))
            .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
            // Were it not refused, it would start this home's daemon.
            .env("AH_DAEMON_CLIENT_NO_AUTOSPAWN", "1")
            .reliable_output()
            .expect("ah");
        let what = format!("{key} ah claude --detach");
        h.record(&what, &out);
        require_path_list_refusal(&mut h, &what, &out, key, &place, "static mode");
    }
}

/// `ah task create` refuses a hidden or an overlaid place its agent's launch
/// would not apply: on this machine in the dynamic mode; for a server and for
/// a schedule in every mode, since neither request carries it. Nothing can be
/// started by this test: the first two print their plan and end (`--dry-run`),
/// and at the server's address nothing listens. Control: the same plan without
/// the list, and on this machine with it in the static mode, is printed.
#[test]
fn a_task_that_drops_a_hidden_or_overlaid_place_is_refused() {
    const NOBODY: &str = "http://127.0.0.1:9";
    let mut h = Harness::new("path_lists_task");
    let run = |h: &mut Harness, what: &str, more: &[&str]| {
        let ws = h.workspace(what);
        let out = h
            .ah(&ws)
            .args(["task", "create", "made-by-the-task", "--prompt", "hi"])
            .args(["--non-interactive", "--agent", "claude"])
            .args(more)
            .env("AH_DAEMON_CLIENT_NO_AUTOSPAWN", "1")
            .reliable_output()
            .expect("ah");
        h.record(what, &out);
        out
    };
    for (key, flag) in PATH_LISTS {
        let list = [flag, "/srv/place"];
        let here = ["--execution", "local", "--dry-run"];
        let server = ["--remote-server", NOBODY, "--dry-run"];
        let schedule = ["--remote-server", NOBODY, "--schedule", "0 3 * * *"];
        let fixed = ["--sandbox-mode", "static"];
        for (name, more, instead) in [
            ("here", [&list[..], &here].concat(), "static mode"),
            (
                "here-detached",
                [&list[..], &here, &["--detach"]].concat(),
                "static mode",
            ),
            (
                "server",
                [&list[..], &server, &fixed].concat(),
                "a task sent to a server",
            ),
            (
                "schedule",
                [&list[..], &schedule, &fixed].concat(),
                "a scheduled task",
            ),
        ] {
            let what = format!("{key}-{name}");
            let out = run(&mut h, &what, &more);
            require_path_list_refusal(&mut h, &what, &out, key, "/srv/place", instead);
        }
        for (name, more) in [
            ("here-static", [&list[..], &here, &fixed].concat()),
            ("server-no-list", server.to_vec()),
            // No sandbox was asked for, so the list is about nothing.
            (
                "server-no-sandbox",
                [&list[..], &server, &["--no-sandbox"]].concat(),
            ),
        ] {
            let what = format!("{key}-{name}");
            let out = run(&mut h, &what, &more);
            if !out.status.success() {
                h.fail(format!("{what}: the control was refused: {:?}", out.status));
            }
        }
    }
}

/// The unenforced values both launch paths refuse, by flag.
const REFUSED_ON_BOTH: &[(&str, &[&str], &str)] = &[
    ("vms-no", &["--allow-vms", "no"], "nesting.vms"),
    ("debug-no", &["--debug", "no"], "process.debug"),
    (
        "mmap-deny",
        &["--mmap-exec-policy", "deny"],
        "process.mmap_exec.policy",
    ),
    (
        "mmap-allowlist",
        &[
            "--mmap-exec-policy",
            "deny-with-allowlist",
            "--mmap-exec-allow",
            "/usr/bin/env",
        ],
        "process.mmap_exec.policy",
    ),
    (
        "mmap-allow-only",
        &["--mmap-exec-allow", "/usr/bin/env"],
        "process.mmap_exec.allowlist",
    ),
];

#[test]
fn ah_sandbox_refuses_each_unenforced_value_before_launching() {
    let mut h = Harness::new("ah_sandbox_refuses_each_unenforced_value_before_launching");
    expect_launched(
        &mut h,
        "sandbox-control",
        Launcher::Sandbox,
        Source::Flags(&[]),
    );
    for (label, flags, field) in REFUSED_ON_BOTH {
        expect_refused(
            &mut h,
            &format!("sandbox-{label}"),
            Launcher::Sandbox,
            Source::Flags(flags),
            field,
        );
    }
    expect_refused(
        &mut h,
        "sandbox-env-debug",
        Launcher::Sandbox,
        Source::Env("AH_SANDBOX_DEBUG", "no"),
        "process.debug",
    );
    expect_refused(
        &mut h,
        "sandbox-config-vms",
        Launcher::Sandbox,
        Source::Config("[sandbox]\nvm = false\n"),
        "nesting.vms",
    );
    // What `ah sandbox` enforces (or still admits) runs; that it enforces
    // `--tmpfs-size` is `ah_sandbox_enforces_tmpfs_size`, and that it
    // enforces `containers = false` (from a flag or the configuration) is
    // `containers_false_denies_user_namespaces_on_both_paths`.
    expect_launched(
        &mut h,
        "sandbox-config-containers",
        Launcher::Sandbox,
        Source::Config("[sandbox]\ncontainers = false\n"),
    );
    for (label, flags) in [
        ("sandbox-tmpfs", &["--tmpfs-size", "8M"][..]),
        ("sandbox-containers-no", &["--allow-containers", "no"][..]),
        ("sandbox-kvm-yes", &["--allow-kvm", "yes"][..]),
        ("sandbox-no-escape", &["--no-escape"][..]),
    ] {
        expect_launched(&mut h, label, Launcher::Sandbox, Source::Flags(flags));
    }
    // A nested sandbox starts by creating a user namespace, which
    // `containers = false` denies: `--allow-nested-sandbox yes` with it is
    // refused before launch (exit 2, `sandbox_keys_conflict`), while
    // `--allow-containers no` alone runs (above).
    let (out, launched) = launch(
        &mut h,
        "sandbox-nested-containers-no",
        Launcher::Sandbox,
        Source::Flags(&["--allow-containers", "no", "--allow-nested-sandbox", "yes"]),
    );
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    if launched
        || out.status.code() != Some(2)
        || !stderr.contains("sandbox_keys_conflict")
        || !stderr.contains("`allow-nested-sandbox`")
    {
        h.fail(format!(
            "--allow-nested-sandbox yes with --allow-containers no: exit {:?}, marker \
             {launched}; it must be refused with exit 2 naming the flag: {stderr}",
            out.status
        ));
    }
}

#[test]
fn ah_agent_start_refuses_each_unenforced_value_before_launching() {
    let mut h = Harness::new("ah_agent_start_refuses_each_unenforced_value_before_launching");
    expect_launched(
        &mut h,
        "agent-control",
        Launcher::AgentStart,
        Source::Flags(&[]),
    );
    for (label, flags, field) in REFUSED_ON_BOTH {
        expect_refused(
            &mut h,
            &format!("agent-{label}"),
            Launcher::AgentStart,
            Source::Flags(flags),
            field,
        );
    }
    // `ah agent start` sizes its private /tmp from `tmpfs-size`
    // (`ah_agent_start_enforces_tmpfs_size`) and denies namespace creation
    // under `containers = false`
    // (`containers_false_denies_user_namespaces_on_both_paths`): admitted.
    expect_launched(
        &mut h,
        "agent-containers-no",
        Launcher::AgentStart,
        Source::Flags(&["--allow-containers", "no"]),
    );
    expect_launched(
        &mut h,
        "agent-tmpfs",
        Launcher::AgentStart,
        Source::Flags(&["--tmpfs-size", "8M"]),
    );
    expect_launched(
        &mut h,
        "agent-config-tmpfs",
        Launcher::AgentStart,
        Source::Config("[sandbox]\ntmpfs-size = \"64m\"\n"),
    );
    expect_refused(
        &mut h,
        "agent-env-debug",
        Launcher::AgentStart,
        Source::Env("AH_SANDBOX_DEBUG", "no"),
        "process.debug",
    );
    // A memory limit alone moves `tmpfs-size`'s default, not a setting of
    // it: admitted.
    expect_launched(
        &mut h,
        "agent-memory-only",
        Launcher::AgentStart,
        Source::Flags(&["--memory-max", "2G"]),
    );
}

/// The absolute path of `program` on `PATH`, so the script below does not
/// depend on the sandbox's `PATH`. Links are kept: coreutils is one
/// multi-call binary that dispatches on the name it is run as.
fn tool(program: &str) -> String {
    let output = Command::new("sh")
        .args(["-c", &format!("command -v {program}")])
        .reliable_output()
        .expect("sh");
    let found = String::from_utf8_lossy(&output.stdout).trim().to_string();
    assert!(
        output.status.success() && found.starts_with('/'),
        "this test needs `{program}` on PATH"
    );
    found
}

/// `ah sandbox`'s `tmpfs_size` cell is ✓ (which is why it is admitted there):
/// under `--tmpfs-size 8M` a 16 MiB write into `/tmp` fails, while the same
/// write succeeds in a sandbox at the default size and on the host (the
/// unconfined control).
#[test]
fn ah_sandbox_enforces_tmpfs_size() {
    let mut h = Harness::new("ah_sandbox_enforces_tmpfs_size");
    let (dd, rm) = (tool("dd"), tool("rm"));
    let fill = |out: &Path| {
        format!(
            "if {dd} if=/dev/zero of=/tmp/ah-unenforced-fill bs=1M count=16 2>/dev/null; \
             then echo fill=ok; else echo fill=failed; fi > {out}; {rm} -f /tmp/ah-unenforced-fill",
            out = out.display()
        )
    };
    let observe = |h: &mut Harness, label: &str, flags: Option<&[&str]>| -> String {
        let ws = h.workspace(label);
        let out_file = ws.join("fill.out");
        let out = match flags {
            Some(flags) => h
                .ah(&ws)
                .arg("sandbox")
                .args(flags)
                .args(["--fs-snapshots", "disable", "--", "/bin/sh", "-c"])
                .arg(fill(&out_file))
                .reliable_output()
                .expect("ah sandbox"),
            None => Command::new("/bin/sh")
                .args(["-c", &fill(&out_file)])
                .current_dir(&ws)
                .reliable_output()
                .expect("host control"),
        };
        h.record(label, &out);
        let seen = std::fs::read_to_string(&out_file).unwrap_or_default();
        h.note(format!("{label}: {seen}"));
        seen.trim().to_string()
    };
    let host = observe(&mut h, "tmpfs-host", None);
    let default = observe(&mut h, "tmpfs-default", Some(&[]));
    let small = observe(&mut h, "tmpfs-8m", Some(&["--tmpfs-size", "8M"]));
    if host != "fill=ok" || default != "fill=ok" {
        h.fail(format!(
            "control: a 16 MiB write into /tmp must succeed on the host ({host:?}) and at the \
             default size ({default:?}) (vacuity)"
        ));
    }
    if small != "fill=failed" {
        h.fail(format!(
            "--tmpfs-size 8M: a 16 MiB write into /tmp gave {small:?}, not fill=failed"
        ));
    }
}

/// The `/tmp` probe, as a shell script: the size of `/tmp` in KiB (`df -Pk`)
/// and whether a 16 MiB write into it succeeds, as `tmp_kb=` and `fill=`
/// lines in `out`. Every tool is named by its absolute path, so the
/// sandbox's `PATH` does not matter.
fn tmp_probe(out: &Path) -> String {
    let (df, tail, dd, rm) = (tool("df"), tool("tail"), tool("dd"), tool("rm"));
    format!(
        "set -- $({df} -Pk /tmp | {tail} -n 1); echo \"tmp_kb=$2\" > {out}\n\
         if {dd} if=/dev/zero of=/tmp/ah-tmpfs-fill bs=1M count=16 2>/dev/null; \
         then echo fill=ok; else echo fill=failed; fi >> {out}\n\
         {rm} -f /tmp/ah-tmpfs-fill",
        out = out.display()
    )
}

/// What [`tmp_probe`] saw: the size of `/tmp` in KiB and the write's
/// outcome. A probe that never ran fails the test (vacuity).
fn tmp_seen(h: &mut Harness, label: &str, out_file: &Path) -> (u64, String) {
    let text = std::fs::read_to_string(out_file).unwrap_or_default();
    h.note(format!("{label}: {text}"));
    let field = |key: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
            .map(str::to_string)
    };
    match (
        field("tmp_kb").and_then(|kb| kb.parse().ok()),
        field("fill"),
    ) {
        (Some(kb), Some(fill)) => (kb, fill),
        _ => h.fail(format!(
            "{label}: the /tmp probe did not run ({}): {text:?}",
            out_file.display()
        )),
    }
}

/// `ah agent start`'s `tmpfs_size` cell is ✓: under `--tmpfs-size 8M` the
/// agent's private `/tmp` is 8192 KiB and a 16 MiB write into it fails;
/// with `--memory-max 2G` alone it is the default that limit gives (half of
/// it, 1 GiB); with nothing set it is the same default `ah sandbox` gives
/// (half of the host-relative `memory-max`). Controls: the write succeeds
/// at the default size and on the host.
#[test]
fn ah_agent_start_enforces_tmpfs_size() {
    let mut h = Harness::new("ah_agent_start_enforces_tmpfs_size");
    let observe = |h: &mut Harness, label: &str, launcher: Option<Launcher>, flags: &[&str]| {
        let ws = h.workspace(label);
        let out_file = ws.join("tmp.out");
        let probe = tmp_probe(&out_file);
        let out = match launcher {
            Some(Launcher::AgentStart) => agent_start(h, &ws, label, flags, &probe)
                .reliable_output()
                .expect("ah agent start"),
            Some(Launcher::Sandbox) => h
                .ah(&ws)
                .arg("sandbox")
                .args(flags)
                .args(["--fs-snapshots", "disable", "--", "/bin/sh", "-c"])
                .arg(&probe)
                .reliable_output()
                .expect("ah sandbox"),
            None => Command::new("/bin/sh")
                .args(["-c", &probe])
                .current_dir(&ws)
                .reliable_output()
                .expect("host control"),
        };
        h.record(label, &out);
        tmp_seen(h, label, &out_file)
    };
    let (_, host_fill) = observe(&mut h, "tmp-host", None, &[]);
    let (sandbox_kb, _) = observe(&mut h, "tmp-sandbox-default", Some(Launcher::Sandbox), &[]);
    let (default_kb, default_fill) =
        observe(&mut h, "tmp-agent-default", Some(Launcher::AgentStart), &[]);
    let (memory_kb, _) = observe(
        &mut h,
        "tmp-agent-memory-2g",
        Some(Launcher::AgentStart),
        &["--memory-max", "2G"],
    );
    let (small_kb, small_fill) = observe(
        &mut h,
        "tmp-agent-8m",
        Some(Launcher::AgentStart),
        &["--tmpfs-size", "8M"],
    );
    if host_fill != "ok" || default_fill != "ok" {
        h.fail(format!(
            "control: a 16 MiB write into /tmp must succeed on the host ({host_fill:?}) and in \
             the agent's sandbox at the default size ({default_fill:?}) (vacuity)"
        ));
    }
    if (small_kb, small_fill.as_str()) != (8 * 1024, "failed") {
        h.fail(format!(
            "--tmpfs-size 8M: the agent's /tmp is {small_kb} KiB and a 16 MiB write gave \
             fill={small_fill}, not 8192 KiB and fill=failed"
        ));
    }
    if memory_kb != 1024 * 1024 {
        h.fail(format!(
            "--memory-max 2G: the agent's /tmp is {memory_kb} KiB, not the 1048576 KiB \
             (half of memory-max) tmpfs-size defaults to"
        ));
    }
    if default_kb != sandbox_kb {
        h.fail(format!(
            "with nothing set the agent's /tmp is {default_kb} KiB, but ah sandbox's is \
             {sandbox_kb} KiB: both take tmpfs-size's default"
        ));
    }
}

/// The `/dev/fuse` probe, as a shell script: the device numbers `/dev/fuse`
/// resolves to (`stat -L`; a hidden device is a covering `/dev/null` bind,
/// `1:3`) and whether opening it read-write succeeds, as a `dev_fuse=` line
/// in `out`, and `/dev/mem`'s numbers as `dev_mem=`: the sandbox always
/// hides `/dev/mem` under that bind, so it shows the probe sees a hidden
/// device as hidden.
fn fuse_probe(out: &Path) -> String {
    let stat = tool("stat");
    format!(
        "if [ -e /dev/fuse ]; then t=$({stat} -L -c %t:%T /dev/fuse); else t=absent; fi\n\
         if ( exec 3<>/dev/fuse ) 2>/dev/null; then o=open; else o=denied; fi\n\
         echo \"dev_fuse=$t,$o\" > {out}\n\
         if [ -e /dev/mem ]; then m=$({stat} -L -c %t:%T /dev/mem); else m=absent; fi\n\
         echo \"dev_mem=$m\" >> {out}",
        out = out.display()
    )
}

/// `ah agent start` honours `containers = true` (the `local` default) as
/// `ah sandbox` does: the agent's `/dev/fuse` is the host's device (its
/// numbers, openable read-write), from the default, `--allow-containers
/// yes` and a configured `containers = true`. Controls: the host's
/// `/dev/fuse` is not the hidden bind's `1:3`, and `ah sandbox` with the
/// default sees the host's device too; inside the agent's sandbox the
/// always-hidden `/dev/mem` reads `1:3`, so the probe tells a hidden device
/// apart, and under `--allow-containers no` the agent's `/dev/fuse` is that
/// hidden bind. A host without `/dev/fuse` records a skip.
#[test]
fn ah_agent_start_exposes_dev_fuse_with_containers() {
    const TEST: &str = "ah_agent_start_exposes_dev_fuse_with_containers";
    if !Path::new("/dev/fuse").exists() {
        let reason = "the host has no /dev/fuse to expose";
        ci_skip_tracker::record_skipped_test(TEST, reason);
        #[allow(clippy::disallowed_methods)] // test-only skip diagnostic
        {
            eprintln!("SKIPPED {TEST}: {reason}");
        }
        return;
    }
    let mut h = Harness::new(TEST);
    let observe = |h: &mut Harness, label: &str, launcher: Option<Launcher>, flags: &[&str]| {
        let ws = h.workspace(label);
        let out_file = ws.join("fuse.out");
        let probe = fuse_probe(&out_file);
        let out = match launcher {
            Some(Launcher::AgentStart) => agent_start(h, &ws, label, flags, &probe)
                .reliable_output()
                .expect("ah agent start"),
            Some(Launcher::Sandbox) => h
                .ah(&ws)
                .arg("sandbox")
                .args(flags)
                .args(["--fs-snapshots", "disable", "--", "/bin/sh", "-c"])
                .arg(&probe)
                .reliable_output()
                .expect("ah sandbox"),
            None => Command::new("/bin/sh")
                .args(["-c", &probe])
                .current_dir(&ws)
                .reliable_output()
                .expect("host control"),
        };
        h.record(label, &out);
        h.user_config(None);
        let text = std::fs::read_to_string(&out_file).unwrap_or_default();
        h.note(format!("{label}: {text}"));
        let field = |key: &str| {
            text.lines()
                .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
                .map(str::to_string)
        };
        match (field("dev_fuse"), field("dev_mem")) {
            (Some(fuse), Some(mem)) => (fuse, mem),
            _ => h.fail(format!(
                "{label}: the /dev/fuse probe did not run ({}): {text:?}",
                out_file.display()
            )),
        }
    };
    let (host, host_mem) = observe(&mut h, "fuse-host", None, &[]);
    if !host.ends_with(",open") || host.starts_with("1:3,") {
        h.fail(format!(
            "control: the host's /dev/fuse is {host}; it must open and not be the hidden \
             bind's 1:3 (vacuity)"
        ));
    }
    let (sandbox, _) = observe(&mut h, "fuse-sandbox-default", Some(Launcher::Sandbox), &[]);
    if sandbox != host {
        h.fail(format!(
            "control: ah sandbox's /dev/fuse is {sandbox}, not the host's {host}"
        ));
    }
    let mut agent_mem = String::new();
    for (label, flags, config) in [
        ("fuse-agent-default", &[][..], None),
        ("fuse-agent-yes", &["--allow-containers", "yes"][..], None),
        (
            "fuse-agent-config",
            &[][..],
            Some("[sandbox]\ncontainers = true\n"),
        ),
    ] {
        h.user_config(config);
        let (agent, mem) = observe(&mut h, label, Some(Launcher::AgentStart), flags);
        if agent != host {
            h.fail(format!(
                "{label}: the agent's /dev/fuse is {agent}, not the host's {host}: \
                 containers = true is not honoured"
            ));
        }
        agent_mem = mem;
    }
    let (hidden, _) = observe(
        &mut h,
        "fuse-agent-no",
        Some(Launcher::AgentStart),
        &["--allow-containers", "no"],
    );
    if !hidden.starts_with("1:3,") {
        h.fail(format!(
            "--allow-containers no: the agent's /dev/fuse is {hidden}, not the hidden bind's \
             1:3 (negative control)"
        ));
    }
    if host_mem != "absent" && (host_mem == "1:3" || agent_mem != "1:3") {
        h.fail(format!(
            "control: /dev/mem is {host_mem} on the host and {agent_mem} in the agent's \
             sandbox; it must read the hidden bind's 1:3 only inside (vacuity)"
        ));
    }
}

/// The user-namespace probe's Python half: a raw `clone(CLONE_NEWUSER)`
/// (the call glibc's `clone3` fallback makes) and a raw
/// `unshare(CLONE_NEWUSER)`, each reported as `ok` or its errno, and
/// `ptrace(PTRACE_TRACEME)` in a forked child, which `containers` does not
/// govern (`debug = true`, the default, allows it). Written as
/// `clone_newuser=`, `unshare_newuser=` and `ptrace_traceme=` lines.
const USERNS_PY: &str = r#"
import ctypes, os, sys
CLONE_NEWUSER = 0x10000000
SIGCHLD = 17
PTRACE_TRACEME = 0
libc = ctypes.CDLL(None, use_errno=True)
libc.syscall.restype = ctypes.c_long
out = open(sys.argv[1], "a")
def errno_of(ret):
    return "ok" if ret >= 0 else "errno%d" % ctypes.get_errno()
nr_clone, nr_ptrace = {"x86_64": (56, 101), "aarch64": (220, 117)}[os.uname().machine]
zero = ctypes.c_ulong(0)
ret = libc.syscall(ctypes.c_long(nr_clone), ctypes.c_ulong(CLONE_NEWUSER | SIGCHLD),
                   zero, zero, zero, zero)
if ret == 0:
    os._exit(0)
if ret > 0:
    os.waitpid(ret, 0)
out.write("clone_newuser=%s\n" % errno_of(ret))
out.flush()
pid = os.fork()
if pid == 0:
    ret = libc.syscall(ctypes.c_long(nr_ptrace), ctypes.c_long(PTRACE_TRACEME), zero, zero, zero)
    os._exit(0 if ret == 0 else 100 + ctypes.get_errno())
_, status = os.waitpid(pid, 0)
code = os.waitstatus_to_exitcode(status)
out.write("ptrace_traceme=%s\n" % ("ok" if code == 0 else "errno%d" % (code - 100)))
out.write("unshare_newuser=%s\n" % errno_of(libc.unshare(CLONE_NEWUSER)))
out.write("done=1\n")
"#;

/// The user-namespace probe, as a shell script run with the probe's output
/// file: whether `unshare -U true` creates a user namespace (`userns=`),
/// then [`USERNS_PY`]. Every tool is named by its absolute path.
fn userns_probe(py: &Path, out: &Path) -> String {
    let (unshare, python) = (tool("unshare"), tool("python3"));
    format!(
        "if {unshare} -U true 2>/dev/null; then echo userns=ok; else echo userns=denied; fi > {out}\n\
         {python} {py} {out}",
        py = py.display(),
        out = out.display()
    )
}

/// `containers = false` denies the workload a user namespace on both Linux
/// `local` launch paths: inside `ah sandbox --allow-containers no` and
/// inside the agent's sandbox under `ah agent start --allow-containers no`
/// (and under a configured `containers = false`), `unshare -U true` fails,
/// and so do a raw `clone(CLONE_NEWUSER)` and `unshare(CLONE_NEWUSER)`, with
/// `EPERM`. `ptrace(PTRACE_TRACEME)` still succeeds there: only namespace
/// creation is denied, not what `debug` governs. Controls: all of them
/// succeed on the host and inside the same kind of sandbox under
/// `--allow-containers yes`, so a denial is the setting's. A host that
/// cannot create an unprivileged user namespace records a skip.
#[test]
fn containers_false_denies_user_namespaces_on_both_paths() {
    const TEST: &str = "containers_false_denies_user_namespaces_on_both_paths";
    let mut h = Harness::new(TEST);
    let py = h.scratch.path().join("userns_probe.py");
    std::fs::write(&py, USERNS_PY).expect("probe script");
    let observe = |h: &mut Harness, label: &str, launcher: Option<Launcher>, flags: &[&str]| {
        let ws = h.workspace(label);
        let out_file = ws.join("userns.out");
        let probe = userns_probe(&py, &out_file);
        let out = match launcher {
            Some(Launcher::AgentStart) => agent_start(h, &ws, label, flags, &probe)
                .reliable_output()
                .expect("ah agent start"),
            Some(Launcher::Sandbox) => h
                .ah(&ws)
                .arg("sandbox")
                .args(flags)
                .args(["--fs-snapshots", "disable", "--", "/bin/sh", "-c"])
                .arg(&probe)
                .reliable_output()
                .expect("ah sandbox"),
            None => Command::new("/bin/sh")
                .args(["-c", &probe])
                .current_dir(&ws)
                .reliable_output()
                .expect("host control"),
        };
        h.record(label, &out);
        h.user_config(None);
        let text = std::fs::read_to_string(&out_file).unwrap_or_default();
        h.note(format!("{label}: {text}"));
        let field = |key: &str| {
            text.lines()
                .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
                .map(str::to_string)
        };
        match (
            field("userns"),
            field("clone_newuser"),
            field("unshare_newuser"),
            field("ptrace_traceme"),
            field("done"),
        ) {
            (Some(userns), Some(clone), Some(unshare), Some(ptrace), Some(_)) => {
                [userns, clone, unshare, ptrace]
            }
            _ => h.fail(format!(
                "{label}: the user-namespace probe did not run ({}): {text:?}",
                out_file.display()
            )),
        }
    };
    const ALLOWED: [&str; 4] = ["ok", "ok", "ok", "ok"];
    const DENIED: [&str; 4] = ["denied", "errno1", "errno1", "ok"];
    let host = observe(&mut h, "userns-host", None, &[]);
    if host[0] != "ok" {
        let reason = "the host cannot create an unprivileged user namespace";
        ci_skip_tracker::record_skipped_test(TEST, reason);
        #[allow(clippy::disallowed_methods)] // test-only skip diagnostic
        {
            eprintln!("SKIPPED {TEST}: {reason}");
        }
        return;
    }
    if host != ALLOWED {
        h.fail(format!(
            "control: on the host the probe saw {host:?}, not {ALLOWED:?} (vacuity)"
        ));
    }
    for (label, launcher, flags, config, expected) in [
        (
            "userns-sandbox-yes",
            Launcher::Sandbox,
            &["--allow-containers", "yes"][..],
            None,
            ALLOWED,
        ),
        (
            "userns-sandbox-no",
            Launcher::Sandbox,
            &["--allow-containers", "no"][..],
            None,
            DENIED,
        ),
        (
            "userns-agent-yes",
            Launcher::AgentStart,
            &["--allow-containers", "yes"][..],
            None,
            ALLOWED,
        ),
        (
            "userns-agent-no",
            Launcher::AgentStart,
            &["--allow-containers", "no"][..],
            None,
            DENIED,
        ),
        (
            "userns-agent-config-no",
            Launcher::AgentStart,
            &[][..],
            Some("[sandbox]\ncontainers = false\n"),
            DENIED,
        ),
    ] {
        h.user_config(config);
        let seen = observe(&mut h, label, Some(launcher), flags);
        if seen != expected {
            h.fail(format!(
                "{label}: [unshare -U, clone(CLONE_NEWUSER), unshare(CLONE_NEWUSER), \
                 ptrace(PTRACE_TRACEME)] gave {seen:?}, not {expected:?}"
            ));
        }
    }
}

/// `ah task create` for a server, and with a schedule, refuses a sandbox
/// profile the server does not support: exit 2, naming the profile and saying
/// that nothing was started. Nothing can be started by this test: every launch
/// but the schedule's prints its plan and ends (`--dry-run`), and at the
/// server's address nothing listens. Controls: the plan is printed for a server
/// with the profile `disabled`, and for this machine with the refused one.
#[test]
fn a_task_for_a_server_under_an_unsupported_sandbox_profile_is_refused() {
    let mut h = Harness::new("server_profile_task");
    let run = |h: &mut Harness, what: &str, flags: &[&str], more: &[&str]| {
        let ws = h.workspace(what);
        let out = h
            .ah(&ws)
            .args(["task", "create", "made-by-the-task", "--prompt", "hi"])
            .args(["--non-interactive", "--agent", "claude"])
            .args(flags)
            .args(more)
            .env("AH_DAEMON_CLIENT_NO_AUTOSPAWN", "1")
            .reliable_output()
            .expect("ah");
        h.record(what, &out);
        out
    };
    let here = ["--execution", "local", "--dry-run"];
    let server = ["--remote-server", "http://127.0.0.1:9", "--dry-run"];
    let schedule = [
        "--remote-server",
        "http://127.0.0.1:9",
        "--schedule",
        "0 3 * * *",
    ];
    let tight = ["--sandbox-profile", "default-tight"];
    // A parent's spec for the same profile, as `--print-sandbox-spec` gives it.
    let printed = run(&mut h, "spec", &tight, &["--print-sandbox-spec"]);
    if !printed.status.success() {
        h.fail(format!("the spec was not printed: {:?}", printed.status));
    }
    let spec = h.scratch.path().join("handed-over.json");
    std::fs::write(&spec, &printed.stdout).expect("spec file");
    let spec = spec.to_string_lossy().into_owned();
    let handed_over = ["--resolved-sandbox-spec", spec.as_str()];
    for (what, flags, more) in [
        ("server", &tight, &server[..]),
        ("schedule", &tight, &schedule[..]),
        ("handed-over", &handed_over, &server[..]),
    ] {
        let out = run(&mut h, what, flags, more);
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        if out.status.code() != Some(2) {
            h.fail(format!(
                "{what}: the profile default-tight: exit {:?}, not 2: {stderr}",
                out.status
            ));
        }
        for needle in ["sandbox.profile \"default-tight\"", "nothing was started"] {
            if !stderr.contains(needle) {
                h.fail(format!("{what}: stderr does not name {needle:?}: {stderr}"));
            }
        }
    }
    for (what, profile, more) in [
        ("server-disabled", "disabled", &server[..]),
        ("here-tight", "default-tight", &here[..]),
    ] {
        let out = run(&mut h, what, &["--sandbox-profile", profile], more);
        if !out.status.success() {
            h.fail(format!("{what}: the control was refused: {:?}", out.status));
        }
    }
}
