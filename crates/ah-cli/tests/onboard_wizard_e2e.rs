// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet-Connect M5: the onboarding wizard driven as a human drives it.
//!
//! The unit tests in `crates/ah-cli/src/onboard/wizard.rs` reason about the
//! wizard's state directly. These drive the REAL binary through a REAL pty, so
//! what is asserted is what a person would see and what the run leaves behind
//! on disk — including the things the unit tests cannot observe, like whether
//! declining everything still exits successfully.
//!
//! **Hermetic by construction.** Each run gets its own `HOME`, `AH_HOME` and
//! `PATH`, so agent detection finds exactly the fixture the test planted and
//! nothing about the developer's machine leaks in. That matters most for the
//! "stays local" assertions: a test that accidentally read the real `HOME`
//! could pass while talking to a real platform session.
//!
//! **Stand-ins.** The Fleet-Connect flows run against the real platform and
//! daemon the shared harness starts. The login-first vault test
//! (`e2e_onboard_login_first_syncs_vault_and_skips_imported_credentials`)
//! uses the `ah credentials` suites' mock vault relay, a two-route device
//! grant and library calls in place of the user's other machine; the section
//! that holds it says why each is acceptable.

// Unix-only, like the fleet_connect_m2/m3/m4 suites that share this harness:
// `fleet_connect_harness` stops the daemon with `libc::kill(SIGTERM)`.
#![cfg(unix)]

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};

/// The fleet harness M2 built and M4 shares, rather than a third copy of
/// "stand up a platform and a daemon".
#[path = "common/fleet_connect_harness.rs"]
mod fleet_connect_harness;
use fleet_connect_harness::{
    ENROLL_TIMEOUT, TestLog, UserHost, canonical_root, list_executors, start_auth_proxy,
    start_platform,
};

/// Where this file's logs land, matching the other Fleet-Connect suites.
const SUITE: &str = "onboard-wizard-e2e";

/// Keys, spelled the way a terminal sends them.
const ENTER: &str = "\r";
const SPACE: &str = " ";
const DOWN: &str = "\x1b[B";

/// The whole wizard is local work; anything slower than this is a hang.
const STEP_TIMEOUT: Duration = Duration::from_secs(30);

/// A throwaway machine: its own home, profile, and agent fixture.
struct ScopedMachine {
    _root: tempfile::TempDir,
    home: PathBuf,
    ah_home: PathBuf,
    bin_dir: PathBuf,
}

impl ScopedMachine {
    /// Plant a home with one installed, authenticated agent.
    ///
    /// `ah onboard` refuses to start without one, so this is the minimum a
    /// wizard run needs. The agent is a shim rather than a real binary: the
    /// wizard only ever asks whether it exists and whether its auth file does.
    fn new() -> Result<Self> {
        let root = tempfile::tempdir().context("create the scoped machine root")?;
        let home = root.path().join("home");
        let ah_home = root.path().join("ah-home");
        let bin_dir = root.path().join("bin");
        std::fs::create_dir_all(&ah_home)?;
        std::fs::create_dir_all(&bin_dir)?;

        // Codex: an `auth.json` under `$HOME/.codex` is what marks it
        // authenticated, and a binary on PATH is what marks it installed.
        std::fs::create_dir_all(home.join(".codex"))?;
        std::fs::write(home.join(".codex").join("auth.json"), "{}")?;
        write_shim(&bin_dir.join("codex"))?;
        write_supervisor_shims(&bin_dir)?;

        Ok(Self {
            _root: root,
            home,
            ah_home,
            bin_dir,
        })
    }

    fn config_path(&self) -> PathBuf {
        self.ah_home.join("config.toml")
    }

    /// The config this run wrote, or an empty table when it wrote none.
    fn config(&self) -> toml::Value {
        match std::fs::read_to_string(self.config_path()) {
            Ok(text) => text.parse().unwrap_or_else(|_| toml::Value::Table(Default::default())),
            Err(_) => toml::Value::Table(Default::default()),
        }
    }

    /// Start `ah onboard` on a pty wired to this machine.
    async fn start_wizard(&self) -> Result<tui_testing::TuiTestRunner> {
        let path = format!(
            "{}:{}",
            self.bin_dir.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        tui_testing::TestedTerminalProgram::new(ah_binary().to_string_lossy())
            .arg("onboard")
            .width(120)
            .height(40)
            .env("HOME", self.home.to_string_lossy())
            .env("AH_HOME", self.ah_home.to_string_lossy())
            // Load-bearing, not belt-and-braces. The autostart engine resolves
            // the REAL user's home out of the passwd database and deliberately
            // looks past `$HOME`, so that an agent sandbox cannot file a login
            // item where the desktop session will never read it. Without this
            // override a test that accepts the autostart default would write a
            // LaunchAgent into the developer's own `~/Library/LaunchAgents`.
            .env(ah_core::AH_TEST_HOME_ENV, self.home.to_string_lossy())
            // Never the developer's: see `write_supervisor_shims`.
            .env(
                "XDG_CONFIG_HOME",
                self.home.join(".config").to_string_lossy(),
            )
            .env("PATH", path)
            // Never let a scoped run reach a real platform session.
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL")
            .spawn()
            .await
            .context("spawn the onboarding wizard on a pty")
    }
}

/// A shim that exists and answers `--version`, which is all detection asks.
fn write_shim(path: &Path) -> Result<()> {
    ah_test_process_tree::write_executable(path, "#!/bin/sh\necho 'shim 1.0.0'\n")?;
    Ok(())
}

/// No-op stand-ins for the supervisor commands the run-modes step reaches
/// through `ah server autostart enable|disable` (both register the startup
/// service): the real ones would reload and start units in the developer's
/// own user manager. What these tests check is the artifact and the config.
fn write_supervisor_shims(dir: &Path) -> Result<()> {
    for supervisor in ["systemctl", "loginctl", "launchctl"] {
        write_shim(&dir.join(supervisor))?;
    }
    Ok(())
}

fn ah_binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// Wait for `text` to appear on the RENDERED SCREEN.
///
/// Deliberately not `expect()`, which matches the pty byte stream: a TUI
/// repaints, so the stream carries partial frames and escape sequences and a
/// stream match either fires on a half-drawn frame or never fires at all. The
/// screen is what a human sees, and it is what these tests assert against.
///
/// On failure the whole screen is included, because "timed out" alone tells
/// you nothing about which step the wizard was actually sitting on.
async fn expect_step(
    runner: &mut tui_testing::TuiTestRunner,
    text: &str,
    what: &str,
) -> Result<()> {
    if runner.wait_for_text(text, STEP_TIMEOUT).await.is_ok() {
        return Ok(());
    }
    anyhow::bail!(
        "timed out waiting for {what} (text {text:?}). The screen was:\n{}",
        runner.screen_text()
    )
}

/// Every file called `name` under `dir`.
fn find_files(dir: &Path, name: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return found;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(find_files(&path, name));
        } else if path.file_name().is_some_and(|f| f == name) {
            found.push(path);
        }
    }
    found
}

