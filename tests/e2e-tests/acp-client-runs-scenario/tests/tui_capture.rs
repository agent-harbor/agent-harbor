// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// A capture driven by scripts/capture-tui-stories.sh, not a CI test: its
// progress lines on stderr are what the script's log shows.
#![allow(clippy::disallowed_methods)]

//! The Storybook captures of the TUI's own views
//! (specs/WebUI-Testing-Architecture.md WTA-AREQ15;
//! scripts/capture-tui-stories.sh runs this once per recording, theme and key
//! script).
//!
//! The real `ah` replays a recording in its session viewer, in the Agent
//! Activity view, with the capture's theme and `--frozen`
//! (specs/ah-agent-record.md § `--viewer` with `--ui`, `--theme` and
//! `--frozen`), in a PTY of the script's size, the way the native-TUI runner
//! (`NativeTuiHarness`) runs the agents' TUIs: a `portable_pty` PTY whose
//! output feeds a `vt100` screen. Each step of the key script sends its keys
//! (cumulatively: a step starts from the previous step's screen), waits for
//! the screen to settle (no output for 300 ms after each key), checks the
//! step's `expect` against the screen's text, and keeps the screen as ANSI
//! (SGR colours and attributes only, no cursor motion) and as plain text.
//!
//! Inputs (environment): `TUI_CAPTURE_AHR` (the recording), `TUI_CAPTURE_THEME`
//! (a bundled theme name or a theme file), `TUI_CAPTURE_SCRIPT` (the key
//! script, JSON), `TUI_CAPTURE_OUT` (the capture, JSON), `AH` (the `ah`
//! binary; default `ah` on PATH).
//!
//! Key script: `{"size":{"cols":120,"rows":36},"steps":[{"name":"rest",
//! "keys":[],"expect":"<regex>"}]}`. Key names: `Enter`, `Escape`, `Space`,
//! `Tab`, `BackTab`, `Up`, `Down`, `Left`, `Right`, `Home`, `End`, `PageUp`,
//! `PageDown`, `F1`-`F12`, `C-<char>`, `A-<char>`, `text:<literal>`.
//!
//! Capture: `{"theme","ui","cols","rows","ah","script","steps":[{"name",
//! "keys","ansi","text"}]}`, where `script` is the SHA-256 of the script file
//! and `ah` is `ah --version`'s first line.

use anyhow::{Context, Result, bail};
use portable_pty::{CommandBuilder, PtySize};
use serde::{Deserialize, Serialize};
use sha2::Digest;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// No output for this long after a key: the screen has settled.
const SETTLE: Duration = Duration::from_millis(300);
/// The longest a key's output may keep changing the screen.
const SETTLE_LIMIT: Duration = Duration::from_secs(30);
/// The longest the viewer may take to draw its first screen: a fresh `ah`
/// home is migrated first, which takes a while on a loaded host.
const START_LIMIT: Duration = Duration::from_secs(180);
/// How long a key may take to change the screen at all.
const KEY_WAIT: Duration = Duration::from_secs(3);

#[derive(Debug, Deserialize)]
struct KeyScript {
    #[serde(default)]
    size: Option<ScriptSize>,
    steps: Vec<ScriptStep>,
}

#[derive(Debug, Deserialize, Clone, Copy)]
struct ScriptSize {
    cols: u16,
    rows: u16,
}

#[derive(Debug, Deserialize)]
struct ScriptStep {
    name: String,
    #[serde(default)]
    keys: Vec<String>,
    #[serde(default)]
    expect: Option<String>,
}

#[derive(Debug, Serialize)]
struct Capture {
    theme: String,
    ui: String,
    cols: u16,
    rows: u16,
    ah: String,
    script: String,
    steps: Vec<CapturedStep>,
}

#[derive(Debug, Serialize)]
struct CapturedStep {
    name: String,
    keys: Vec<String>,
    ansi: String,
    text: String,
}

