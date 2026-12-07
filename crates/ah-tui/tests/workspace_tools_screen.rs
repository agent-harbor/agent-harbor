// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// GNU screen and tmux are POSIX programs.
#![cfg(unix)]

//! A workspace tool with `placement = split` under a real GNU screen opens in
//! the viewer's built-in split and leaves screen's regions as they were
//! (`specs/Clickable-Identifiers.md` § Split routine: an outer multiplexer's
//! `split_pane` is used only "under an outer multiplexer that can split", and
//! the anchor "is never split twice", which takes a targeted split; screen
//! can neither target nor focus a region, so for the routine it cannot
//! split). A `new-window` tool still opens in screen, as a window.
//!
//! - `a_split_tool_under_screen_opens_in_the_viewer_and_screen_is_not_split`
//!
//! Nothing is mocked: the production port (`SessionWorkspaceTools`) is given
//! the real `ah-mux` GNU screen backend for a screen session this test starts
//! under its own `SCREENDIR`, with a real display attached (screen keeps
//! regions per display), running in a private `tmux -L <unique>` server. The
//! regions are counted from screen's own `layout dump` (one `focus` line per
//! region). The test process takes the environment a viewer in the
//! session's first window has (`STY`, `WINDOW`). Only that screen session and
//! that tmux server are stopped afterwards. A missing `screen` or `tmux`
//! fails the test.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use ah_config_types::workspace_tools::WorkspaceToolsKeys;
use ah_domain_types::SplitMode;
use ah_process_output::ReliableOutput as _;
use ah_tui::workspace_tools::{
    SessionWorkspaceTools, ToolOpened, ToolOpening, ToolSession, ToolTarget, WorkspaceTool,
    WorkspaceTools as _,
};

/// A per-test log file; its path is in every failure message.
struct TestLog {
    file: std::fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("ah-tui-{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create the test log");
        Self { file, path }
    }

    fn record(&mut self, line: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", line.as_ref());
    }

    fn context(&self) -> String {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        format!("log: {} ({size} bytes)", self.path.display())
    }
}

fn require(program: &str) {
    let found = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).any(|dir| dir.join(program).is_file()))
        .unwrap_or(false);
    assert!(
        found,
        "`{program}` is not on PATH: run this test in the development shell, which provides it"
    );
}

fn output(command: &mut Command) -> Output {
    command.stdin(Stdio::null()).reliable_output().expect("run a command")
}

fn wait_for<T>(timeout: Duration, mut attempt: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(value) = attempt() {
            return Some(value);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn unique_name(prefix: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    format!("{prefix}{}-{nanos:x}", std::process::id())
}

/// A GNU screen session under a private `SCREENDIR`, with a display attached
/// from a private tmux server. Dropping it stops both.
struct ScreenHost {
    dir: tempfile::TempDir,
    sty: String,
    tmux_socket: String,
}

impl ScreenHost {
    fn start(log: &mut TestLog) -> Self {
        let dir = tempfile::Builder::new().prefix("sts").tempdir_in("/tmp").expect("tempdir");
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))
                .expect("chmod 700");
        }
        let name = unique_name("sts");
        let mut host = Self {
            dir,
            sty: String::new(),
            tmux_socket: unique_name("sts-display-"),
        };
        let started = output(host.screen().args(["-d", "-m", "-S", &name]));
        log.record(format!("screen -dmS: {started:?}"));
        assert!(
            started.status.success(),
            "screen did not start; {}",
            log.context()
        );
        host.sty = wait_for(Duration::from_secs(20), || {
            let listed = output(host.screen().arg("-ls"));
            String::from_utf8_lossy(&listed.stdout)
                .lines()
                .filter_map(|line| line.split_whitespace().next())
                .find(|full| full.ends_with(&format!(".{name}")))
                .map(str::to_string)
        })
        .unwrap_or_else(|| panic!("screen session {name} was never listed; {}", log.context()));
        // A display: screen keeps its regions per display, and lays out none
        // without one.
        let display = format!(
            "env SCREENDIR={} screen -r {}",
            host.dir.path().display(),
            host.sty
        );
        let attached = output(
            Command::new("tmux")
                .env_remove("TMUX")
                .args([
                    "-L",
                    &host.tmux_socket,
                    "-f",
                    "/dev/null",
                    "new-session",
                    "-d",
                ])
                .args(["-x", "200", "-y", "50", &display]),
        );
        log.record(format!("display tmux: {attached:?}"));
        assert!(
            attached.status.success(),
            "the display did not start; {}",
            log.context()
        );
        let regions = wait_for(Duration::from_secs(30), || host.regions());
        assert_eq!(
            regions,
            Some(1),
            "the display shows one region; {}",
            log.context()
        );
        host
    }

    fn screen(&self) -> Command {
        let mut command = Command::new("screen");
        command.env("SCREENDIR", self.dir.path()).env_remove("STY").env_remove("WINDOW");
        command
    }

    /// The attached display's regions: one `focus` line each in screen's
    /// `layout dump`. `None` until a dump is written (no display yet).
    fn regions(&self) -> Option<usize> {
        let dump = self.dir.path().join(format!("layout-{}", unique_name("")));
        let out = output(self.screen().args(["-S", &self.sty, "-X", "layout", "dump"]).arg(&dump));
        if !out.status.success() {
            return None;
        }
        let text = wait_for(Duration::from_secs(5), || {
            std::fs::read_to_string(&dump).ok()
        })?;
        let count = text.lines().filter(|line| line.trim() == "focus").count();
        (count > 0).then_some(count)
    }

    /// The session's window numbers. The format separates them with a
    /// space: this screen (5.0.1) prints `-Q windows` formats without
    /// expanding `\n` or `\t`.
    fn windows(&self) -> Vec<String> {
        let out = output(self.screen().args(["-S", &self.sty, "-Q", "windows", "%n "]));
        String::from_utf8_lossy(&out.stdout)
            .split_whitespace()
            .filter(|number| number.chars().all(|c| c.is_ascii_digit()))
            .map(str::to_string)
            .collect()
    }

    /// The environment of a viewer in the session's first window.
    fn enter_the_first_window(&self) {
        std::env::set_var("SCREEN_TEST_DIR", self.dir.path());
        std::env::set_var("STY", &self.sty);
        std::env::set_var("WINDOW", "0");
        std::env::remove_var("TMUX");
        std::env::remove_var("TMUX_PANE");
    }
}