/// Read the screen once the current frame has finished arriving.
///
/// `wait_for_text` returns as soon as the text it was given shows up, which can
/// be mid-repaint: the parser has the new line but still holds the previous
/// step's text below it. Asserting on the whole screen at that moment reads a
/// blend of two frames. Draining to idle first is what makes a full-screen
/// assertion describe one frame.
async fn settled_screen(runner: &mut tui_testing::TuiTestRunner) -> String {
    let _ = runner.wait_for_render(1_000, 150).await;
    runner.screen_text()
}

/// The ids currently in the fleet.
async fn executor_ids(rest_base: &str) -> Vec<String> {
    list_executors(rest_base)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter_map(|row| row.get("id").and_then(|id| id.as_str()).map(str::to_owned))
        .collect()
}

/// Wait for the wizard to exit, reporting what it was doing if it does not.
///
/// The post-wizard work — applying the mode answers, persisting selections —
/// runs after the alternate screen is torn down, so a hang there leaves the
/// last frame up and a bare timeout tells you nothing about how far it got.
async fn finish(mut runner: tui_testing::TuiTestRunner) -> Result<i32> {
    // Let the post-wizard work print before judging it stuck.
    let _ = runner.drain_output(500).await;
    // Captured before the wait, which consumes the runner.
    let screen = runner.screen_text();
    let alive = runner.child_is_alive();
    let last_status = runner.child_last_status().map(ToOwned::to_owned);
    match tokio::time::timeout(STEP_TIMEOUT, runner.wait_for_exit()).await {
        Ok(code) => Ok(code?),
        Err(_) => anyhow::bail!(
            "the wizard did not exit (child_alive={alive}, last_status={last_status:?}). \
             The final screen was:\n{screen}"
        ),
    }
}

/// Skip signing in on the connect step, which every signed-out run opens on
/// (the login-first order of User-Onboarding.md § Step Numbering). "Skip for
/// now" is its third choice.
async fn skip_sign_in(runner: &mut tui_testing::TuiTestRunner) -> Result<()> {
    expect_step(runner, "Connect this computer", "the connect step").await?;
    expect_step(runner, "Step 1/", "the connect step numbered first").await?;
    runner.send(DOWN).await?;
    runner.send(DOWN).await?;
    runner.send(ENTER).await?;
    Ok(())
}

/// Drive the two required steps, which follow the connect and run-modes
/// steps: pick a multiplexer, pick an agent.
async fn complete_required_steps(runner: &mut tui_testing::TuiTestRunner) -> Result<()> {
    expect_step(
        runner,
        "Choose a terminal multiplexer",
        "the multiplexer step",
    )
    .await?;
    runner.send(ENTER).await?;

    expect_step(runner, "Set up your coding agents", "the agent step").await?;
    // Space selects the agent under the cursor; Enter confirms. Confirming with
    // nothing selected is refused by design, so the Space is load-bearing.
    runner.send(SPACE).await?;
    runner.send(ENTER).await?;
    Ok(())
}

/// Skipping sign-in leaves a working local install and no enrollment.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_onboard_skip_sign_in_stays_local() -> Result<()> {
    let machine = ScopedMachine::new()?;
    let mut runner = machine.start_wizard().await?;

    // The connect step comes first: a signed-out machine is asked, and the
    // user skips.
    skip_sign_in(&mut runner).await?;

    // The run-modes step follows: autostart is offered, remote-tasks is
    // disabled because this machine never signed in. Decline both, so the run
    // leaves nothing switched on behind it.
    expect_step(
        &mut runner,
        "How should Agent Harbor run",
        "the run-modes step",
    )
    .await?;
    expect_step(
        &mut runner,
        "Sign in to enable",
        "the disabled remote-tasks checkbox",
    )
    .await?;
    runner.send(SPACE).await?;
    runner.send(ENTER).await?;

    complete_required_steps(&mut runner).await?;

    expect_step(&mut runner, "You are all set", "the success panel").await?;
    runner.send(ENTER).await?;
    let code = finish(runner).await?;
    assert_eq!(code, 0, "skipping sign-in must not fail onboarding");

    // The skip is recorded, so a re-run does not ask again.
    let config = machine.config();
    let skipped = config
        .get("general")
        .and_then(|g| g.get("sign-in-skipped"))
        .or_else(|| config.get("sign-in-skipped"))
        .and_then(toml::Value::as_bool);
    assert_eq!(
        skipped,
        Some(true),
        "the skip must be recorded; config was {config:?}"
    );

    // Nothing was written that claims this machine joined a fleet, and no
    // server was recorded for a sign-in that never happened.
    assert!(
        config.get("remote-server").is_none()
            && config.get("general").and_then(|g| g.get("remote-server")).is_none(),
        "a skipped sign-in must not record a server; config was {config:?}"
    );
    let registry = machine.ah_home.join("enrollment-daemon").join("enrollments.toml");
    assert!(
        !registry.exists(),
        "a skipped sign-in must leave no enrollment rows, but {} exists",
        registry.display()
    );

    Ok(())
}