/// The bytes a terminal sends for the key `name` (see the module docs).
fn key_bytes(name: &str) -> Result<Vec<u8>> {
    if let Some(text) = name.strip_prefix("text:") {
        return Ok(text.as_bytes().to_vec());
    }
    if let Some(rest) = name.strip_prefix("C-") {
        let mut chars = rest.chars();
        let (Some(c), None) = (chars.next(), chars.next()) else {
            bail!("key {name:?}: C- takes one character");
        };
        let byte = match c.to_ascii_lowercase() {
            c @ 'a'..='z' => c as u8 - b'a' + 1,
            '@' | ' ' => 0,
            '[' => 0x1b,
            '\\' => 0x1c,
            ']' => 0x1d,
            '^' => 0x1e,
            '_' => 0x1f,
            other => bail!("key {name:?}: no control code for {other:?}"),
        };
        return Ok(vec![byte]);
    }
    if let Some(rest) = name.strip_prefix("A-") {
        let mut chars = rest.chars();
        let (Some(c), None) = (chars.next(), chars.next()) else {
            bail!("key {name:?}: A- takes one character");
        };
        let mut bytes = vec![0x1b];
        bytes.extend_from_slice(c.to_string().as_bytes());
        return Ok(bytes);
    }
    let sequence: &[u8] = match name {
        "Enter" => b"\r",
        "Escape" => b"\x1b",
        "Space" => b" ",
        "Tab" => b"\t",
        "BackTab" => b"\x1b[Z",
        "Up" => b"\x1b[A",
        "Down" => b"\x1b[B",
        "Right" => b"\x1b[C",
        "Left" => b"\x1b[D",
        "Home" => b"\x1b[H",
        "End" => b"\x1b[F",
        "PageUp" => b"\x1b[5~",
        "PageDown" => b"\x1b[6~",
        "F1" => b"\x1bOP",
        "F2" => b"\x1bOQ",
        "F3" => b"\x1bOR",
        "F4" => b"\x1bOS",
        "F5" => b"\x1b[15~",
        "F6" => b"\x1b[17~",
        "F7" => b"\x1b[18~",
        "F8" => b"\x1b[19~",
        "F9" => b"\x1b[20~",
        "F10" => b"\x1b[21~",
        "F11" => b"\x1b[23~",
        "F12" => b"\x1b[24~",
        other => bail!("unknown key {other:?} (see tests/tui_capture.rs for the key names)"),
    };
    Ok(sequence.to_vec())
}

/// The SGR parameters of a colour, foreground (`base` 30) or background (40).
fn color_params(color: vt100::Color, base: u8, out: &mut Vec<String>) {
    match color {
        vt100::Color::Default => {}
        vt100::Color::Idx(i) if i < 8 => out.push((base + i).to_string()),
        vt100::Color::Idx(i) if i < 16 => out.push((base + 60 + i - 8).to_string()),
        vt100::Color::Idx(i) => out.push(format!("{};5;{i}", base + 8)),
        vt100::Color::Rgb(r, g, b) => out.push(format!("{};2;{r};{g};{b}", base + 8)),
    }
}

/// A cell's attributes, as the SGR sequence that sets them from defaults.
#[derive(Clone, PartialEq)]
struct Attrs {
    fg: vt100::Color,
    bg: vt100::Color,
    bold: bool,
    dim: bool,
    italic: bool,
    underline: bool,
    inverse: bool,
}

impl Attrs {
    const DEFAULT: Attrs = Attrs {
        fg: vt100::Color::Default,
        bg: vt100::Color::Default,
        bold: false,
        dim: false,
        italic: false,
        underline: false,
        inverse: false,
    };

    fn of(cell: &vt100::Cell) -> Self {
        Attrs {
            fg: cell.fgcolor(),
            bg: cell.bgcolor(),
            bold: cell.bold(),
            dim: cell.dim(),
            italic: cell.italic(),
            underline: cell.underline(),
            inverse: cell.inverse(),
        }
    }

    fn sgr(&self) -> String {
        let mut params = vec!["0".to_string()];
        for (on, code) in [
            (self.bold, "1"),
            (self.dim, "2"),
            (self.italic, "3"),
            (self.underline, "4"),
            (self.inverse, "7"),
        ] {
            if on {
                params.push(code.to_string());
            }
        }
        color_params(self.fg, 30, &mut params);
        color_params(self.bg, 40, &mut params);
        format!("\x1b[{}m", params.join(";"))
    }
}