impl Drop for ScreenHost {
    fn drop(&mut self) {
        if !self.sty.is_empty() {
            let _ = output(self.screen().args(["-S", &self.sty, "-X", "quit"]));
        }
        let _ = output(Command::new("tmux").args(["-L", &self.tmux_socket, "kill-server"]));
    }
}

fn port(placement: &str, workspace: &Path) -> SessionWorkspaceTools {
    let keys: WorkspaceToolsKeys = serde_json::from_value(serde_json::json!({
        "workspace-tools": { "terminal": "sleep 600", "placement": placement }
    }))
    .expect("keys");
    let mux = ah_mux::ScreenMultiplexer::new().expect("the screen backend");
    SessionWorkspaceTools::new(
        keys.resolve("/bin/sh"),
        ToolSession {
            session_id: "s-screen".to_string(),
            workspace: workspace.to_path_buf(),
            editor: "vi".to_string(),
            ah: PathBuf::from("ah"),
        },
        ToolTarget::Multiplexer(Box::new(mux)),
        SplitMode::Vertical,
    )
}

#[test]
fn a_split_tool_under_screen_opens_in_the_viewer_and_screen_is_not_split() {
    require("screen");
    require("tmux");
    let mut log = TestLog::new("workspace-tools-screen");
    let host = ScreenHost::start(&mut log);
    host.enter_the_first_window();
    let workspace = tempfile::tempdir().expect("workspace");
    let windows_before = host.windows();
    log.record(format!("windows before: {windows_before:?}"));

    let mut split = port("split", workspace.path());
    let opened = split.open(WorkspaceTool::Terminal, ToolOpening::OpenOrFocus);
    log.record(format!("split: {opened:?}"));
    let Ok(ToolOpened::InViewer(hosted)) = opened else {
        panic!(
            "the side split opens in the viewer: {opened:?}; {}",
            log.context()
        );
    };
    assert_eq!(
        hosted.split_mode,
        SplitMode::Vertical,
        "in the viewer's built-in side split, not full screen; {}",
        log.context()
    );
    // Whatever a split of screen would do has had time to show.
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(
        host.regions(),
        Some(1),
        "screen's regions are unchanged; {}",
        log.context()
    );
    assert_eq!(
        host.windows(),
        windows_before,
        "no screen window opened; {}",
        log.context()
    );

    // Vacuity guard: the backend is live and used, a window still opens in it.
    let mut window = port("new-window", workspace.path());
    let placed = window.open(WorkspaceTool::Terminal, ToolOpening::OpenOrFocus);
    log.record(format!("new-window: {placed:?}"));
    assert!(
        matches!(placed, Ok(ToolOpened::Placed)),
        "{placed:?}; {}",
        log.context()
    );
    let grew = wait_for(Duration::from_secs(20), || {
        (host.windows().len() > windows_before.len()).then_some(())
    });
    assert!(
        grew.is_some(),
        "the new-window tool opened a screen window; {}",
        log.context()
    );
    assert_eq!(
        host.regions(),
        Some(1),
        "still one region; {}",
        log.context()
    );
}
