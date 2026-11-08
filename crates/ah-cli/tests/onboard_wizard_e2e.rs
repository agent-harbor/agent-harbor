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

// Unix-only, like the fleet_connect_m2/m3/m4 suites that share this harness:
// `fleet_connect_harness` stops the daemon with `libc::kill(SIGTERM)`.
#![cfg(unix)]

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

/// Drive the two steps every run begins with: pick a multiplexer, pick an agent.
async fn complete_required_steps(runner: &mut tui_testing::TuiTestRunner) -> Result<()> {
    expect_step(runner, "Step 1/", "the multiplexer step").await?;
    runner.send(ENTER).await?;

    expect_step(runner, "Step 2/", "the agent step").await?;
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

    complete_required_steps(&mut runner).await?;

    // The connect step: a signed-out machine is asked, and "Skip for now" is
    // the third choice.
    expect_step(&mut runner, "Connect this computer", "the connect step").await?;
    runner.send(DOWN).await?;
    runner.send(DOWN).await?;
    runner.send(ENTER).await?;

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

    // The wizard opens. It does not bail with "No authenticated coding agent".
    expect_step(&mut runner, "Step 1/", "the multiplexer step").await?;
    runner.send(ENTER).await?;
    expect_step(&mut runner, "Step 2/", "the agent step").await?;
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

    complete_required_steps(&mut runner).await?;

    expect_step(&mut runner, "Connect this computer", "the connect step").await?;
    runner.send(DOWN).await?;
    runner.send(DOWN).await?;
    runner.send(ENTER).await?;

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
        .output()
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

    complete_required_steps(&mut runner).await?;

    // Sign in: the first choice on the connect step.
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

    complete_required_steps(&mut runner).await?;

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
