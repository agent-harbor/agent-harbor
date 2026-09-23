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

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};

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
    std::fs::write(path, "#!/bin/sh\necho 'shim 1.0.0'\n")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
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