/// `ah onboard` opens the wizard when agents are installed but none is signed
/// in yet. Signing in and vault sync happen inside the wizard, so refusing to
/// start here would lock out the very steps that authenticate an agent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_onboard_starts_when_installed_agents_are_not_yet_authenticated() -> Result<()> {
    let machine = ScopedMachine::new()?;
    // Codex stays installed (its shim is still on PATH) but is signed out.
    std::fs::remove_file(machine.home.join(".codex").join("auth.json"))?;
    let mut runner = machine.start_wizard().await?;

    // The wizard opens. It does not bail with "No authenticated coding agent";
    // it opens on the connect step, and the user skips it and run-modes to
    // reach the agent step.
    skip_sign_in(&mut runner).await?;
    expect_step(
        &mut runner,
        "How should Agent Harbor run",
        "the run-modes step",
    )
    .await?;
    runner.send(ENTER).await?;
    expect_step(
        &mut runner,
        "Choose a terminal multiplexer",
        "the multiplexer step",
    )
    .await?;
    runner.send(ENTER).await?;
    expect_step(&mut runner, "Set up your coding agents", "the agent step").await?;
    // The installed agent is listed as not authenticated, so it cannot be picked yet.
    expect_step(
        &mut runner,
        "not authenticated",
        "the unauthenticated codex row",
    )
    .await?;
    let screen = runner.screen_text();
    assert!(
        screen.contains("Codex"),
        "the installed agent is listed:\n{screen}"
    );

    // Cancel the wizard so the run ends; the outcome of the run is not under test here.
    runner.send("\x03").await?;
    let _ = finish(runner).await;
    Ok(())
}

/// Declining both run-modes leaves every local feature working.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_onboard_both_modes_off_still_works() -> Result<()> {
    let machine = ScopedMachine::new()?;
    let mut runner = machine.start_wizard().await?;

    skip_sign_in(&mut runner).await?;

    // The run-modes step only appears when at least one mode is available. It
    // is skipped on a machine where neither is, which is itself the "both off"
    // outcome, so both paths are accepted here and the assertions below hold
    // either way.
    expect_step(
        &mut runner,
        "How should Agent Harbor run",
        "the run-modes step",
    )
    .await?;
    // Only autostart is actionable on a machine that skipped signing in; the
    // other checkbox is already off and cannot be toggled. Unchecking the one
    // that IS on is what "both off" means here.
    runner.send(SPACE).await?;
    runner.send(ENTER).await?;

    complete_required_steps(&mut runner).await?;

    expect_step(&mut runner, "You are all set", "the success panel").await?;
    runner.send(ENTER).await?;
    let code = finish(runner).await?;
    assert_eq!(
        code, 0,
        "declining both modes is a supported configuration, not an error"
    );

    // The install is usable: the binary still answers, against this very
    // profile, with no daemon and no modes switched on.
    let output = std::process::Command::new(ah_binary())
        .args(["config", "get", "multiplexer"])
        .env("HOME", &machine.home)
        .env("AH_HOME", &machine.ah_home)
        .reliable_output()
        .context("run `ah config get` against the onboarded profile")?;
    assert!(
        output.status.success(),
        "a both-modes-off install must still work; stderr was:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    // And nothing reports the machine as degraded.
    let config = machine.config();
    let autostart = config
        .get("daemon")
        .and_then(|d| d.get("autostart"))
        .and_then(toml::Value::as_bool);
    assert_ne!(
        autostart,
        Some(true),
        "autostart must not be on; config was {config:?}"
    );

    Ok(())
}

/// Plant an installed, authenticated agent in `home`, on a PATH `dir`.
fn plant_agent_fixture(home: &Path, root: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(home.join(".codex"))?;
    std::fs::write(home.join(".codex").join("auth.json"), "{}")?;
    let bin_dir = root.join("wizard-bin");
    std::fs::create_dir_all(&bin_dir)?;
    write_shim(&bin_dir.join("codex"))?;
    write_supervisor_shims(&bin_dir)?;
    Ok(bin_dir)
}

