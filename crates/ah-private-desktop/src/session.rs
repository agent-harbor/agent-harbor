// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A private GuiAssert `headless` session with fixture applications in it.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ah_desktop_guiassert::contract::{AppLaunchData, Lifetime, Session, SessionKind};
use ah_desktop_guiassert::requests::{AppLaunchRequest, SessionStartRequest, TreeScope};
use ah_desktop_guiassert::{GuiAssert, GuiAssertConfig, GuiAssertError, TransportKind};

/// GuiAssert's Linux backend for a headless session with its own X server,
/// D-Bus and AT-SPI buses (GuiAssert: `linux-xvfb` starts headless sessions
/// only).
pub const SESSION_BACKEND: (&str, &str) = ("GUIASSERT_SESSION_BACKEND", "linux-xvfb");

/// What can go wrong with a private session.
#[derive(Debug, thiserror::Error)]
pub enum PrivateSessionError {
    /// GuiAssert answered a session that is not private.
    #[error("{0}")]
    NotPrivate(String),
    /// A fixture application did not come up.
    #[error("{0}")]
    App(String),
    #[error(transparent)]
    GuiAssert(#[from] GuiAssertError),
}

/// Refuse anything but a private session: capture code under measurement or
/// test must never capture the operator's own display.
pub fn ensure_private(session: &Session) -> Result<(), PrivateSessionError> {
    if session.kind == SessionKind::Host
        || !session.isolation.pixels
        || !session.env.contains_key("DISPLAY")
    {
        return Err(PrivateSessionError::NotPrivate(format!(
            "session {} is not a private display (kind {:?}, isolated pixels {}); refusing to \
             capture it",
            session.id, session.kind, session.isolation.pixels
        )));
    }
    Ok(())
}

/// A CLI binding to `bin` with its own `state_dir` that starts headless
/// sessions on [`SESSION_BACKEND`].
pub fn headless_binding(bin: &Path, state_dir: &Path, timeout_ms: u64) -> GuiAssert {
    let mut config = GuiAssertConfig::new(bin, TransportKind::Cli);
    config.state_dir = Some(state_dir.to_path_buf());
    config.timeout_ms = Some(timeout_ms);
    GuiAssert::new(config.with_child_env(SESSION_BACKEND.0, SESSION_BACKEND.1))
}

/// A running private session; stopped (with every application in it) on
/// drop.
#[derive(Debug)]
pub struct PrivateSession {
    ga: GuiAssert,
    name: String,
    session: Session,
    apps: Vec<i64>,
    stopped: bool,
}

impl PrivateSession {
    /// Start a detached `headless` session named `name` of `size` over `ga`
    /// (see [`headless_binding`]) and check that it is private.
    pub fn start(
        ga: &GuiAssert,
        name: &str,
        size: (u32, u32),
    ) -> Result<Self, PrivateSessionError> {
        let session = ga.session_start(&SessionStartRequest {
            kind: SessionKind::Headless,
            name: Some(name.to_string()),
            size: Some(size),
            scale: None,
            lifetime: Lifetime::Detached,
            vnc: false,
        })?;
        let live = Self {
            ga: ga.clone(),
            name: name.to_string(),
            session,
            apps: Vec::new(),
            stopped: false,
        };
        ensure_private(&live.session)?;
        Ok(live)
    }

    /// The session record GuiAssert returned.
    pub fn session(&self) -> &Session {
        &self.session
    }

    /// The session's id (its name).
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The binding bound to this session.
    pub fn binding(&self) -> GuiAssert {
        self.ga.with_session(self.name.clone())
    }

    /// Launch `argv` into the session with `env` over the session's own,
    /// wait for its window and for its accessibility tree to be on the
    /// session's AT-SPI bus.
    pub fn launch(
        &mut self,
        argv: Vec<String>,
        env: Vec<(String, String)>,
        home: &Path,
    ) -> Result<AppLaunchData, PrivateSessionError> {
        let home = home.display().to_string();
        let mut full_env = vec![
            ("HOME".to_string(), home.clone()),
            ("XDG_DATA_HOME".to_string(), format!("{home}/.local/share")),
            ("XDG_CACHE_HOME".to_string(), format!("{home}/.cache")),
            ("XDG_STATE_HOME".to_string(), format!("{home}/.local/state")),
            ("XDG_CONFIG_HOME".to_string(), format!("{home}/.config")),
            // The software renderer: flat colours stay exact and no GPU is
            // involved.
            ("GSK_RENDERER".to_string(), "cairo".to_string()),
        ];
        full_env.extend(env);
        let gs = self.binding();
        let launch = gs.app_launch(&AppLaunchRequest {
            argv,
            wait_window_ms: Some(30_000),
            env: full_env,
        })?;
        self.apps.push(launch.app.pid);
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            match gs.tree(&TreeScope::Pid(launch.app.pid), Some(1), Some(10)) {
                Ok(_) => break,
                Err(e) if Instant::now() > deadline => {
                    return Err(PrivateSessionError::App(format!(
                        "the fixture app never became accessible: {e}"
                    )));
                }
                Err(_) => std::thread::sleep(Duration::from_millis(200)),
            }
        }
        Ok(launch)
    }

    /// Stop every launched application and the session (idempotent).
    pub fn stop(&mut self) {
        if self.stopped {
            return;
        }
        self.stopped = true;
        let gs = self.binding();
        for pid in self.apps.drain(..) {
            let _ = gs.app_quit(pid, true);
        }
        if self.ga.session_stop(&self.name, false).is_err() {
            let _ = self.ga.session_stop(&self.name, true);
        }
    }
}

impl Drop for PrivateSession {
    fn drop(&mut self) {
        self.stop();
    }
}

/// A fresh private directory (mode 0700).
pub fn private_dir(path: &Path) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::create_dir_all(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    Ok(path.to_path_buf())
}
