// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GA3 / GA5a `e2e_linux_desktop_substrate_default_is_guiassert`: the desktop
//! substrate selection of `ah desktop` (specs/Computer-Use/GuiAssert-Substrate.md
//! § "Configuration and selection").
//!
//! * With neither `--substrate` nor `AH_DESKTOP_SUBSTRATE`, the platform
//!   default runs: GuiAssert on Linux (the spy sees `guiassert` spawned and the
//!   fixture's tree comes back, not the native mock session's), native on
//!   macOS and Windows (no `guiassert` process at all).
//! * `--substrate native` and `AH_DESKTOP_SUBSTRATE=native` select native
//!   over the Linux default and spawn no `guiassert`; the flag wins over the
//!   variable both ways.
//! * An unknown value is a usage error, on the flag and on the variable.
//! * GuiAssert selected (explicitly, or by the Linux default) with the binary
//!   missing is a capability error naming the fix, `--substrate native`
//!   among it, not a native fallback; a verb that is not routed yet is
//!   refused.
//! * Positive control: with `guiassert` selected the same verb really runs
//!   through GuiAssert, so "no process was spawned" above is not vacuous.
//!
//! # Stand-ins (mock justification)
//!
//! `AH_GUIASSERT_BIN` points at a two-line `#!/bin/sh` **spy** that records
//! that it ran (a marker file) and `exec`s the real, Nix-pinned
//! `guiassert-fixture` unchanged; it is the only way to observe "was GuiAssert
//! spawned at all" from outside the `ah` process. The native side runs Agent
//! Harbor's own `mock` desktop session backend on Linux (the fixture its
//! desktop-session tests use, so no display is needed); on macOS the native
//! side is observed through a verb whose native path refuses on that platform
//! (`ocr`), so the test never drives the CI host's real desktop. The
//! positive control needs the real fixture: it is found as the binding's own
//! tests find it, and is required under `AH_REQUIRE_GUIASSERT_FIXTURE=1`.

#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // test diagnostics go to the console

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Env {
    tmp: tempfile::TempDir,
    ah: PathBuf,
    spy: PathBuf,
    marker: PathBuf,
    log: fs::File,
    log_path: PathBuf,
}

impl Env {
    fn new(test: &str, fixture: Option<&Path>) -> Self {
        let tmp = tempfile::tempdir().expect("tempdir");
        fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o700)).expect("chmod");
        let marker = tmp.path().join("guiassert-was-spawned");
        let spy = tmp.path().join("guiassert-spy");
        let target = fixture
            .map(|f| format!("exec '{}' \"$@\"", f.display()))
            .unwrap_or_else(|| "exit 97".to_string());
        fs::write(
            &spy,
            format!("#!/bin/sh\ntouch '{}'\n{target}\n", marker.display()),
        )
        .expect("write spy");
        fs::set_permissions(&spy, fs::Permissions::from_mode(0o755)).expect("chmod spy");
        let log_path = std::env::temp_dir().join(format!("ah-test-{test}.log"));
        let log = fs::File::create(&log_path).expect("log");
        Self {
            tmp,
            ah: assert_cmd::cargo::cargo_bin("ah"),
            spy,
            marker,
            log,
            log_path,
        }
    }

    /// `ah` with an isolated session registry and GuiAssert state, the spy
    /// as `AH_GUIASSERT_BIN`, and no ambient selection.
    fn ah(&self) -> Command {
        let mut cmd = Command::new(&self.ah);
        let root = self.tmp.path();
        cmd.env("AH_AUTOMATION_SESSIONS_DIR", root.join("runtime"))
            .env("AH_HOME", root.join("ah-home"))
            .env("AH_DAEMON_DB_PATH", root.join("ah-home/daemon.sqlite"))
            .env("AH_DESKTOP_SESSION_METADATA_DIR", root.join("metadata"))
            .env("AH_DESKTOP_SESSION_BACKEND", "mock")
            .env("AH_GUIASSERT_BIN", &self.spy)
            .env("AH_GUIASSERT_STATE_DIR", root.join("guiassert-state"))
            .env("GUIASSERT_BACKEND", "fixture")
            .env_remove("AH_DESKTOP_SUBSTRATE")
            .env_remove("AH_GUIASSERT_TRANSPORT")
            .env_remove("AH_GUIASSERT_SOCKET")
            .env_remove("AH_DESKTOP_SESSION");
        cmd
    }

    fn run(&mut self, label: &str, mut cmd: Command) -> Output {
        let output = cmd.output().expect("spawn ah");
        let _ = writeln!(
            self.log,
            "== {label}: {cmd:?}\nstatus={}\n-- stdout --\n{}\n-- stderr --\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        output
    }

    fn spawned(&self) -> bool {
        self.marker.exists()
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = fs::metadata(&self.log_path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.log_path.display());
        }
    }
}