/// A wizard wired to a fleet-harness host.
///
/// The environment mirrors `UserHost::command`, which builds the same scoping
/// for ordinary `ah` invocations; a pty run needs it spelled out because it
/// does not go through `Command`.
fn wizard_on(user: &UserHost, root: &Path) -> tui_testing::TestedTerminalProgram {
    let bin_dir = root.join("wizard-bin");
    let path = format!(
        "{}:{}",
        bin_dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    tui_testing::TestedTerminalProgram::new(user.shim.to_string_lossy())
        .arg("onboard")
        .width(120)
        .height(40)
        .env("HOME", user.home.to_string_lossy())
        // See `ScopedMachine::start_wizard`: without this a run that confirms
        // autostart files a login item in the developer's real home.
        .env(ah_core::AH_TEST_HOME_ENV, user.home.to_string_lossy())
        .env(
            "XDG_CONFIG_HOME",
            user.home.join(".config").to_string_lossy(),
        )
        .env("AH_HOME", user.ah_home.to_string_lossy())
        .env("XDG_STATE_HOME", user.state.to_string_lossy())
        .env("XDG_RUNTIME_DIR", user.runtime.to_string_lossy())
        .env("AH_DAEMON_PID_FILE", user.pid_file.to_string_lossy())
        .env(
            "AH_DAEMON_CONTROL_SOCK",
            user.control_sock.to_string_lossy(),
        )
        .env("AH_DAEMON_DB_PATH", user.db_path.to_string_lossy())
        .env("AH_REST_PORT", "0")
        .env("AH_PREWARM_ENABLED", "false")
        .env("AH_BIN", user.shim.to_string_lossy())
        .env("AH_INVOCATION_LOG", user.invocations.to_string_lossy())
        .env("AH_INSECURE_TLS", "1")
        // As in `UserHost::command`: an inherited `AH_LOG_FILE` (a dev shell
        // exports the user's own `agent-harbor.log`) would hand the daemon the
        // wizard auto-starts the user's real log, which a test daemon must
        // never use (specs/Auto-Daemonization.md § Test-run binding).
        .env_remove("AH_LOG_FILE")
        .env_remove("XDG_DATA_HOME")
        .env("PATH", path)
}

/// Signing in through the wizard is what puts the machine in the fleet.
///
/// The point of this test is the ABSENCE of an enrollment step: the user signs
/// in, and the daemon enrolls the machine on their behalf. Nothing here enrolls
/// it by hand (an unattended `ah login`), and the invocation log is asserted to
/// prove it rather than leaving "we did not call it" as a property of how the
/// test happens to be written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_onboard_sign_in_enrolls_machine() -> Result<()> {
    let mut log = TestLog::create(SUITE, "e2e_onboard_sign_in_enrolls_machine")?;
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;

    let platform = start_platform(&root, &mut log).await?;
    // The proxy issues tokens on the first device poll and forwards everything
    // else upstream, so the device grant completes without a human at a
    // browser while the rest of the run talks to the real server.
    let proxy = start_auth_proxy(&platform.rest_base).await?;
    let user = UserHost::new(&root)?;

    plant_agent_fixture(&user.home, &root)?;

    let mut runner = wizard_on(&user, &root)
        // Sign in to the proxy rather than to whatever the developer's config
        // points at.
        .env("AH_REMOTE_SERVER", &proxy.base)
        .spawn()
        .await
        .context("spawn the onboarding wizard against the platform")?;

    // The fleet this platform starts with. It is NOT empty — the server seeds
    // demo executors (`linux-01`, `macos-01`, …) — which is exactly why this
    // test asserts that a NEW row appears rather than that any row exists. The
    // first version of it asserted the latter and passed without the wizard
    // enrolling anything at all.
    let before = executor_ids(&platform.rest_base).await;

    // Sign in: the first choice on the connect step, which the wizard opens on.
    expect_step(&mut runner, "Connect this computer", "the connect step").await?;
    runner.send(ENTER).await?;

    // The device grant's instructions are rendered IN the wizard.
    expect_step(&mut runner, "enter this code", "the device code prompt").await?;
    let grant_screen = settled_screen(&mut runner).await;
    log.record(format!("--- connect step ---\n{grant_screen}"));

    // Once approved, the wizard moves on by itself.
    expect_step(
        &mut runner,
        "How should Agent Harbor run",
        "the run-modes step",
    )
    .await?;
    // Accept the defaults: both modes on, which is what makes this machine
    // offer capacity.
    runner.send(ENTER).await?;

    complete_required_steps(&mut runner).await?;

    expect_step(&mut runner, "You are all set", "the success panel").await?;
    let success_screen = settled_screen(&mut runner).await;
    log.record(format!("--- success panel ---\n{success_screen}"));
    runner.send(ENTER).await?;
    let code = finish(runner).await?;
    assert_eq!(code, 0, "signing in through the wizard must succeed");

    // The machine is in the fleet, and the daemon is what put it there.
    // `wait_until` takes a synchronous predicate, and asking the server is an
    // async call, so the poll is spelled out here.
    let deadline = std::time::Instant::now() + ENROLL_TIMEOUT;
    let mut joined: Vec<String> = Vec::new();
    while std::time::Instant::now() < deadline {
        joined = executor_ids(&platform.rest_base)
            .await
            .into_iter()
            .filter(|id| !before.contains(id))
            .collect();
        if !joined.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert!(
        !joined.is_empty(),
        "signing in must add THIS machine to the fleet; the roster was unchanged from \
         {before:?}. {}",
        log.context()
    );

    // The sign-in itself really happened: a session exists for the server the
    // wizard was pointed at. Enrollment without this would mean the machine
    // joined for some reason other than the user signing in.
    // Searched rather than spelled out: the credentials directory is derived
    // from the resolved config, so hardcoding a path here would be asserting
    // this test's guess about that derivation rather than the session itself.
    let sessions = find_files(&root, "session.json");
    let signed_in = sessions
        .iter()
        .any(|path| std::fs::read_to_string(path).is_ok_and(|text| text.contains(&proxy.base)));
    assert!(
        signed_in,
        "the wizard must have written a session naming {}; found {sessions:?}",
        proxy.base
    );

    // And nothing enrolled it by hand. The shim logs every `ah` invocation,
    // including the daemon's own children, so this covers the whole run rather
    // than just what the test typed.
    let invocations = std::fs::read_to_string(&user.invocations).unwrap_or_default();
    // `enroll` also catches the unattended `ah login`'s `--enrollment` and
    // `--unless-enrolled`; its token, identity and fleet options are named on
    // their own.
    for forbidden in ["enroll", "--bootstrap-token", "--identity-", "--fleet-url"] {
        assert!(
            !invocations.contains(forbidden),
            "nothing may enroll this machine by hand (an unattended `ah login`) anywhere \
             in this test, but the invocation log mentions {forbidden}:\n{invocations}"
        );
    }

    proxy.stop();
    Ok(())
}

/// The default path leaves both modes actually in effect, without elevating.
///
/// "Both on by default" is only meaningful if confirming them does something:
/// a login registration that really exists and names the binary that will run,
/// and a machine that really accepts remote tasks. Both are read back off disk
/// rather than inferred from the wizard's exit code.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_onboard_default_modes_take_effect() -> Result<()> {
    let mut log = TestLog::create(SUITE, "e2e_onboard_default_modes_take_effect")?;
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;

    let platform = start_platform(&root, &mut log).await?;
    let proxy = start_auth_proxy(&platform.rest_base).await?;
    let user = UserHost::new(&root)?;
    plant_agent_fixture(&user.home, &root)?;

    let mut runner = wizard_on(&user, &root)
        .env("AH_REMOTE_SERVER", &proxy.base)
        .spawn()
        .await
        .context("spawn the wizard for the default path")?;

    // Take every default: sign in, then confirm both checkboxes as offered.
    expect_step(&mut runner, "Connect this computer", "the connect step").await?;
    runner.send(ENTER).await?;
    expect_step(
        &mut runner,
        "How should Agent Harbor run",
        "the run-modes step",
    )
    .await?;
    let modes_screen = settled_screen(&mut runner).await;
    log.record(format!("--- run-modes step ---\n{modes_screen}"));
    assert!(
        modes_screen.contains("[x] Start Agent Harbor automatically"),
        "autostart must be checked by default; screen was:\n{modes_screen}"
    );
    runner.send(ENTER).await?;

    complete_required_steps(&mut runner).await?;

    expect_step(&mut runner, "You are all set", "the success panel").await?;
    runner.send(ENTER).await?;
    let code = finish(runner).await?;
    assert_eq!(code, 0, "the default path must succeed");

    // The login registration exists and names the binary that will run. A
    // registration pointing at something else would start a different build,
    // or nothing at all after the next upgrade.
    let registration = registration_path(&user);
    assert!(
        registration.is_file(),
        "confirming autostart must leave a registration at {}; {}",
        registration.display(),
        log.context()
    );
    let artifact = std::fs::read_to_string(&registration)?;
    assert!(
        artifact.contains(&user.shim.to_string_lossy().to_string()),
        "the registration must name the binary this machine runs ({}); artifact was:\n{artifact}",
        user.shim.display()
    );

    // The machine really accepts remote tasks: the key is a boolean `true`,
    // not the string a config-set writer would leave.
    let config: toml::Value = std::fs::read_to_string(user.ah_home.join("config.toml"))
        .unwrap_or_default()
        .parse()
        .unwrap_or_else(|_| toml::Value::Table(Default::default()));
    assert_eq!(
        config
            .get("daemon")
            .and_then(|d| d.get("accept-remote-tasks"))
            .and_then(toml::Value::as_bool),
        Some(true),
        "accepting remote tasks must be recorded as a boolean; config was {config:?}"
    );

    // Nothing asked for a password anywhere. The modes are per-user by
    // construction, and an onboarding run that elevated would be a defect even
    // if it succeeded.
    let invocations = std::fs::read_to_string(&user.invocations).unwrap_or_default();
    for forbidden in ["sudo", "osascript", "SMJobBless", "pkexec"] {
        assert!(
            !invocations.contains(forbidden),
            "onboarding must never elevate, but the invocation log mentions {forbidden}:\n{invocations}"
        );
    }

    proxy.stop();
    Ok(())
}

