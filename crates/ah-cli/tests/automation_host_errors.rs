// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! BPP-M2p (specs/Packaging.md § Package Hierarchy, last paragraph): a command
//! that needs the Electron automation host fails with a message that names
//! what is missing: the app (the `agent-harbor` package), a library the
//! dynamic loader cannot find, or `sway` on a host without a display.
//!
//! The real `ah` binary runs `ah browser eval` in a sandbox: `HOME`, the XDG
//! directories and the activation store are temporary, `PATH` holds only
//! `ldd`, and neither `DISPLAY` nor `WAYLAND_DISPLAY` is set, so this host's
//! installs and desktop session cannot decide the outcome.
//!
//! Mock justification: the "app" is either a shell script (it is never
//! started: the display check fails first) or a copy of a real executable
//! given one NEEDED entry no host has with patchelf, so the real loader
//! reports a real missing library. The real Electron, the distribution
//! packages and a real headless distribution are exercised by
//! tests/native-linux-package-headless/.

#![cfg(target_os = "linux")]
#![allow(clippy::disallowed_methods)] // tests write diagnostics to their logs

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use tempfile::TempDir;

struct Sandbox {
    root: TempDir,
}

impl Sandbox {
    fn new() -> Self {
        let root = TempDir::new().expect("sandbox tempdir");
        for dir in ["home", "run", "bin", "store"] {
            std::fs::create_dir_all(root.path().join(dir)).expect("mkdir");
        }
        let ldd = which::which("ldd").expect("ldd on PATH");
        std::os::unix::fs::symlink(ldd, root.path().join("bin/ldd")).expect("link ldd");
        Self { root }
    }

    fn app(&self) -> PathBuf {
        self.root
            .path()
            .join("store/current/opt/agent-harbor/electron/agent-harbor-gui")
    }

    fn ah(&self, args: &[&str]) -> Output {
        let home = self.root.path().join("home");
        Command::new(assert_cmd::cargo::cargo_bin("ah"))
            .args(args)
            .current_dir(self.root.path())
            .env_clear()
            .env("PATH", self.root.path().join("bin"))
            .env("HOME", &home)
            .env("AH_HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .env("XDG_RUNTIME_DIR", self.root.path().join("run"))
            .env(
                "AH_DAEMON_PID_FILE",
                self.root.path().join("run/server.pid"),
            )
            .env(
                "AH_DAEMON_CONTROL_SOCK",
                self.root.path().join("run/server.sock"),
            )
            .env("AH_ACTIVATION_STORE", self.root.path().join("store"))
            .env("NO_COLOR", "1")
            .stdin(Stdio::null())
            .reliable_output()
            .expect("spawn ah")
    }
}

fn eval(sandbox: &Sandbox) -> (Option<i32>, String) {
    let output = sandbox.ah(&["browser", "eval", "--url", "about:blank", "--js", "1"]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    (output.status.code(), text)
}

fn write_script(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).expect("mkdir");
    std::fs::write(path, body).expect("write");
    std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o755))
        .expect("chmod");
}

#[test]
fn browser_without_the_app_names_the_agent_harbor_package() {
    let sandbox = Sandbox::new();
    let (code, text) = eval(&sandbox);
    assert_eq!(code, Some(1), "{text}");
    assert!(text.contains("agent-harbor package"), "{text}");
    assert!(
        text.contains(&sandbox.app().display().to_string()),
        "the error should name where the package's app is looked for: {text}"
    );
}

#[test]
fn browser_on_a_host_without_a_display_names_sway() {
    let sandbox = Sandbox::new();
    write_script(&sandbox.app(), "#!/bin/sh\nexit 99\n");
    let (code, text) = eval(&sandbox);
    assert_eq!(code, Some(1), "{text}");
    assert!(text.contains("`sway`"), "{text}");
    assert!(text.contains("WAYLAND_DISPLAY"), "{text}");
}

#[test]
fn browser_with_a_missing_library_names_it() {
    let patchelf = which::which("patchelf").expect("patchelf on PATH (the dev shell has it)");
    let sandbox = Sandbox::new();
    let app = sandbox.app();
    std::fs::create_dir_all(app.parent().unwrap()).expect("mkdir");
    let ls = std::fs::canonicalize(which::which("ls").expect("ls")).expect("ls path");
    std::fs::copy(ls, &app).expect("copy ls");
    // The store copy is read-only; patchelf rewrites the file in place.
    std::fs::set_permissions(&app, std::os::unix::fs::PermissionsExt::from_mode(0o755))
        .expect("chmod app");
    let status = Command::new(patchelf)
        .args(["--add-needed", "libah-test-missing.so.7"])
        .arg(&app)
        .status()
        .expect("patchelf");
    assert!(status.success());

    let (code, text) = eval(&sandbox);
    assert_eq!(code, Some(1), "{text}");
    assert!(text.contains("libah-test-missing.so.7"), "{text}");
    assert!(text.contains("agent-harbor package"), "{text}");
}