fn locate_fixture() -> Option<PathBuf> {
    let fixture = std::env::var_os("AH_GUIASSERT_FIXTURE_BIN")
        .map(PathBuf::from)
        .or_else(|| which::which("guiassert-fixture").ok())?;
    fs::canonicalize(fixture).ok().filter(|p| p.is_file())
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Run a native verb and return its output. On Linux: a mock desktop session
/// and its tree. On macOS: `ocr`, whose native path refuses there. The mock
/// session itself is started and killed with the native substrate selected
/// (it is Agent Harbor's own native fixture); only the verb runs with
/// `extra` and `substrate_env`.
fn native_verb(env: &mut Env, label: &str, extra: &[&str], substrate_env: Option<&str>) -> Output {
    #[cfg(target_os = "linux")]
    {
        let new = env.run(&format!("{label}: session new"), {
            let mut c = env.ah();
            c.env("AH_DESKTOP_SUBSTRATE", "native").args([
                "desktop",
                "session",
                "new",
                "--idle-timeout",
                "0",
            ]);
            c
        });
        assert!(
            new.status.success(),
            "mock session new failed: {}",
            text(&new.stderr)
        );
        let session = text(&new.stdout).trim().to_string();
        let mut cmd = env.ah();
        if let Some(value) = substrate_env {
            cmd.env("AH_DESKTOP_SUBSTRATE", value);
        }
        cmd.args(["desktop", "tree", "--session", &session, "--json"]).args(extra);
        let tree = env.run(&format!("{label}: tree"), cmd);
        let mut kill = env.ah();
        kill.env("AH_DESKTOP_SUBSTRATE", "native")
            .args(["desktop", "session", "kill", &session]);
        env.run(&format!("{label}: session kill"), kill);
        tree
    }
    #[cfg(not(target_os = "linux"))]
    {
        let mut cmd = env.ah();
        if let Some(value) = substrate_env {
            cmd.env("AH_DESKTOP_SUBSTRATE", value);
        }
        cmd.args(["desktop", "ocr", "--json"]).args(extra);
        env.run(&format!("{label}: ocr"), cmd)
    }
}

/// What the native verb above answers, so the assertion says "native ran".
fn assert_native_answered(output: &Output) {
    #[cfg(target_os = "linux")]
    {
        assert!(
            output.status.success(),
            "native mock tree: {}",
            text(&output.stderr)
        );
        assert!(
            text(&output.stdout).contains("Mock Desktop Session"),
            "{}",
            text(&output.stdout)
        );
    }
    #[cfg(not(target_os = "linux"))]
    {
        assert!(!output.status.success());
        assert!(
            text(&output.stderr).contains("only implemented for Linux"),
            "the native refusal, not GuiAssert: {}",
            text(&output.stderr)
        );
    }
}

#[test]
fn e2e_linux_desktop_substrate_default_is_guiassert() {
    let test = "e2e_linux_desktop_substrate_default_is_guiassert";
    let fixture = locate_fixture();
    if fixture.is_none() && std::env::var("AH_REQUIRE_GUIASSERT_FIXTURE").as_deref() == Ok("1") {
        panic!("AH_REQUIRE_GUIASSERT_FIXTURE=1 but GuiAssert `guiassert-fixture` was not found");
    }
    let mut env = Env::new(test, fixture.as_deref());

    // 1. Neither flag nor variable: the platform default.
    #[cfg(target_os = "linux")]
    if fixture.is_some() {
        // Linux: GuiAssert. The tree is the fixture's, not the native mock
        // session's, and the spy saw guiassert run.
        let mut cmd = env.ah();
        cmd.args(["desktop", "tree", "--json"]);
        let output = env.run("default (Linux: guiassert)", cmd);
        assert!(output.status.success(), "{}", text(&output.stderr));
        let stdout = text(&output.stdout);
        assert!(stdout.contains("Fixture Form"), "{stdout}");
        assert!(!stdout.contains("Mock Desktop Session"), "{stdout}");
        assert!(env.spawned(), "the Linux default runs guiassert");
        let mut cmd = env.ah();
        cmd.args(["desktop", "doctor", "--json"]);
        let output = env.run("default doctor", cmd);
        assert!(output.status.success(), "{}", text(&output.stderr));
        let report: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("doctor JSON");
        assert_eq!(report["substrate"], "guiassert", "{report}");
        fs::remove_file(&env.marker).expect("reset the spy marker");
    } else {
        ci_skip_tracker::record_skipped_test(
            test,
            "Linux default half skipped: guiassert-fixture not found",
        );
        eprintln!("SKIP {test} (Linux default): guiassert-fixture not found");
    }
    #[cfg(not(target_os = "linux"))]
    {
        // macOS and Windows keep native until GS12 / GS14.
        let output = native_verb(&mut env, "default", &[], None);
        assert_native_answered(&output);
        assert!(!env.spawned(), "the default must not spawn guiassert here");
    }

    // 2. Native selected over the default, by the variable and by the flag
    //    (which also wins over AH_DESKTOP_SUBSTRATE=guiassert): the native
    //    provider answers and GuiAssert is never spawned.
    let output = native_verb(&mut env, "variable native", &[], Some("native"));
    assert_native_answered(&output);
    assert!(
        !env.spawned(),
        "AH_DESKTOP_SUBSTRATE=native must not spawn guiassert"
    );
    let output = native_verb(
        &mut env,
        "flag wins",
        &["--substrate", "native"],
        Some("guiassert"),
    );
    assert_native_answered(&output);
    assert!(
        !env.spawned(),
        "--substrate native must not spawn guiassert"
    );
    let mut cmd = env.ah();
    cmd.env("AH_DESKTOP_SUBSTRATE", "native").args(["desktop", "doctor", "--json"]);
    let output = env.run("native doctor", cmd);
    assert!(output.status.success(), "{}", text(&output.stderr));
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).expect("doctor JSON");
    assert_eq!(report["substrate"], "native", "{report}");
    assert!(!env.spawned(), "the native doctor must not spawn guiassert");

    // 3. Unknown values are usage errors, not a default.
    let mut cmd = env.ah();
    cmd.args(["desktop", "tree", "--substrate", "gosti"]);
    let output = env.run("unknown flag value", cmd);
    assert_eq!(
        output.status.code(),
        Some(2),
        "clap usage error: {}",
        text(&output.stderr)
    );
    let mut cmd = env.ah();
    cmd.env("AH_DESKTOP_SUBSTRATE", "gosti").args(["desktop", "tree"]);
    let output = env.run("unknown env value", cmd);
    assert!(!output.status.success());
    assert!(
        text(&output.stderr).contains("AH_DESKTOP_SUBSTRATE"),
        "{}",
        text(&output.stderr)
    );
    assert!(!env.spawned());

    // 4. guiassert selected with the binary missing: a capability error naming
    //    guiassert, and the mock session's tree is NOT what comes back.
    let mut cmd = env.ah();
    cmd.env("AH_GUIASSERT_BIN", env.tmp.path().join("no-such-guiassert")).args([
        "desktop",
        "tree",
        "--substrate",
        "guiassert",
    ]);
    let output = env.run("missing binary", cmd);
    assert!(!output.status.success(), "a missing guiassert must fail");
    let stderr = text(&output.stderr);
    assert!(
        stderr.contains("capability unavailable") && stderr.contains("guiassert"),
        "{stderr}"
    );
    assert!(
        !text(&output.stdout).contains("Mock Desktop Session"),
        "no native fallback"
    );
    assert!(
        stderr.contains("--substrate native") && stderr.contains("AH_GUIASSERT_BIN"),
        "the error names the fix: {stderr}"
    );
    // On Linux the same holds for the default selection, on both transports
    // (the MCP server and scripts use serve): the default failing is never a
    // silent native fallback.
    #[cfg(target_os = "linux")]
    for transport in ["cli", "serve"] {
        let mut cmd = env.ah();
        cmd.env("AH_GUIASSERT_BIN", env.tmp.path().join("no-such-guiassert"))
            .env("AH_GUIASSERT_TRANSPORT", transport)
            .args(["desktop", "tree", "--json"]);
        let output = env.run(&format!("missing binary, default, {transport}"), cmd);
        assert!(
            !output.status.success(),
            "{transport}: a missing guiassert must fail"
        );
        let stderr = text(&output.stderr);
        assert!(
            stderr.contains("is missing or not executable")
                && stderr.contains("--substrate native")
                && stderr.contains("AH_GUIASSERT_BIN"),
            "{transport}: {stderr}"
        );
        assert!(
            !text(&output.stdout).contains("Mock Desktop Session"),
            "{transport}: no native fallback"
        );
    }

    // 5. A verb not routed through GuiAssert is refused, not run natively
    //    (`session restart-appium` restarts the native session's Appium
    //    server, which a GuiAssert session does not have).
    let mut cmd = env.ah();
    cmd.args([
        "desktop",
        "session",
        "restart-appium",
        "--substrate",
        "guiassert",
    ]);
    let output = env.run("unrouted verb", cmd);
    assert!(!output.status.success());
    assert!(
        text(&output.stderr).contains("not routed through the GuiAssert"),
        "{}",
        text(&output.stderr)
    );
    assert!(!env.spawned());

    // 6. Positive control: the selected substrate really reaches GuiAssert.
    let Some(_) = fixture else {
        ci_skip_tracker::record_skipped_test(
            test,
            "positive control skipped: guiassert-fixture not found",
        );
        eprintln!("SKIP {test} (positive control): guiassert-fixture not found");
        return;
    };
    let mut cmd = env.ah();
    cmd.env("AH_DESKTOP_SUBSTRATE", "guiassert").args(["desktop", "tree", "--json"]);
    let output = env.run("guiassert selected", cmd);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(
        text(&output.stdout).contains("Fixture Form"),
        "{}",
        text(&output.stdout)
    );
    assert!(env.spawned(), "the spy saw GuiAssert run");

    // ... and Agent Harbor's own `type` output reports the length, not the text.
    let secret = "Plover-Basalt-63";
    let mut cmd = env.ah();
    cmd.args(["desktop", "type", "--substrate", "guiassert", secret]);
    let output = env.run("type", cmd);
    assert!(output.status.success(), "{}", text(&output.stderr));
    let stdout = text(&output.stdout);
    assert!(
        stdout.contains(&format!("typed {} character(s)", secret.len())),
        "{stdout}"
    );
    assert!(!stdout.contains(secret), "{stdout}");
}
