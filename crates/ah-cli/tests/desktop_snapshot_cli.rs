// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS15 `ah desktop snapshot`: the real `ah` binary snapshotting a private
//! headless desktop, with the `[screen-activity]` configuration it resolves.
//!
//! Spec: `specs/CLI/desktop.md` § "ah desktop snapshot" and
//! `specs/Screen-Activity-Archive.md` § "Capture building blocks as
//! implemented (SDS15)".
//!
//! # What is real (mock justification)
//!
//! Everything: the `ah` binary, a GuiAssert `headless` session (private
//! Xvfb, D-Bus and AT-SPI bus) with GTK 4 fixture windows
//! (`ah_private_desktop::scene`), GuiAssert's real input, AT-SPI and X11
//! capture. `ah` runs with a fixture `AH_HOME` (its configuration and
//! database) against the scene's GuiAssert state directory, outside any
//! repository, or in a fixture repository (`git init`) whose
//! `.agents/config.toml` is the repository layer the layering cases need.
//!
//! # Isolation
//!
//! Each test runs its scene in an isolated re-execution of this test binary
//! (`ah_private_desktop::harness`), under a fake operator desktop whose
//! session and accessibility buses are sockets the test owns; the run fails
//! if any process under it (`ah`, GuiAssert, the fixtures) carried the fake
//! desktop, connected to the fake buses or wrote to the sentinel home or
//! runtime directory.
//!
//! When `guiassert`, `Xvfb`, `tesseract` or a python3 with GTK 4 is missing,
//! a test records a skip through `ci-skip-tracker`, unless
//! `AH_REQUIRE_GUIASSERT_FIXTURE=1` (set by `just test-guiassert-binding`), in
//! which case it fails. Every scenario value is invented.

#![cfg(target_os = "linux")]
#![allow(clippy::disallowed_methods)] // test diagnostics go to the console

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use ah_private_desktop::harness;
use ah_private_desktop::scene::{self, Scene, SceneWindow};
use ah_screen_activity::frame::RgbaFrame;

const ISOLATED: &str = "AH_SDS15_CLI_TEST_ISOLATED";
const PASSWORD: &str = "PLUMRIVERQX";
const SECURE_COLOUR: (&str, [u8; 3]) = ("#ffd0ff", [0xff, 0xd0, 0xff]);
const VAULT_APP: &str = "org.example.SecretVault";

fn in_private_desktop(test: &str, body: fn(&Path, &mut Scene)) {
    harness::in_private_desktop(test, ISOLATED, scene::missing_prerequisite, |work| {
        let mut live = Scene::start(work);
        body(work, &mut live);
    });
}

/// `ah` against the scene, with `config` as the user's configuration.
fn ah(work: &Path, scene: &Scene, config: &str, args: &[&str]) -> Output {
    // Outside any repository, so no repository layer is read.
    let cwd = work.join("cwd");
    std::fs::create_dir_all(&cwd).unwrap();
    ah_in(work, &cwd, scene, config, args)
}