/// Where this platform records a per-user login registration.
fn registration_path(user: &UserHost) -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        user.home
            .join("Library")
            .join("LaunchAgents")
            .join(format!("{}.plist", ah_core::resident::DAEMON_APP.app_id))
    }
    #[cfg(not(target_os = "macos"))]
    {
        user.home
            .join(".config")
            .join("systemd")
            .join("user")
            .join(ah_core::resident::DAEMON_APP.systemd_unit_name)
    }
}

// ---------------------------------------------------------------------------
// Login-First Onboarding M4: sign in first, and skip what the vault provides
// ---------------------------------------------------------------------------
//
// Stand-ins in this section, and why each is acceptable:
//
// - The platform's vault relay is the shared `MockVaultRelay` of the
//   `ah credentials` suites. The real relay lives in the commercial platform
//   workspace; the stand-in serves the same object endpoints with the same
//   optimistic concurrency, so what the wizard pulls and pushes is exactly
//   what the sync client exchanges with the real one.
// - The device-authorization grant (`/api/v1/auth/device/{code,token}`) is
//   answered by two routes mounted on the relay's address, approving on the
//   first poll, as `onboard_api_test.rs` does for the REST surface. Those
//   endpoints are the hosted control plane's, which is not in this workspace,
//   and the test is about what follows the approval, not the approval itself.
// - The user's other machine, which sealed and pushed the account's objects,
//   is not a second `ah` process but the library calls `ah credentials`
//   makes, so the relay holds exactly what another machine would have
//   uploaded.
// - Agents on `PATH` are shell scripts answering `--version`, and the
//   supervisor commands are no-ops (`write_supervisor_shims`).
// - `AH_DAEMON_INPROC` makes sign-in's best-effort daemon poke refuse to
//   fork a daemon from the test, and the daemon socket and pid paths point
//   into the scoped machine, so no developer daemon is reached. Fleet
//   enrollment after sign-in is covered by `e2e_onboard_sign_in_enrolls_machine`.

// `start` is the one constructor this suite does not call.
#[allow(dead_code)]
#[path = "common/mock_vault_relay.rs"]
mod mock_vault_relay;
use mock_vault_relay::MockVaultRelay;

/// The vault passphrase both machines of the account share.
const VAULT_PASS: &str = "login-first-onboarding-e2e-passphrase";
/// The account the device grant signs in.
const ACCOUNT_EMAIL: &str = "alice@example.com";
/// The Claude session the other machine synced, and the different one the
/// local browser holds: which of the two the managed profile ends up with is
/// what tells a skipped migration from a repeated one.
const VAULT_CLAUDE_SESSION: &str = "sk-ant-sid01-from-the-vault";
const LOCAL_CLAUDE_SESSION: &str = "sk-ant-sid01-from-the-local-browser";
const LOCAL_CHATGPT_SESSION: &str = "local-chatgpt-session-token";

/// An access token shaped like the platform's, whose claims name the
/// account, so the completion screen can show who signed in.
fn access_token() -> String {
    use base64::Engine as _;
    let claims = serde_json::json!({ "email": ACCOUNT_EMAIL, "sub": "user-1" });
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string());
    format!("header.{payload}.signature")
}

/// The device grant, approved on the first poll.
fn device_grant_routes() -> axum::Router {
    use axum::{Json, routing::post};
    use serde_json::json;
    axum::Router::new()
        .route(
            "/api/v1/auth/device/code",
            post(|| async {
                Json(json!({
                    "device_code": "login-first-device-code",
                    "user_code": "LOGN-1RST",
                    "verification_uri": "https://example.test/activate",
                    "expires_in": 600,
                    "interval": 0
                }))
            }),
        )
        .route(
            "/api/v1/auth/device/token",
            post(|| async {
                Json(json!({
                    "access_token": access_token(),
                    "refresh_token": "login-first-refresh-token",
                    "token_type": "Bearer",
                    "expires_in": 3600
                }))
            }),
        )
}