/// The screen as ANSI text and as plain text: one row per line, rows joined
/// by `\n`; the ANSI rows carry SGR sequences only (each change of attributes
/// sets them all from defaults) and end in a reset when they set any.
fn serialize_screen(screen: &vt100::Screen) -> (String, String) {
    let (rows, cols) = screen.size();
    let mut ansi_rows = Vec::with_capacity(rows as usize);
    let mut text_rows = Vec::with_capacity(rows as usize);
    for row in 0..rows {
        let mut ansi = String::new();
        let mut text = String::new();
        let mut current = Attrs::DEFAULT;
        for col in 0..cols {
            let Some(cell) = screen.cell(row, col) else {
                continue;
            };
            if cell.is_wide_continuation() {
                continue;
            }
            let attrs = Attrs::of(cell);
            if attrs != current {
                ansi.push_str(&attrs.sgr());
                current = attrs;
            }
            let contents = cell.contents();
            let shown = if contents.is_empty() { " " } else { contents };
            ansi.push_str(shown);
            text.push_str(shown);
        }
        if current != Attrs::DEFAULT {
            ansi.push_str("\x1b[0m");
        }
        ansi_rows.push(ansi);
        text_rows.push(text.trim_end().to_string());
    }
    (ansi_rows.join("\n"), text_rows.join("\n"))
}

/// The viewer under capture: `ah` in a PTY, its output on a vt100 screen.
struct Viewer {
    parser: vt100::Parser,
    output: mpsc::Receiver<Vec<u8>>,
    writer: Box<dyn Write + Send>,
    child: Box<dyn portable_pty::Child + Send + Sync>,
    _master: Box<dyn portable_pty::MasterPty + Send>,
}