/// `ah` run in a fixture repository whose `.agents/config.toml` is
/// `repo_config` (the repository layer, which may only narrow).
fn ah_in_repo(
    work: &Path,
    scene: &Scene,
    config: &str,
    repo_config: &str,
    args: &[&str],
) -> Output {
    let repo = work.join("repo");
    std::fs::create_dir_all(repo.join(".agents")).unwrap();
    if !repo.join(".git").exists() {
        let init = Command::new("git")
            .args(["init", "-q"])
            .current_dir(&repo)
            .env("HOME", work.join("git-home"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .status()
            .expect("run git init");
        assert!(init.success(), "git init");
    }
    std::fs::write(repo.join(".agents/config.toml"), repo_config).unwrap();
    ah_in(work, &repo, scene, config, args)
}

fn ah_in(work: &Path, cwd: &Path, scene: &Scene, config: &str, args: &[&str]) -> Output {
    let ah_home = work.join("ah-home");
    std::fs::create_dir_all(&ah_home).unwrap();
    std::fs::write(ah_home.join("config.toml"), config).unwrap();
    let output = Command::new(assert_cmd::cargo::cargo_bin("ah"))
        .current_dir(cwd)
        .env("AH_HOME", &ah_home)
        .env("AH_DAEMON_DB_PATH", ah_home.join("daemon.sqlite"))
        .env("AH_AUTOMATION_SESSIONS_DIR", work.join("registry"))
        .env("AH_DESKTOP_SESSION_METADATA_DIR", work.join("metadata"))
        .env("AH_GUIASSERT_BIN", scene.binary())
        .env("AH_GUIASSERT_STATE_DIR", scene.state_dir())
        .env("AH_DESKTOP_SUBSTRATE", "guiassert")
        .env_remove("AH_DESKTOP_SESSION")
        .env_remove("AH_GUIASSERT_TRANSPORT")
        .env_remove("AH_GUIASSERT_SOCKET")
        .args(["desktop"])
        .args(args)
        .reliable_output()
        .expect("run ah");
    eprintln!(
        "== ah desktop {args:?}: {}\n-- stdout --\n{}\n-- stderr --\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn json(output: &Output) -> serde_json::Value {
    assert!(output.status.success(), "ah failed");
    serde_json::from_slice(&output.stdout).expect("JSON on stdout")
}

/// The configured deny list, the always-on secure-field exclusion and
/// `--image` through the real CLI; pause, a malformed deny list and the
/// native substrate on Linux are refused or excluded.
#[test]
fn ah_desktop_snapshot_applies_the_configured_exclusions() {
    in_private_desktop(
        "ah_desktop_snapshot_applies_the_configured_exclusions",
        |work, scene| {
            let (login, _) = scene.launch(SceneWindow {
                kind: "login",
                app_id: "org.example.Login",
                title: "Fixture Login",
                marker: "SIGN IN TO MARIGOLD",
                colour: "#e0e0ff",
                extra: vec![
                    "--reveal".into(),
                    "--secure-colour".into(),
                    SECURE_COLOUR.0.into(),
                ],
            });
            scene.focus(&login);
            scene.ga().type_text(PASSWORD, None).expect("type the password");
            let (vault, _) = scene.launch(SceneWindow {
                kind: "notes",
                app_id: VAULT_APP,
                title: "Fixture Vault",
                marker: "VAULT ORCHID",
                colour: "#ffb060",
                extra: Vec::new(),
            });
            let session = scene.session_name().to_string();
            let config = format!("[screen-activity.exclusions]\ndeny-apps = [\"{VAULT_APP}\"]\n");

            // The login window: captured, its secure field removed.
            scene.focus(&login);
            let image: PathBuf = work.join("login.png");
            let out = ah(
                work,
                scene,
                &config,
                &[
                    "snapshot",
                    "--session",
                    &session,
                    "--json",
                    "--image",
                    image.to_str().unwrap(),
                ],
            );
            let stdout = String::from_utf8_lossy(&out.stdout).to_string();
            let snap = json(&out);
            assert_eq!(snap["status"], "captured", "{snap}");
            assert_eq!(snap["redactions"]["secureFields"], 1, "{snap}");
            assert_eq!(snap["textSource"], "accessibility");
            assert!(snap["text"].as_str().unwrap().contains("MARIGOLD"));
            assert!(!stdout.contains(PASSWORD));
            let frame = RgbaFrame::decode_png(&std::fs::read(&image).expect("--image was written"))
                .unwrap();
            assert!(
                frame.count_colour([0xe0, 0xe0, 0xff]) > 0,
                "the window's own pixels"
            );
            assert_eq!(
                frame.count_colour(SECURE_COLOUR.1),
                0,
                "the secure field is blanked"
            );

            // The deny-listed window: only the reason, and no image.
            scene.focus(&vault);
            let vault_image = work.join("vault.png");
            let out = ah(
                work,
                scene,
                &config,
                &[
                    "snapshot",
                    "--session",
                    &session,
                    "--json",
                    "--image",
                    vault_image.to_str().unwrap(),
                ],
            );
            assert_eq!(
                json(&out),
                serde_json::json!({"status": "excluded", "reason": "denied-app"})
            );
            assert!(!vault_image.exists());
            // Without the deny list the same window is captured (anti-vacuity).
            let out = ah(
                work,
                scene,
                "",
                &["snapshot", "--session", &session, "--json"],
            );
            assert_eq!(json(&out)["status"], "captured");

            // The repository layer may only narrow (SDS7 rule, SDS15 review):
            // it may add an entry, but neither remove the user's nor resume
            // a capture the user paused.
            let out = ah_in_repo(
                work,
                scene,
                "",
                &format!("[screen-activity.exclusions]\ndeny-apps = [\"{VAULT_APP}\"]\n"),
                &["snapshot", "--session", &session, "--json"],
            );
            assert_eq!(
                json(&out),
                serde_json::json!({"status": "excluded", "reason": "denied-app"}),
                "a repository layer adds a deny-list entry"
            );
            let out = ah_in_repo(
                work,
                scene,
                &config,
                "[screen-activity.exclusions]\ndeny-apps = []\n",
                &["snapshot", "--session", &session, "--json"],
            );
            assert_eq!(
                json(&out),
                serde_json::json!({"status": "excluded", "reason": "denied-app"}),
                "a repository layer cannot remove the user's entry"
            );
            let out = ah_in_repo(
                work,
                scene,
                "[screen-activity]\npaused = true\n",
                "[screen-activity]\npaused = false\n",
                &["snapshot", "--session", &session, "--json"],
            );
            assert_eq!(
                json(&out),
                serde_json::json!({"status": "excluded", "reason": "paused"}),
                "a repository layer cannot resume capture"
            );
            // Anti-vacuity: the same repository layer is read (it can pause).
            let out = ah_in_repo(
                work,
                scene,
                "",
                "[screen-activity]\npaused = true\n",
                &["snapshot", "--session", &session, "--json"],
            );
            assert_eq!(
                json(&out),
                serde_json::json!({"status": "excluded", "reason": "paused"})
            );

            // Paused: nothing is read.
            let out = ah(
                work,
                scene,
                "[screen-activity]\npaused = true\n",
                &["snapshot", "--session", &session, "--json"],
            );
            assert_eq!(
                json(&out),
                serde_json::json!({"status": "excluded", "reason": "paused"})
            );

            // A malformed deny list refuses the capture.
            let out = ah(
                work,
                scene,
                "[screen-activity.exclusions]\ndeny-urls = [\"user@bank.example\"]\n",
                &["snapshot", "--session", &session, "--json"],
            );
            assert!(!out.status.success());
            assert!(String::from_utf8_lossy(&out.stderr).contains("refused"));
            assert!(out.stdout.is_empty());

            // The native substrate has no Linux reader: refused, not run.
            let out = ah(
                work,
                scene,
                "",
                &[
                    "--substrate",
                    "native",
                    "snapshot",
                    "--session",
                    &session,
                    "--json",
                ],
            );
            assert!(!out.status.success());
            assert!(String::from_utf8_lossy(&out.stderr).contains("native-desktop-snapshot"));
        },
    );
}