/// A persistent session cookie for `domain`, valid for a day.
fn session_cookie(domain: &str, name: &str, value: &str) -> browser_credentials_migration::Cookie {
    use browser_credentials_migration::{Cookie, CookieExpiry, CookieValue, SameSite};
    let now = chrono::Utc::now().timestamp();
    Cookie {
        domain: domain.to_string(),
        name: name.to_string(),
        path: "/".to_string(),
        value: CookieValue::Plaintext(value.to_string()),
        expires: CookieExpiry::AtUnixSeconds(now + 86_400),
        secure: true,
        http_only: true,
        same_site: SameSite::Lax,
        created: now,
        last_accessed: now,
    }
}

/// The value a cookie read back from a store holds.
fn cookie_value(cookie: &browser_credentials_migration::Cookie) -> String {
    match &cookie.value {
        browser_credentials_migration::CookieValue::Plaintext(value) => value.clone(),
        browser_credentials_migration::CookieValue::ChromiumEncrypted {
            plaintext_field, ..
        } => plaintext_field.clone(),
    }
}

/// The user's other machine: it seals a Claude login and a managed browser
/// profile holding a Claude session into its vault and pushes both. Returns
/// its credentials directory, whose wrapped UMK every device of the vault
/// shares.
async fn seal_and_push_from_another_device(root: &Path, relay: &MockVaultRelay) -> Result<PathBuf> {
    use ah_cli::credentials::vault_bridge::{self, SealOutcome};
    use ah_credentials::storage::{load_registry, save_registry, write_account_credentials};
    use ah_credentials::{Account, AgentSoftware, CredentialKind, CredentialsConfig};
    use ah_vault::Vault;
    use ah_vault_sync_client::{SyncDirection, VaultSyncClient, VaultSyncTransport};
    use browser_credentials_migration::{CookieWriter as _, chromium::ChromiumCookieStore};

    let config = CredentialsConfig {
        storage_path: Some(root.join("other-device/credentials")),
        ..CredentialsConfig::default()
    };
    let credentials_dir = config.storage_dir()?;
    Vault::open(&credentials_dir).create(VAULT_PASS)?;
    let mut vault = Vault::open(&credentials_dir);
    vault.unlock(VAULT_PASS)?;

    let mut account = Account::new("work".to_string(), AgentSoftware::Claude);
    account.credential_kind = Some(CredentialKind::LongLivedIssuedToken);
    let credential = serde_json::json!({
        "CLAUDE_CODE_OAUTH_TOKEN": "sk-ant-oat01-login-first-onboarding",
        "token_kind": "setup-token",
        "expires_at": "2027-10-12T00:00:00Z",
    });
    write_account_credentials(&config, &account, &credential, None, None).await?;
    let mut registry = load_registry(&config).await?;
    registry.accounts.push(account.clone());
    save_registry(&config, &registry).await?;
    let sealed = vault_bridge::seal_account(&mut vault, &config, &account, None).await?;
    anyhow::ensure!(
        matches!(sealed, SealOutcome::Sealed(_)),
        "the login must be sealed: {sealed:?}"
    );

    let profile_dir = root.join("other-device/profiles/default");
    std::fs::create_dir_all(&profile_dir)?;
    agent_browser_profiles::ProfileMetadata {
        schema_version: agent_browser_profiles::CURRENT_SCHEMA_VERSION,
        profile_name: "default".to_string(),
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        created_by: vec!["onboard-wizard-e2e".to_string()],
        ..Default::default()
    }
    .write_to(profile_dir.join(agent_browser_profiles::METADATA_FILE_NAME))?;
    let chromium = profile_dir.join("browsers/chromium/Default");
    std::fs::create_dir_all(&chromium)?;
    ChromiumCookieStore::new(&chromium).write_cookies(&[session_cookie(
        ".claude.ai",
        "sessionKey",
        VAULT_CLAUDE_SESSION,
    )])?;
    vault_bridge::seal_browser_profile(&mut vault, &profile_dir)?;

    let transport = VaultSyncTransport::from_url(&relay.base_url, access_token())?;
    let pushed = VaultSyncClient::new(transport)
        .sync_once(&mut vault, SyncDirection::Push)
        .await?;
    vault.lock();
    anyhow::ensure!(
        pushed.pushed.len() == 2,
        "both objects must reach the relay: {pushed:?}"
    );
    Ok(credentials_dir)
}

/// The screen line that names `text`, or a failure that shows the screen.
fn line_with<'a>(screen: &'a str, text: &str) -> Result<&'a str> {
    screen
        .lines()
        .find(|line| line.contains(text))
        .with_context(|| format!("no line names {text:?}. The screen was:\n{screen}"))
}

