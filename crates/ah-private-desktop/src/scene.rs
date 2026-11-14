// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The SDS15 fixture scene: a private session with GTK 4 fixture windows
//! (`fixtures/scene_app.py`) that the capture building block tests capture.

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ah_desktop_guiassert::contract::Window;
use ah_desktop_guiassert::requests::WindowsQuery;
use ah_desktop_guiassert::{GuiAssert, GuiAssertConfig, TransportKind};

use crate::session::{PrivateSession, SESSION_BACKEND, headless_binding, private_dir};

/// The fixture app's source (see its header for the window kinds).
pub const SCENE_APP: &str = include_str!("../fixtures/scene_app.py");

/// The colour the fixture paints a secure field's background unless told
/// otherwise.
pub const DEFAULT_SECURE_COLOUR: &str = "#ff00ff";

/// One fixture window.
#[derive(Debug, Clone)]
pub struct SceneWindow<'a> {
    /// `notes`, `login`, `browser` or `canvas`.
    pub kind: &'a str,
    /// The application id, also its X11 `WM_CLASS` and AT-SPI name.
    pub app_id: &'a str,
    pub title: &'a str,
    pub marker: &'a str,
    /// The window's flat background colour (`#rrggbb`).
    pub colour: &'a str,
    /// More fixture arguments (`--reveal`, `--url U`, `--freeze-s N`,
    /// `--secure-colour C`).
    pub extra: Vec<String>,
}

/// A running private session with the fixture app written beside it.
#[derive(Debug)]
pub struct Scene {
    session: PrivateSession,
    binary: PathBuf,
    state_dir: PathBuf,
    home: PathBuf,
    app: PathBuf,
}

impl Scene {
    /// Start a 1280x800 private session for the scene under `work` (the
    /// harness's work directory), with `guiassert` from `AH_GUIASSERT_BIN`
    /// or `PATH`.
    pub fn start(work: &Path) -> Self {
        let binary = std::env::var_os("AH_GUIASSERT_BIN")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("guiassert"));
        let state_dir = private_dir(&work.join("state")).expect("the state directory");
        let home = private_dir(&work.join("fixture-home")).expect("the fixture home");
        let app = work.join("scene_app.py");
        std::fs::write(&app, SCENE_APP).expect("write the fixture app");
        let ga = headless_binding(&binary, &state_dir, 60_000);
        let session =
            PrivateSession::start(&ga, &format!("scene-{}", std::process::id()), (1280, 800))
                .expect("a private session");
        Self {
            session,
            binary,
            state_dir,
            home,
            app,
        }
    }

    /// The session's name (its GuiAssert id).
    pub fn session_name(&self) -> &str {
        self.session.name()
    }

    /// The `guiassert` program.
    pub fn binary(&self) -> &Path {
        &self.binary
    }

    /// GuiAssert's state directory for this session.
    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    /// The fixture home.
    pub fn home(&self) -> &Path {
        &self.home
    }

    /// A CLI configuration that reaches this session.
    pub fn config(&self) -> GuiAssertConfig {
        let mut config = GuiAssertConfig::new(&self.binary, TransportKind::Cli);
        config.state_dir = Some(self.state_dir.clone());
        config.timeout_ms = Some(60_000);
        config.with_child_env(SESSION_BACKEND.0, SESSION_BACKEND.1)
    }

    /// The binding bound to this session.
    pub fn ga(&self) -> GuiAssert {
        self.session.binding()
    }

    /// Launch a fixture window; returns the window and the app's pid.
    pub fn launch(&mut self, w: SceneWindow<'_>) -> (Window, i64) {
        let mut argv = vec![
            "python3".to_string(),
            self.app.display().to_string(),
            "--kind".into(),
            w.kind.into(),
            "--app-id".into(),
            w.app_id.into(),
            "--title".into(),
            w.title.into(),
            "--marker".into(),
            w.marker.into(),
            "--colour".into(),
            w.colour.into(),
        ];
        argv.extend(w.extra);
        let home = self.home.clone();
        let launched = self.session.launch(argv, Vec::new(), &home).expect("launch a fixture");
        let window = launched.window.expect("the fixture's window");
        (window, launched.app.pid)
    }

    /// Focus `window` and wait until GuiAssert reports it focused (and the
    /// app had a moment to repaint).
    pub fn focus(&self, window: &Window) {
        let ga = self.ga();
        ga.window_focus(&window.id).expect("focus");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let windows = ga.windows(&WindowsQuery::default()).expect("windows").windows;
            if windows.iter().any(|w| w.id == window.id && w.focused) {
                std::thread::sleep(Duration::from_millis(300));
                return;
            }
            assert!(Instant::now() < deadline, "{} never took focus", window.id);
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// Why the scene cannot run here (a tool missing from `PATH`), if it cannot.
pub fn missing_prerequisite() -> Option<String> {
    let on_path = |tool: &str| {
        std::env::var_os("PATH")
            .map(|paths| std::env::split_paths(&paths).any(|dir| dir.join(tool).is_file()))
            .unwrap_or(false)
    };
    for tool in ["guiassert", "Xvfb", "tesseract", "python3"] {
        if !on_path(tool) {
            return Some(format!("`{tool}` is not on PATH (enter the Nix dev shell)"));
        }
    }
    let gtk = std::process::Command::new("python3")
        .args([
            "-c",
            "import gi; gi.require_version('Gtk', '4.0'); from gi.repository import Gtk",
        ])
        .reliable_output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    (!gtk).then(|| "python3 has no GTK 4 bindings (enter the Nix dev shell)".to_string())
}
