// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The one "Start at startup" toggle (operator, 2026-11-18, Q5): it covers the
//! per-user daemon and the Background Process (Tier 1, the tray) together.
//! Off removes both login registrations; on writes both.
//!
//! The daemon's registration keeps the setting (`daemon.autostart`) and the
//! engine's rules (an installer's own registration is never rewritten or
//! removed, no elevation); this module adds the second registration beside it.
//!
//! The Background Process is registered only where this host has one: a host
//! with no `ah-background` (a headless server) gets the daemon alone. A
//! registration that already exists and points elsewhere is left alone when
//! the toggle goes on: the GUI registers a packaged AppImage's own image
//! (`ah-background install --appimage`, specs/Agent-Harbor-GUI.md), and a
//! rewrite from a different binary would break that login start.

use std::path::{Path, PathBuf};

use super::autostart::{
    AutostartAction, AutostartEngine, AutostartError, AutostartOutcome, AutostartSpec,
    AutostartStatus, BACKGROUND_APP, LEGACY_TIER1_APP,
};

/// The Background Process's login registration for `program`: bound to the
/// graphical session on Linux, and relaunched after a crash on every platform
/// that can (launchd `KeepAlive` + `ThrottleInterval`, the unit's
/// `Restart=on-failure` with its start limit), as the daemon's is.
///
/// Sound for launchd because every deliberate end of the process exits 0: the
/// tray's Quit and "already running" return normally.
pub fn background_spec(program: impl Into<PathBuf>) -> AutostartSpec {
    AutostartSpec::new(BACKGROUND_APP, program)
        .with_graphical_session()
        .with_keep_alive_after_failure(true)
}

/// What the toggle did to the Background Process's registration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackgroundLogin {
    /// `None` when nothing was changed because there was nothing to do.
    pub action: Option<AutostartAction>,
    pub status: AutostartStatus,
    /// Why nothing was written, when that is the case.
    pub note: Option<String>,
}

/// The registrations the toggle drives.
pub struct LoginTargets<'a, 'r> {
    pub daemon: &'a AutostartEngine<'r>,
    /// The daemon's registration; the caller decides `start_now`.
    pub daemon_spec: &'a AutostartSpec,
    pub background: &'a AutostartEngine<'r>,
    /// The engine for [`LEGACY_TIER1_APP`], whose registration is removed with
    /// the current one.
    pub legacy: &'a AutostartEngine<'r>,
    /// The Background Process binary on this host, if there is one.
    pub background_program: Option<&'a Path>,
}

/// What [`set_start_at_startup`] did.
#[derive(Debug)]
pub struct StartAtStartupOutcome {
    pub daemon: AutostartOutcome,
    pub background: BackgroundLogin,
}

/// Turn "Start at startup" on or off for both registrations. Both are always
/// attempted, so a daemon registration that cannot be changed never leaves the
/// tray registered after "off"; the first error is returned.
pub fn set_start_at_startup(
    desired: bool,
    targets: &LoginTargets<'_, '_>,
) -> Result<StartAtStartupOutcome, AutostartError> {
    let daemon = if desired {
        targets.daemon.enable(targets.daemon_spec)
    } else {
        targets.daemon.disable(targets.daemon_spec)
    };
    let background = set_background_login(
        targets.background,
        targets.legacy,
        targets.background_program,
        desired,
    );
    Ok(StartAtStartupOutcome {
        daemon: daemon?,
        background: background?,
    })
}

/// The Background Process half of the toggle.
pub fn set_background_login(
    background: &AutostartEngine<'_>,
    legacy: &AutostartEngine<'_>,
    program: Option<&Path>,
    desired: bool,
) -> Result<BackgroundLogin, AutostartError> {
    // The spec only identifies what to remove or compare; any absolute path
    // does for a removal.
    let spec = background_spec(program.unwrap_or_else(|| Path::new("/ah-background")));
    if !desired {
        let outcome = background.disable(&spec)?;
        // An upgraded login must not keep starting the old name.
        legacy.disable(&AutostartSpec::new(LEGACY_TIER1_APP, spec.program.clone()))?;
        return Ok(BackgroundLogin {
            action: Some(outcome.action),
            status: outcome.status,
            note: None,
        });
    }
    let Some(program) = program else {
        return Ok(BackgroundLogin {
            action: None,
            status: background.status(&spec),
            note: Some(
                "no Background Process (ah-background) is installed beside this `ah`, so only \
                 the daemon starts at login"
                    .to_owned(),
            ),
        });
    };
    let before = background.status(&spec);
    if before.registration.is_some() && before.stale {
        return Ok(BackgroundLogin {
            action: None,
            note: Some(format!(
                "the Background Process already has a login registration for {}; it was left \
                 as it is",
                before
                    .program
                    .as_deref()
                    .map_or_else(|| "another program".to_owned(), |p| p.display().to_string())
            )),
            status: before,
        });
    }
    // Starting it now is the GUI's and the login's business, not the CLI's.
    let outcome = background.enable(&background_spec(program).with_start_now(false))?;
    Ok(BackgroundLogin {
        action: Some(outcome.action),
        status: outcome.status,
        note: None,
    })
}