/// Signing in on Step 1 pulls the account's vault before anything else is
/// asked: the agent the vault provided is pre-selected on Step 4 without an
/// import prompt, and Step 5 offers only the browser session the vault does
/// not hold, migrating it without overwriting the synced one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_onboard_login_first_syncs_vault_and_skips_imported_credentials() -> Result<()> {
    use browser_credentials_migration::{
        CookieReader as _, CookieWriter as _, chromium::ChromiumCookieStore,
    };

    let mut log = TestLog::create(
        SUITE,
        "e2e_onboard_login_first_syncs_vault_and_skips_imported_credentials",
    )?;
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;

    let relay = MockVaultRelay::start_with_routes(device_grant_routes()).await;
    let other_device = seal_and_push_from_another_device(&root, &relay).await?;
    let objects_before = relay.stored_objects();

    // This machine: Claude Code installed but signed out, Codex installed
    // with a local credential to import, a local Chrome profile holding a
    // Claude and a ChatGPT session, and the account's vault (the wrapped UMK
    // is shared, as on any device of the vault) holding nothing yet.
    let home = root.join("home");
    let xdg_config = home.join(".config");
    let ah_home = root.join("ah-home");
    let bin_dir = root.join("bin");
    let profiles = root.join("agent-profiles");
    let state_dir = root.join("state");
    let runtime_dir = root.join("runtime");
    for dir in [
        &home,
        &ah_home,
        &bin_dir,
        &profiles,
        &state_dir,
        &runtime_dir,
    ] {
        std::fs::create_dir_all(dir)?;
    }
    write_shim(&bin_dir.join("claude-code"))?;
    write_shim(&bin_dir.join("codex"))?;
    write_supervisor_shims(&bin_dir)?;
    std::fs::create_dir_all(home.join(".codex"))?;
    std::fs::write(home.join(".codex").join("auth.json"), "{}")?;
    let vault_dir = ah_home.join("credentials").join("vault");
    std::fs::create_dir_all(&vault_dir)?;
    std::fs::copy(
        other_device.join("vault/umk.json"),
        vault_dir.join("umk.json"),
    )?;
    let local_chrome = xdg_config.join("google-chrome").join("Default");
    ChromiumCookieStore::new(&local_chrome).write_cookies(&[
        session_cookie(".claude.ai", "sessionKey", LOCAL_CLAUDE_SESSION),
        session_cookie(
            ".chatgpt.com",
            "__Secure-next-auth.session-token",
            LOCAL_CHATGPT_SESSION,
        ),
    ])?;

    let path = format!(
        "{}:{}",
        bin_dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut runner = tui_testing::TestedTerminalProgram::new(ah_binary().to_string_lossy())
        .arg("onboard")
        .width(120)
        .height(40)
        .env("HOME", home.to_string_lossy())
        .env("AH_HOME", ah_home.to_string_lossy())
        // See `ScopedMachine::start_wizard`: without this a run that touches
        // autostart files a login item in the developer's real home.
        .env(ah_core::AH_TEST_HOME_ENV, home.to_string_lossy())
        .env("XDG_CONFIG_HOME", xdg_config.to_string_lossy())
        .env("XDG_STATE_HOME", state_dir.to_string_lossy())
        .env("XDG_RUNTIME_DIR", runtime_dir.to_string_lossy())
        .env(
            "AH_DAEMON_PID_FILE",
            root.join("daemon.pid").to_string_lossy(),
        )
        .env(
            "AH_DAEMON_CONTROL_SOCK",
            runtime_dir.join("daemon.sock").to_string_lossy(),
        )
        .env(
            "AH_DAEMON_DB_PATH",
            state_dir.join("daemon.sqlite").to_string_lossy(),
        )
        .env("AH_DAEMON_INPROC", "1")
        .env("AGENT_BROWSER_PROFILES_DIR", profiles.to_string_lossy())
        // The pull runs on the sign-in task, which has no terminal to prompt
        // on: the passphrase reaches the unlock through the environment.
        .env("AH_VAULT_PASSPHRASE", VAULT_PASS)
        .env("AH_REMOTE_SERVER", &relay.base_url)
        .env_remove("AH_REST_BASE_URL")
        .env("PATH", path)
        .spawn()
        .await
        .context("spawn the onboarding wizard against the relay")?;

    // Step 1 is the connect step, of five: nothing is synced yet, so every
    // step has something to ask.
    expect_step(&mut runner, "Connect this computer", "the connect step").await?;
    let connect_screen = settled_screen(&mut runner).await;
    log.record(format!("--- connect step ---\n{connect_screen}"));
    anyhow::ensure!(
        connect_screen.contains("Step 1/5"),
        "the connect step must be step 1 of 5. {}",
        log.context()
    );
    runner.send(ENTER).await?;

    // The grant is approved at once; the vault pull follows on the same task
    // and the wizard moves on by itself. The browser step is still planned:
    // the local ChatGPT session is not in the vault.
    expect_step(
        &mut runner,
        "How should Agent Harbor run",
        "the run-modes step",
    )
    .await?;
    let modes_screen = settled_screen(&mut runner).await;
    log.record(format!("--- run-modes step ---\n{modes_screen}"));
    anyhow::ensure!(
        modes_screen.contains("Step 2/5"),
        "run-modes must follow the connect step. {}",
        log.context()
    );
    // Decline both modes, so the run starts no daemon and enrolls nothing.
    runner.send(SPACE).await?;
    runner.send(DOWN).await?;
    runner.send(SPACE).await?;
    let declined = settled_screen(&mut runner).await;
    anyhow::ensure!(
        !declined.contains("[x]"),
        "both modes must be off before confirming. The screen was:\n{declined}"
    );
    runner.send(ENTER).await?;

    expect_step(
        &mut runner,
        "Choose a terminal multiplexer",
        "the multiplexer step",
    )
    .await?;
    anyhow::ensure!(
        settled_screen(&mut runner).await.contains("Step 3/5"),
        "the multiplexer step must be step 3"
    );
    runner.send(ENTER).await?;

    // Step 4: Claude Code came from the vault and is pre-selected; Codex,
    // which only has a local credential, is not, and is offered its import.
    expect_step(&mut runner, "synced from vault", "the synced agent").await?;
    let agents_screen = settled_screen(&mut runner).await;
    log.record(format!("--- agent step ---\n{agents_screen}"));
    anyhow::ensure!(
        agents_screen.contains("Step 4/5"),
        "the agent step must be step 4. {}",
        log.context()
    );
    let claude = line_with(&agents_screen, "Claude Code")?;
    anyhow::ensure!(
        claude.contains('☑') && claude.contains("synced from vault") && !claude.contains("press i"),
        "Claude Code must be pre-selected as synced, with no import prompt: {claude:?}"
    );
    let codex = line_with(&agents_screen, "Codex")?;
    anyhow::ensure!(
        codex.contains('☐') && codex.contains("press i to import"),
        "Codex must be offered its import and not be pre-selected: {codex:?}"
    );
    // Enter with no Space: the pre-selection alone is a valid answer. Had
    // Claude Code not been pre-selected, the step would refuse to advance.
    runner.send(ENTER).await?;

    // Step 5 offers only ChatGPT, and says Claude is already synced.
    expect_step(
        &mut runner,
        "Import browser credentials",
        "the browser step",
    )
    .await?;
    let browser_screen = settled_screen(&mut runner).await;
    log.record(format!("--- browser step ---\n{browser_screen}"));
    let chrome = line_with(&browser_screen, "Google Chrome / Default")?;
    anyhow::ensure!(
        chrome.contains("[ChatGPT]"),
        "only the unsynced ChatGPT session is offered: {chrome:?}"
    );
    anyhow::ensure!(
        browser_screen.contains("(Claude already synced from vault ✓)"),
        "the synced Claude session is noted. {}",
        log.context()
    );
    runner.send(SPACE).await?;
    runner.send(ENTER).await?;

    expect_step(&mut runner, "You are all set", "the success panel").await?;
    let success_screen = settled_screen(&mut runner).await;
    log.record(format!("--- success panel ---\n{success_screen}"));
    for expected in [
        ACCOUNT_EMAIL,
        "1 agent credential & 1 browser profile synced from your vault",
        "Claude Code (synced from vault)",
        "Already synced from vault: Claude",
        "cookies migrated",
    ] {
        anyhow::ensure!(
            success_screen.contains(expected),
            "the success panel must say {expected:?}. {}",
            log.context()
        );
    }
    runner.send(ENTER).await?;
    let code = finish(runner).await?;
    anyhow::ensure!(
        code == 0,
        "onboarding must succeed (exit {code}). {}",
        log.context()
    );

    // The selection is the synced agent.
    let config: toml::Value = std::fs::read_to_string(ah_home.join("config.toml"))
        .context("read the onboarded config")?
        .parse()?;
    let agents = config
        .get("general")
        .and_then(|g| g.get("agents"))
        .or_else(|| config.get("agents"))
        .and_then(toml::Value::as_array)
        .cloned()
        .unwrap_or_default();
    anyhow::ensure!(
        agents == vec![toml::Value::String("claude-code".into())],
        "the selected agents must be the synced one; config was {config:?}"
    );

    // The pull materialized the vault's login in this machine's registry.
    let credentials = ah_credentials::CredentialsConfig {
        storage_path: Some(ah_home.join("credentials")),
        ..ah_credentials::CredentialsConfig::default()
    };
    let registry = ah_credentials::storage::load_registry(&credentials).await?;
    anyhow::ensure!(
        registry
            .find_account_by_name_and_agent("work", &ah_credentials::AgentSoftware::Claude)
            .is_some(),
        "the pulled Claude login must be in accounts.toml"
    );

    // The managed profile kept the vault's Claude session (the migration
    // skipped the local one) and gained the local ChatGPT session.
    let managed = ChromiumCookieStore::new(profiles.join("default/browsers/chromium/Default"));
    let claude_cookies = managed.read_cookies(&[".claude.ai"])?;
    anyhow::ensure!(
        claude_cookies.len() == 1 && cookie_value(&claude_cookies[0]) == VAULT_CLAUDE_SESSION,
        "the synced Claude session must not be overwritten by the local one: {:?}",
        claude_cookies.iter().map(cookie_value).collect::<Vec<_>>()
    );
    let chatgpt_cookies = managed.read_cookies(&[".chatgpt.com"])?;
    anyhow::ensure!(
        chatgpt_cookies.len() == 1 && cookie_value(&chatgpt_cookies[0]) == LOCAL_CHATGPT_SESSION,
        "the unsynced ChatGPT session must be migrated: {:?}",
        chatgpt_cookies.iter().map(cookie_value).collect::<Vec<_>>()
    );

    // And the profile, now holding ChatGPT too, was sealed and pushed: the
    // relay holds a newer version of the synced profile object (no new
    // object), and the other machine, pulling it, finds the ChatGPT session
    // in it.
    let objects_after = relay.stored_objects();
    let versions = |objects: &std::collections::BTreeMap<String, (i64, String)>| {
        objects
            .iter()
            .map(|(id, (version, _))| (id.clone(), *version))
            .collect::<Vec<_>>()
    };
    let profile_id = objects_before
        .keys()
        .find(|id| id.contains("browser-profile"))
        .cloned()
        .with_context(|| {
            format!(
                "no browser-profile object in {:?}",
                versions(&objects_before)
            )
        })?;
    anyhow::ensure!(
        objects_after.len() == objects_before.len()
            && objects_after.get(&profile_id).map(|(v, _)| *v)
                > objects_before.get(&profile_id).map(|(v, _)| *v),
        "the migrated profile must be pushed as a new version of the synced one: \
         before {:?}, after {:?}",
        versions(&objects_before),
        versions(&objects_after)
    );
    let pulled_domains = {
        use ah_vault::{LocalObject, Vault};
        use ah_vault_sync_client::{SyncDirection, VaultSyncClient, VaultSyncTransport};
        let mut vault = Vault::open(&other_device);
        vault.unlock(VAULT_PASS)?;
        let transport = VaultSyncTransport::from_url(&relay.base_url, access_token())?;
        VaultSyncClient::new(transport)
            .sync_once(&mut vault, SyncDirection::Pull)
            .await?;
        let Some(LocalObject::Personal(object)) = vault.read_object(&profile_id)? else {
            anyhow::bail!("the other machine holds no personal object {profile_id}");
        };
        let payload: serde_json::Value =
            serde_json::from_slice(&vault.open_sealed_object(&object)?)?;
        vault.lock();
        payload["cookies"]
            .as_array()
            .map(|cookies| {
                cookies
                    .iter()
                    .filter_map(|c| c["domain"].as_str().map(str::to_owned))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    anyhow::ensure!(
        pulled_domains.iter().any(|d| d == ".chatgpt.com")
            && pulled_domains.iter().any(|d| d == ".claude.ai"),
        "the other machine must receive the profile with both sessions: {pulled_domains:?}"
    );
    Ok(())
}
