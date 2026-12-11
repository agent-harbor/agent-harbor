// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah agent start` writes the values the shield must mask to a secrets file for
//! the capture proxy (`--shield-secrets-file`), which the proxy takes as it
//! starts. When the launch fails before the proxy has taken it, `ah` removes the
//! file and its directory: nothing is left in `$TMPDIR`.
//!
//! The real `ah` binary runs the launch. Stand-ins, each justified:
//!
//! - `claude` is a shell script that answers `--version` only. The launch never
//!   reaches the agent: both failures below are of the proxy, and an agent that
//!   ran would mean the test had stopped exercising them.
//! - The proxy (`AH_LLM_API_PROXY_BIN`) is a shell script, because each case
//!   needs a proxy that fails in a particular way before it takes the file: one
//!   that exits at once (as a proxy does that is killed, or that dies before it
//!   reaches the file), and one that cannot be started at all (its interpreter
//!   does not exist). The real proxy's own handling of the file is tested in
//!   `llm-api-proxy`'s `shield_secrets_file_launch`.
//! - The command-trace shim is an empty file: the wrapper only names it.
//! - The desktop of the `--with-desktop` case is Agent Harbor's own `mock`
//!   backend (`AH_DESKTOP_SESSION_BACKEND=mock`, native substrate): the case
//!   is about the launch's exit path with a desktop held, which is the same
//!   with any backend, and a real one needs a sway compositor this test does
//!   not otherwise use.

#![cfg(target_os = "linux")]

use ah_process_output::ReliableOutput as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const VALUE: &str = "shield-cleanup-value-5d2e";

struct Launch {
    _dir: tempfile::TempDir,
    root: PathBuf,
    tmpdir: PathBuf,
}

impl Launch {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let tmpdir = root.join("tmp");
        for sub in ["tmp", "home", "ah-home", "work", "capture", "xdg-runtime"] {
            std::fs::create_dir_all(root.join(sub)).unwrap();
        }
        std::fs::set_permissions(
            root.join("xdg-runtime"),
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .unwrap();
        std::fs::write(root.join("ah-home/config.toml"), "").unwrap();
        for args in [
            &["init", "-q"][..],
            &[
                "-c",
                "user.email=t@example.invalid",
                "-c",
                "user.name=T",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "init",
            ][..],
        ] {
            let status =
                Command::new("git").args(args).current_dir(root.join("work")).status().unwrap();
            assert!(status.success(), "git {args:?}");
        }
        ah_test_process_tree::write_executable(
            root.join("claude"),
            "#!/bin/sh\ncase \"$1\" in --version) echo '2.1.0 (Claude Code)'; exit 0 ;; esac\n\
             echo ran > \"$(dirname \"$0\")/agent-ran\"\nexit 0\n",
        )
        .unwrap();
        std::fs::write(root.join("shim.so"), b"").unwrap();
        Self {
            _dir: dir,
            root,
            tmpdir,
        }
    }

    /// Run `ah agent start` with `proxy` as the capture proxy and one value to
    /// mask, in an environment free of the test runner's own session.
    fn run(&self, proxy: &Path) -> Output {
        self.run_with(proxy, &[], &[])
    }