impl Viewer {
    fn spawn(ah: &str, args: &[String], cols: u16, rows: u16, scratch: &Path) -> Result<Self> {
        let pty = portable_pty::native_pty_system()
            .openpty(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .context("open a PTY")?;
        let mut command = CommandBuilder::new(ah);
        command.args(args);
        command.cwd(scratch);
        // A terminal like the ones the stories draw in, and none of the
        // user's settings: the capture is the theme's and the script's alone.
        command.env("TERM", "xterm-256color");
        command.env("COLORTERM", "truecolor");
        command.env_remove("COLORFGBG");
        // Times of day read the same wherever the capture runs.
        command.env("TZ", "UTC");
        for (name, dir) in [
            ("AH_HOME", "ah-home"),
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_DATA_HOME", "data"),
            ("XDG_STATE_HOME", "state"),
            ("XDG_CACHE_HOME", "cache"),
        ] {
            let path = scratch.join(dir);
            std::fs::create_dir_all(&path)?;
            command.env(name, path);
        }
        for name in [
            "TMUX",
            "TMUX_PANE",
            "STY",
            "ZELLIJ",
            "ZELLIJ_SESSION_NAME",
            "KITTY_WINDOW_ID",
        ] {
            command.env_remove(name);
        }
        let child = pty.slave.spawn_command(command).with_context(|| format!("start {ah}"))?;
        drop(pty.slave);
        let mut reader = pty.master.try_clone_reader().context("PTY reader")?;
        let writer = pty.master.take_writer().context("PTY writer")?;
        let (tx, output) = mpsc::channel();
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if tx.send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        Ok(Viewer {
            parser: vt100::Parser::new(rows, cols, 0),
            output,
            writer,
            child,
            _master: pty.master,
        })
    }

    /// Feed output to the screen until it settles: once the screen has
    /// changed, no output for [`SETTLE`]. On start (`first_screen`) the
    /// change waited for is the first screen with any text, which may take
    /// up to [`START_LIMIT`]; after a key, any output within [`KEY_WAIT`]
    /// (a key that changes nothing settles then). Answers the
    /// cursor-position query a TUI may ask on start.
    fn settle(&mut self, first_screen: bool) -> Result<()> {
        let started = Instant::now();
        let mut changed: Option<Instant> = None;
        loop {
            match self.output.recv_timeout(SETTLE) {
                Ok(bytes) => {
                    self.parser.process(&bytes);
                    if bytes.windows(4).any(|w| w == b"\x1b[6n") {
                        let (row, col) = self.parser.screen().cursor_position();
                        write!(self.writer, "\x1b[{};{}R", row + 1, col + 1)?;
                        self.writer.flush()?;
                    }
                    if changed.is_none()
                        && (!first_screen || !self.parser.screen().contents().trim().is_empty())
                    {
                        changed = Some(Instant::now());
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) if changed.is_some() => return Ok(()),
                Err(mpsc::RecvTimeoutError::Timeout)
                    if !first_screen && started.elapsed() > KEY_WAIT =>
                {
                    return Ok(());
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    bail!(
                        "the viewer exited ({:?}); its last screen:\n{}",
                        self.child.try_wait().ok().flatten(),
                        self.parser.screen().contents()
                    );
                }
            }
            match changed {
                None if first_screen && started.elapsed() > START_LIMIT => {
                    bail!("the viewer drew nothing within {START_LIMIT:?}");
                }
                Some(first) if first.elapsed() > SETTLE_LIMIT => {
                    bail!(
                        "the screen kept changing for {SETTLE_LIMIT:?} (an animation?):\n{}",
                        self.parser.screen().contents()
                    );
                }
                _ => {}
            }
        }
    }

    fn send(&mut self, bytes: &[u8]) -> Result<()> {
        self.writer.write_all(bytes)?;
        self.writer.flush()?;
        Ok(())
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn env(name: &str) -> Result<String> {
    std::env::var(name).with_context(|| format!("{name} is not set (see the module docs)"))
}

/// Run the capture: every step of `script_path` against `ahr` in `theme`.
fn capture(ah: &str, ahr: &Path, theme: &str, script_path: &Path) -> Result<Capture> {
    let script_bytes =
        std::fs::read(script_path).with_context(|| format!("read {}", script_path.display()))?;
    let script: KeyScript = serde_json::from_slice(&script_bytes)
        .with_context(|| format!("parse {}", script_path.display()))?;
    anyhow::ensure!(!script.steps.is_empty(), "the key script has no steps");
    let ScriptSize { cols, rows } = script.size.unwrap_or(ScriptSize {
        cols: 120,
        rows: 36,
    });
    // Every key and pattern is checked before anything runs.
    let mut steps = Vec::new();
    for step in &script.steps {
        let keys = step.keys.iter().map(|key| key_bytes(key)).collect::<Result<Vec<_>>>()?;
        let expect =
            step.expect.as_deref().map(regex::Regex::new).transpose().with_context(|| {
                format!("step {:?}: expect is not a regular expression", step.name)
            })?;
        steps.push((step, keys, expect));
    }

    let version = std::process::Command::new(ah)
        .arg("--version")
        .output()
        .with_context(|| format!("run {ah} --version"))?;
    let ah_version = String::from_utf8_lossy(&version.stdout)
        .lines()
        .next()
        .unwrap_or("")
        .to_string();

    let scratch = tempfile::tempdir().context("scratch directory")?;
    let args: Vec<String> = [
        "agent", "replay", "--viewer", "--ui", "activity", "--frozen", "--theme", theme,
    ]
    .iter()
    .map(|arg| arg.to_string())
    .chain([ahr.display().to_string()])
    .collect();
    let mut viewer = Viewer::spawn(ah, &args, cols, rows, scratch.path())?;
    viewer.settle(true).context("the viewer's first screen")?;

    let mut captured = Vec::new();
    for (step, keys, expect) in steps {
        eprintln!("tui-capture: step {} ({} keys)", step.name, keys.len());
        for bytes in &keys {
            viewer.send(bytes)?;
            viewer.settle(false).with_context(|| format!("step {:?}", step.name))?;
        }
        let (ansi, text) = serialize_screen(viewer.parser.screen());
        if let Some(expect) = expect {
            if !expect.is_match(&text) {
                bail!(
                    "step {:?}: the screen does not match {:?}; the screen:\n{text}",
                    step.name,
                    expect.as_str()
                );
            }
        }
        captured.push(CapturedStep {
            name: step.name.clone(),
            keys: step.keys.clone(),
            ansi,
            text,
        });
    }
    drop(viewer);

    Ok(Capture {
        theme: theme.to_string(),
        ui: "activity".to_string(),
        cols,
        rows,
        ah: ah_version,
        script: format!("{:x}", sha2::Sha256::digest(&script_bytes)),
        steps: captured,
    })
}

#[test]
#[ignore = "run by scripts/capture-tui-stories.sh with TUI_CAPTURE_* set"]
fn capture_tui_story() -> Result<()> {
    let ahr = PathBuf::from(env("TUI_CAPTURE_AHR")?);
    let theme = env("TUI_CAPTURE_THEME")?;
    let script = PathBuf::from(env("TUI_CAPTURE_SCRIPT")?);
    let out = PathBuf::from(env("TUI_CAPTURE_OUT")?);
    let ah = std::env::var("AH").unwrap_or_else(|_| "ah".to_string());
    anyhow::ensure!(ahr.is_file(), "no recording at {}", ahr.display());
    let capture = capture(&ah, &ahr, &theme, &script)?;
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = out.with_extension("json.partial");
    std::fs::write(&tmp, serde_json::to_vec_pretty(&capture)?)?;
    std::fs::rename(&tmp, &out)?;
    eprintln!("tui-capture: wrote {}", out.display());
    Ok(())
}

/// Every key name of the interface sends its terminal sequence, and an
/// unknown one is refused before anything runs.
#[test]
fn key_names_map_to_terminal_bytes() {
    assert_eq!(key_bytes("Enter").unwrap(), b"\r");
    assert_eq!(key_bytes("Escape").unwrap(), b"\x1b");
    assert_eq!(key_bytes("Down").unwrap(), b"\x1b[B");
    assert_eq!(key_bytes("BackTab").unwrap(), b"\x1b[Z");
    assert_eq!(key_bytes("F4").unwrap(), b"\x1bOS");
    assert_eq!(key_bytes("F12").unwrap(), b"\x1b[24~");
    assert_eq!(key_bytes("C-c").unwrap(), [3]);
    assert_eq!(key_bytes("A-x").unwrap(), b"\x1bx");
    assert_eq!(key_bytes("text:hello").unwrap(), b"hello");
    for name in [
        "Space", "Tab", "Up", "Left", "Right", "Home", "End", "PageUp", "PageDown", "F1", "F5",
        "F9", "F10", "F11",
    ] {
        assert!(key_bytes(name).is_ok(), "{name}");
    }
    assert!(key_bytes("Return").is_err());
    assert!(key_bytes("C-ab").is_err());
}

/// The ANSI form of a screen carries its colours and attributes as SGR
/// sequences and no cursor motion, one row per line; the text form is the
/// same characters without them.
#[test]
fn screens_serialize_as_sgr_rows() {
    let mut parser = vt100::Parser::new(3, 10, 0);
    parser
        .process(b"\x1b[1;31mred\x1b[0m ok\r\n\x1b[2;44mdim\x1b[0m\r\n\x1b[38;2;1;2;3mrgb\x1b[0m");
    let (ansi, text) = serialize_screen(parser.screen());
    assert_eq!(text, "red ok\ndim\nrgb");
    let rows: Vec<&str> = ansi.split('\n').collect();
    assert_eq!(rows.len(), 3);
    assert!(
        rows[0].starts_with("\x1b[0;1;31mred\x1b[0m ok"),
        "{:?}",
        rows[0]
    );
    assert!(
        rows[1].starts_with("\x1b[0;2;44mdim\x1b[0m"),
        "{:?}",
        rows[1]
    );
    assert!(
        rows[2].starts_with("\x1b[0;38;2;1;2;3mrgb\x1b[0m"),
        "{:?}",
        rows[2]
    );
    let without_sgr = regex::Regex::new("\x1b\\[[0-9;]*m").unwrap().replace_all(&ansi, "");
    assert!(
        !without_sgr.contains('\x1b'),
        "only SGR sequences: {ansi:?}"
    );
    assert_eq!(
        without_sgr.split('\n').map(str::trim_end).collect::<Vec<_>>().join("\n"),
        text
    );
}