    /// [`Launch::run`] with `args` before the agent's and `envs` added.
    fn run_with(&self, proxy: &Path, args: &[&str], envs: &[(&str, &str)]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        for (name, _) in std::env::vars_os() {
            let Some(name) = name.to_str() else { continue };
            if ["AH_", "_AH_", "ANTHROPIC_", "CLAUDE", "XDG_"]
                .iter()
                .any(|prefix| name.starts_with(prefix))
                || name == "LLM_API_PROXY"
            {
                command.env_remove(name);
            }
        }
        let home = self.root.join("home");
        command
            .args([
                "agent",
                "start",
                "--no-sandbox",
                "--agent",
                "claude",
                "--no-record",
                "--non-interactive",
            ])
            .args(["--working-copy", "in-place", "--cwd"])
            .arg(self.root.join("work"))
            .args(["--prompt", "Say hi."])
            .args(args)
            .current_dir(self.root.join("work"))
            .env("TMPDIR", &self.tmpdir)
            .env("HOME", &home)
            .env(ah_core::AH_TEST_HOME_ENV, &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_CACHE_HOME", home.join(".cache"))
            // A private runtime directory, which a desktop session needs.
            .env("XDG_RUNTIME_DIR", self.root.join("xdg-runtime"))
            .env("AH_HOME", self.root.join("ah-home"))
            .env("AH_CLAUDE_BINARY", self.root.join("claude"))
            .env("ANTHROPIC_API_KEY", "sk-ant-test-not-a-key")
            .env("AH_REQUEST_CAPTURE", "1")
            .env(
                "AH_REQUEST_CAPTURE_ROUTES",
                "api.anthropic.com=http://127.0.0.1:9",
            )
            .env("AH_REQUEST_CAPTURE_ORIGINS", "127.0.0.1:443")
            .env("AH_REQUEST_CAPTURE_OUT_DIR", self.root.join("capture"))
            .env("AH_LLM_API_PROXY_BIN", proxy)
            .env("AH_CMDTRACE_SHIM_PATH", self.root.join("shim.so"))
            .env("AH_SECRET_SHIELD_MODE", "on")
            .env("AH_SHIELD_SECRET", VALUE)
            .stdin(Stdio::null());
        for (key, value) in envs {
            command.env(key, value);
        }
        command.reliable_output().expect("run ah agent start")
    }

    /// The `ah-shield-*` entries left in the launch's `$TMPDIR`.
    fn left_behind(&self) -> Vec<PathBuf> {
        std::fs::read_dir(&self.tmpdir)
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("ah-shield-"))
            })
            .collect()
    }

    fn diagnostics(&self, output: &Output) -> String {
        format!(
            "status {}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    }
}

/// A proxy that exits before it takes the file. It records the path it was
/// handed and whether the file was there, which is the vacuity guard: the launch
/// did write a secrets file, and the proxy ran.
#[test]
fn a_proxy_that_ends_before_taking_the_file_leaves_no_file_behind() {
    a_proxy_that_ends_first(&[], &[]);
}

/// The same with a desktop held (`--with-desktop`): that launch spawns and
/// waits for the proxy on a path of its own, which ends with `process::exit`
/// too.
#[test]
fn a_desktop_launch_whose_proxy_ends_first_leaves_no_file_behind() {
    a_proxy_that_ends_first(
        &["--with-desktop", "auto"],
        &[
            ("AH_DESKTOP_SUBSTRATE", "native"),
            ("AH_DESKTOP_SESSION_BACKEND", "mock"),
        ],
    );
}

fn a_proxy_that_ends_first(args: &[&str], envs: &[(&str, &str)]) {
    let launch = Launch::new();
    let record = launch.root.join("proxy-saw");
    let proxy = launch.root.join("proxy");
    ah_test_process_tree::write_executable(
        &proxy,
        format!(
            "#!/bin/sh\nwhile [ $# -gt 0 ]; do\n  if [ \"$1\" = --shield-secrets-file ]; then\n    \
             if [ -f \"$2\" ]; then echo \"present $2\"; else echo \"absent $2\"; fi > {record}\n  \
             fi\n  shift\ndone\nexit 3\n",
            record = record.display()
        ),
    )
    .unwrap();
    let output = launch.run_with(&proxy, args, envs);
    let saw = std::fs::read_to_string(&record).unwrap_or_else(|_| {
        panic!(
            "vacuity guard: the proxy ran and was handed a secrets file\n{}",
            launch.diagnostics(&output)
        )
    });
    assert!(
        saw.starts_with("present "),
        "vacuity guard: the secrets file existed when the proxy ran: {saw}"
    );
    let handed = PathBuf::from(saw.trim_end().trim_start_matches("present "));
    assert!(
        handed.starts_with(&launch.tmpdir),
        "the file was written in $TMPDIR: {handed:?}"
    );
    assert!(
        !launch.root.join("agent-ran").exists(),
        "the agent never ran"
    );
    assert!(!output.status.success(), "{}", launch.diagnostics(&output));
    let left = launch.left_behind();
    assert!(
        left.is_empty() && !handed.exists(),
        "the secrets file was not removed: {left:?}\n{}",
        launch.diagnostics(&output)
    );
    assert!(
        !String::from_utf8_lossy(&output.stderr).contains(VALUE),
        "no value reaches the launch's output"
    );
}

/// A proxy that cannot be started: its interpreter does not exist, so the spawn
/// fails and the launch returns the error.
#[test]
fn a_proxy_that_cannot_be_started_leaves_no_file_behind() {
    let launch = Launch::new();
    let proxy = launch.root.join("proxy");
    ah_test_process_tree::write_executable(&proxy, "#!/nonexistent/interpreter\n").unwrap();
    let output = launch.run(&proxy);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{}", launch.diagnostics(&output));
    assert!(
        stderr.contains("Failed to execute transparent request-capture wrapper"),
        "vacuity guard: the launch failed at the proxy's spawn\n{}",
        launch.diagnostics(&output)
    );
    let left = launch.left_behind();
    assert!(
        left.is_empty(),
        "the secrets file was not removed: {left:?}\n{}",
        launch.diagnostics(&output)
    );
}
