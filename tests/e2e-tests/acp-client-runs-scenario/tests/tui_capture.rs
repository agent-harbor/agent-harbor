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
//! (a bundled theme name or a theme file), `TUI_CAPTURE_CARD_STYLE` (`bands`,
//! the default, or `outlined`), `TUI_CAPTURE_SCRIPT` (the key
//! script, JSON), `TUI_CAPTURE_OUT` (the capture, JSON), `AH` (the `ah`
//! binary; default `ah` on PATH).
//!
//! Key script: `{"size":{"cols":120,"rows":36},"steps":[{"name":"rest",
//! "keys":[],"keysFor":{"<scenario>":[…]},"expect":"<regex>",
//! "expectFor":{"<scenario>":"<regex>"}}]}`, where `keysFor` and `expectFor`
//! override `keys` and `expect` for the recording whose directory is named
//! `<scenario>`. Key names: `Enter`, `Escape`, `Space`,
//! `Tab`, `BackTab`, `Up`, `Down`, `Left`, `Right`, `Home`, `End`, `PageUp`,
//! `PageDown`, `F1`-`F12`, `C-<char>`, `A-<char>`, `text:<literal>`.
//!
//! Capture: `{"theme","cardStyle","ui","cols","rows","ah","script","steps":[{"name",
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
/// How long a step's expected text may take to appear after its keys.
const EXPECT_WAIT: Duration = Duration::from_secs(20);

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
    /// The keys for one recording instead of `keys`, by its scenario (the
    /// recording's directory name): a step that must reach a card of a kind
    /// takes a different path through each recording.
    #[serde(default, rename = "keysFor")]
    keys_for: std::collections::BTreeMap<String, Vec<String>>,
    #[serde(default)]
    expect: Option<String>,
    /// The pattern for one recording instead of `expect`, by its scenario.
    #[serde(default, rename = "expectFor")]
    expect_for: std::collections::BTreeMap<String, String>,
}

#[derive(Debug, Serialize)]
struct Capture {
    theme: String,
    /// The card style (`bands` or `outlined`, AAT-AREQ3).
    #[serde(rename = "cardStyle")]
    card_style: String,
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
fn capture(
    ah: &str,
    ahr: &Path,
    theme: &str,
    card_style: &str,
    script_path: &Path,
) -> Result<Capture> {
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
    let scenario = ahr
        .parent()
        .and_then(|dir| dir.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut steps = Vec::new();
    for step in &script.steps {
        let names = step.keys_for.get(&scenario).unwrap_or(&step.keys).clone();
        let keys = names.iter().map(|key| key_bytes(key)).collect::<Result<Vec<_>>>()?;
        let expect = step
            .expect_for
            .get(&scenario)
            .or(step.expect.as_ref())
            .map(|pattern| regex::Regex::new(pattern))
            .transpose()
            .with_context(|| format!("step {:?}: expect is not a regular expression", step.name))?;
        steps.push((step, names, keys, expect));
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
        "agent",
        "replay",
        "--viewer",
        "--ui",
        "activity",
        "--frozen",
        "--theme",
        theme,
        "--card-style",
        card_style,
    ]
    .iter()
    .map(|arg| arg.to_string())
    .chain([ahr.display().to_string()])
    .collect();
    let mut viewer = Viewer::spawn(ah, &args, cols, rows, scratch.path())?;
    viewer.settle(true).context("the viewer's first screen")?;

    let mut captured = Vec::new();
    for (step, names, keys, expect) in steps {
        eprintln!("tui-capture: step {} ({} keys)", step.name, keys.len());
        for bytes in &keys {
            viewer.send(bytes)?;
            viewer.settle(false).with_context(|| format!("step {:?}", step.name))?;
        }
        let (mut ansi, mut text) = serialize_screen(viewer.parser.screen());
        // A step's screen may take longer than a key's wait to redraw (a
        // whole timeline laid out again on a loaded host): its expected text
        // is awaited a while before the step fails.
        if let Some(expect) = &expect {
            let deadline = Instant::now() + EXPECT_WAIT;
            while !expect.is_match(&text) && Instant::now() < deadline {
                viewer.settle(false).with_context(|| format!("step {:?}", step.name))?;
                (ansi, text) = serialize_screen(viewer.parser.screen());
            }
        }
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
            keys: names,
            ansi,
            text,
        });
    }
    drop(viewer);

    Ok(Capture {
        theme: theme.to_string(),
        card_style: card_style.to_string(),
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
    let card_style =
        std::env::var("TUI_CAPTURE_CARD_STYLE").unwrap_or_else(|_| "bands".to_string());
    let capture = capture(&ah, &ahr, &theme, &card_style, &script)?;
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

// ---------------------------------------------------------------------------
// Information parity with the native client
// (specs/Agent-Activity-TUI-PRD.md AAT-AREQ4)
// ---------------------------------------------------------------------------

/// A fact the session's events state, with the kind of event that states it
/// and whether the native client's screen and our Agent Activity view show
/// it.
#[derive(Debug, Serialize)]
struct Fact {
    /// The session event's `type`.
    event: String,
    kind: &'static str,
    text: String,
    native: bool,
    ours: bool,
    /// Why our view leaves it out, when it is a listed omission.
    #[serde(skip_serializing_if = "Option::is_none")]
    omitted: Option<&'static str>,
    /// Why neither screen shows it, when the native client hides it and
    /// so do we (a harness turn, AAT-AREQ5).
    #[serde(skip_serializing_if = "Option::is_none")]
    hidden_by_both: Option<&'static str>,
}

/// One kind of session event in the recording: how many there are, whether
/// the native client draws it, and the facts it yields.
#[derive(Debug, Serialize)]
struct KindCoverage {
    event: String,
    events: usize,
    drawn_by_native: bool,
    /// Why the native client draws no text of its own for this kind.
    #[serde(skip_serializing_if = "Option::is_none")]
    not_drawn: Option<&'static str>,
    facts: usize,
    facts_native: usize,
    facts_ours: usize,
}

#[derive(Debug, Serialize)]
struct ParityReport {
    scenario: String,
    facts_total: usize,
    facts_native: usize,
    facts_ours: usize,
    listed_omissions: usize,
    unlisted_omissions: usize,
    /// Every kind of session event the recording holds (AAT-AREQ4 coverage).
    kinds: Vec<KindCoverage>,
    /// What the coverage check found wrong: a kind neither read for facts
    /// nor listed as not drawn, or a drawn kind that yields no fact.
    coverage_problems: Vec<String>,
    /// The facts both screens leave out: the harness's own turns, which the
    /// native client hides and so do we (AAT-AREQ5).
    hidden_by_both: usize,
    facts: Vec<Fact>,
    /// The reverse direction: the native client's lines in our view.
    #[serde(skip_serializing_if = "Option::is_none")]
    native_lines: Option<NativeCoverage>,
}

/// What we deliberately leave out of the Activity view although the native
/// client shows it, by fact kind and a pattern of the fact's text, with the
/// reason (the same list is in the PRD's AAT-AREQ4). Any other fact the
/// native screen shows and ours does not fails the proof.
const OMISSIONS: &[(&str, &str, &str)] = &[];

/// The session event kinds `event_facts` reads facts from: what a native
/// client draws as text of its own.
const DRAWN_KINDS: &[&str] = &[
    "user_input",
    "thought",
    "agent_message",
    "tool_use",
    "tool_result",
    "file_edit",
    "file_read",
    "file_write",
    "diff",
    "plan",
    "agent_question",
    "error",
    "sub_agent",
];

/// The session event kinds no native client draws as text of its own, with
/// why (the same list is in the PRD's AAT-AREQ4). A kind in neither list
/// fails the proof until it is classified.
const NOT_DRAWN_KINDS: &[(&str, &str)] = &[
    (
        "log",
        "the recorder's and importer's diagnostics and the importer's raw transcript records; their content reaches the screen through the typed events",
    ),
    ("llm_request", "the LLM proxy's capture of a request"),
    ("llm_usage", "the LLM proxy's token accounting"),
    (
        "llm_traffic",
        "the LLM proxy's captured request and response bodies",
    ),
    (
        "orchestration",
        "Agent Harbor's own session metadata (agent, model, monitoring profile)",
    ),
    (
        "session_activity_observation",
        "Agent Harbor's activity heartbeat for the idle detector",
    ),
    ("session_resumed", "Agent Harbor's lifecycle record"),
    ("session_awaiting_input", "Agent Harbor's lifecycle record"),
    (
        "session_awaiting_input_kind",
        "Agent Harbor's lifecycle record",
    ),
    (
        "agent_session_report",
        "the agent's native session id, reported to Agent Harbor",
    ),
];

/// The words of `text`, lowercased, joined without separators: the form two
/// screens are compared in, so wrapping, indentation, box drawing and
/// truncation marks do not decide a match.
fn normalized(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// How a fact is looked up on a screen.
enum FactKey {
    /// The first 40 characters of its normalised text, looked up in the
    /// normalised screen (screens wrap and cut long text).
    Words(String),
    /// A short fact (4 to 7 normalised characters, such as a file name),
    /// looked up as a whole token in the raw screen, so it does not match
    /// inside a longer word.
    Token(regex::Regex),
}

impl FactKey {
    fn id(&self) -> String {
        match self {
            Self::Words(words) => words.clone(),
            Self::Token(re) => re.as_str().to_lowercase(),
        }
    }

    fn found_in(&self, raw: &str, normalized: &str) -> bool {
        match self {
            Self::Words(words) => normalized.contains(words.as_str()),
            Self::Token(re) => re.is_match(raw),
        }
    }
}

/// The key a fact is looked up by, or `None` when it is too short to tell
/// apart from incidental text (under 4 normalised characters).
fn fact_key(text: &str) -> Option<FactKey> {
    let norm = normalized(text);
    let len = norm.chars().count();
    if len >= 8 {
        return Some(FactKey::Words(norm.chars().take(40).collect()));
    }
    if len < 4 {
        return None;
    }
    let token = regex::escape(text.trim());
    regex::Regex::new(&format!(
        r"(?i)(?:^|[^\p{{L}}\p{{N}}_]){token}(?:$|[^\p{{L}}\p{{N}}_])"
    ))
    .ok()
    .map(FactKey::Token)
}

/// The first line of a tool's output that says something, skipping the
/// framing an agent adds around a command's output.
fn first_output_line(output: &str) -> Option<String> {
    const FRAMING: &[&str] = &[
        "chunk id:",
        "wall time:",
        "process exited with code",
        "original token count:",
        "output:",
        "protocol tool result accepted",
    ];
    output
        .lines()
        .map(str::trim)
        .find(|line| {
            !line.is_empty() && !FRAMING.iter().any(|f| line.to_lowercase().starts_with(f))
        })
        .map(str::to_string)
}

/// A path as a native client shows it at the least: its file name.
fn shown_path(path: &str) -> String {
    if path.contains('/') && !path.contains(' ') {
        path.trim_end_matches('/').rsplit('/').next().unwrap_or(path).to_string()
    } else {
        path.to_string()
    }
}

/// The facts one session event states, by fact kind: what was asked, said,
/// run (a tool's primary argument), what came of it, what was read, edited
/// or written, the plan, an error, and what was asked of the user. A
/// sub-agent's event states its inner event's facts.
fn payload_facts(value: &serde_json::Value, facts: &mut Vec<(&'static str, String)>) {
    use serde_json::Value;
    let text = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .filter(|t| !t.trim().is_empty())
            .map(str::to_string)
    };
    match value.get("type").and_then(Value::as_str) {
        Some("user_input") => facts.extend(text("content").map(|t| ("prompt", t))),
        // (A thought's `reasoning` names where it came from, such as
        // `session-file:thinking`, not words the agent said.)
        Some("thought") => facts.extend(text("thought").map(|t| ("message", t))),
        Some("agent_message") => facts.extend(text("content").map(|t| ("message", t))),
        Some("tool_use") => {
            let args = value.get("tool_args");
            const PRIMARY: &[&str] = &[
                "command",
                "cmd",
                "pattern",
                "url",
                "query",
                "file_path",
                "path",
                "description",
                "prompt",
            ];
            let arg = |key: &str| {
                args.and_then(|a| a.get(key))
                    .and_then(Value::as_str)
                    .filter(|v| !v.trim().is_empty())
            };
            // The primary argument, else the first text argument there is.
            let primary = PRIMARY.iter().find_map(|key| arg(key)).or_else(|| {
                args.and_then(Value::as_object).and_then(|a| {
                    a.values().find_map(|v| v.as_str().filter(|v| !v.trim().is_empty()))
                })
            });
            match primary {
                Some(primary) => facts.push(("tool", shown_path(primary))),
                None => facts.extend(text("tool_name").map(|t| ("tool", t))),
            }
        }
        Some("tool_result") => facts.extend(
            text("tool_output").and_then(|o| first_output_line(&o)).map(|l| ("outcome", l)),
        ),
        Some("file_edit") => {
            facts.extend(text("file_path").map(|t| ("edit", shown_path(&t))));
            facts.extend(text("description").map(|t| ("edit", t)));
        }
        Some("file_read") => facts.extend(text("file_path").map(|t| ("read", shown_path(&t)))),
        Some("file_write") => facts.extend(text("file_path").map(|t| ("write", shown_path(&t)))),
        Some("diff") => {
            facts.extend(text("path").map(|t| ("edit", shown_path(&t))));
            let added = ["newText", "newTextHead", "new_text"]
                .iter()
                .find_map(|key| text(key))
                .and_then(|t| first_output_line(&t));
            facts.extend(added.map(|l| ("diff", l)));
        }
        Some("plan") => {
            for entry in value.get("entries").and_then(Value::as_array).into_iter().flatten() {
                if let Some(content) = entry.get("content").and_then(Value::as_str) {
                    facts.push(("plan", content.to_string()));
                }
            }
        }
        Some("error") => facts.extend(text("message").map(|t| ("error", t))),
        Some("agent_question") => {
            facts.extend(text("prompt").map(|t| ("question", t)));
            // The options are an array, or (on the wire) its JSON text.
            let options = match value.get("options") {
                Some(Value::String(json)) => serde_json::from_str(json).ok(),
                other => other.cloned(),
            };
            for option in options.as_ref().and_then(Value::as_array).into_iter().flatten() {
                if let Some(label) = option.get("label").and_then(Value::as_str) {
                    facts.push(("option", label.to_string()));
                }
            }
        }
        Some("sub_agent") => {
            let inner = match value.get("event").or_else(|| value.get("innerEvent")) {
                Some(Value::String(json)) => serde_json::from_str(json).ok(),
                other => other.cloned(),
            };
            if let Some(inner) = inner {
                payload_facts(&inner, facts);
            }
        }
        _ => {}
    }
}

/// Every session event of the recording as `(its type, the facts it
/// states)`, in order. An event whose payload is not a JSON object with a
/// `type` counts as `unparsed`.
fn event_facts(events: &[ah_recorder::AhrEvent]) -> Vec<(String, Vec<(&'static str, String)>)> {
    let mut out = Vec::new();
    for event in events {
        let ah_recorder::AhrEvent::AgentEvent { payload, .. } = event else {
            continue;
        };
        let value = serde_json::from_slice::<serde_json::Value>(payload).ok();
        let kind = value
            .as_ref()
            .and_then(|v| v.get("type"))
            .and_then(|t| t.as_str())
            .unwrap_or("unparsed")
            .to_string();
        let mut facts = Vec::new();
        if let Some(value) = &value {
            payload_facts(value, &mut facts);
        }
        out.push((kind, facts));
    }
    out
}

/// What the native client left on its screen: every line the replayed
/// terminal holds, scrollback and screen, as text.
fn native_text(replay: &ah_recorder::ReplayResult) -> String {
    let state = ah_recorder::terminal_state_at(replay, None).state;
    let mut out = Vec::new();
    ah_tui::replay::write_final_state(&state, true, &mut out).expect("write to a Vec");
    String::from_utf8_lossy(&out).into_owned()
}

/// Our Agent Activity view of the recording, the whole timeline with every
/// card open at the Everything style, drawn by the view the viewer runs
/// into one tall screen, as text.
fn our_text(replay: &ah_recorder::ReplayResult) -> Result<String> {
    use ah_tui::switchable::{ActiveUi, SwitchableSession};
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let (cols, rows) = (300u16, 12_000u16);
    let theme = ah_tui::theme::Theme::default();
    let (native, _) = ah_tui::replay::replay_view_model(replay);
    let config = ah_tui::viewer::ViewerConfig {
        terminal_cols: cols,
        terminal_rows: rows,
        scrollback: 1000,
        is_replay_mode: true,
    };
    let activity = ah_tui::agent_session_loop::build_agent_activity_view_model(
        &config,
        ah_tui::settings::Settings::default(),
        None,
        theme.clone(),
    );
    let minimal = ah_tui::terminal::TerminalConfig::minimal();
    let mut session = SwitchableSession::new(
        ActiveUi::Activity,
        native,
        activity,
        minimal.clone(),
        minimal,
        ah_tui::settings::Settings::default(),
        theme,
        true,
    );
    ah_tui::agent_session_loop::apply_recorded_replay(
        &mut session,
        ah_tui::replay::recorded_replay(&replay.events, true),
    );
    let activity = session.activity_mut();
    activity.set_show_task_entry(false);
    activity.set_verbosity(u8::MAX);
    activity.open_all_cards();
    // From the first card down.
    activity.handle_key_with_minor_modes(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(cols, rows))
        .context("terminal")?;
    session.render(&mut terminal).context("render")?;
    let buffer = terminal.backend().buffer();
    // A header row's right end (the duration, the time, the disclosure
    // mark) is not the card's text: without it, a message whose first line
    // is in the header reads on into its body.
    let controls =
        regex::Regex::new(r"\s{2,}(■\s+)?(\d{1,2}:\d{2}(\s+·\s+\d{1,2}:\d{2})?)?\s*[▸▾]?\s*$")
            .expect("a regular expression");
    // Row by row as the buffer holds them (its own area, whatever size
    // the view drew).
    let area = buffer.area;
    eprintln!("tui-parity: our view drawn {}x{}", area.width, area.height);
    let mut text = String::new();
    for y in area.top()..area.bottom() {
        let mut row = String::new();
        for x in area.left()..area.right() {
            row.push_str(buffer[(x, y)].symbol());
        }
        text.push_str(&controls.replace(&row, ""));
        text.push('\n');
    }
    Ok(text)
}

/// Every line the native client drew over the whole recording: the screen
/// after each output record and the scrollback at the end, each distinct
/// line once, in the order first drawn. A line that is only the start of a
/// longer one (a frame drawn part way) is left out.
fn native_lines(replay: &ah_recorder::ReplayResult) -> Vec<String> {
    let (mut cols, mut rows) = (replay.initial_cols, replay.initial_rows);
    let mut state = ah_recorder::TerminalState::new_with_scrollback(
        rows,
        cols,
        ah_recorder::REPLAY_SCROLLBACK_LINES,
    );
    let mut seen = std::collections::HashSet::new();
    let mut lines: Vec<String> = Vec::new();
    let mut keep = |line: &str, lines: &mut Vec<String>| {
        let line = line.trim();
        if !line.is_empty() && seen.insert(line.to_string()) {
            lines.push(line.to_string());
        }
    };
    for event in &replay.events {
        match event {
            ah_recorder::AhrEvent::Data { data, .. } => {
                state.process_data(data);
                let all = ah_recorder::terminal_lines(&state);
                for line in all.iter().skip(all.len().saturating_sub(usize::from(rows))) {
                    keep(line, &mut lines);
                }
            }
            ah_recorder::AhrEvent::Resize {
                cols: new_cols,
                rows: new_rows,
                ..
            } => {
                (cols, rows) = (*new_cols, *new_rows);
                state.resize(cols, rows);
            }
            _ => {}
        }
    }
    for line in ah_recorder::terminal_lines(&state) {
        keep(&line, &mut lines);
    }
    let all = lines.clone();
    lines
        .into_iter()
        .filter(|line| {
            !all.iter()
                .any(|other| other.len() > line.len() && other.starts_with(line.as_str()))
        })
        .collect()
}

/// The native clients' own chrome, by a pattern of a drawn line and why it
/// is not the session's content: no event states it, so the Activity view
/// does not show it (AAT-AREQ4, the reverse direction).
const NATIVE_CHROME: &[(&str, &str)] = &[
    (
        r"OpenAI Codex \(v|^│\s*(model|directory|permissions):",
        "Codex's start banner",
    ),
    (
        r"Claude Code v\d|API Usage Billing|[▐▛▜▌▝▘▗▖█]",
        "Claude Code's start banner",
    ),
    (
        r"esc to interrupt|Working \(\d|Thought for \d|Cogitated for|Waiting for \d+ background|ctrl\+o to expand|↓ to manage|^[·✢✶✻✽*]\s+\S+…",
        "a spinner, a timer or a key hint",
    ),
    (
        r"bypass permissions on|shift\+tab to cycle|\? for shortcuts|^› Shutting down|^⎿\s+Tip: ",
        "the client's mode line, shortcut hint, tip or shutdown notice",
    ),
    (
        r"^◯ \S+\s{2,}",
        "Claude Code's background-agent tray (the agent's type, task and timer while it runs)",
    ),
    (
        r"Ask Codex to do anything|^gpt-[\w.-]+ (default|minimal|low|medium|high)|· Test session",
        "Codex's composer and its status line",
    ),
    (
        r"^❯\s*/|Exit the CLI|Visualize current context usage|^/\w+\s{2,}\S",
        "Claude Code's composer and its slash-command menu",
    ),
    (r"^Tip: |developers\.openai\.com/mcp", "Codex's start tip"),
    (
        r"Queued follow-up inputs|edit last queued message",
        "Codex's queued-input hint",
    ),
    (
        r"Model metadata for|Defaulting to fallback metadata",
        "Codex's warning that it has no metadata for the model",
    ),
    (
        r"Resume this session with|--resume [0-9a-f-]{8,}|To continue this session|codex resume|Token usage: total",
        "the client's farewell on exit",
    ),
    (r"^[─━═-]{10,}$", "a rule between turns"),
];

/// Native lines the Activity view shows in its own words, by a pattern and
/// why (the same list is in the PRD's AAT-AREQ4). Any other native line it
/// does not show fails the proof.
const NATIVE_REWORDED: &[(&str, &str)] = &[
    (
        r"^• Explor(ed|ing)$|^└ Read \S+$|^Read \S+$",
        "Codex lists a `cat FILE` it ran as `Explored · Read FILE`; the card shows the command (`$ cat FILE`) and its output",
    ),
    (
        r"^(● )?(Update|Agent)\(",
        "Claude Code names the Edit tool `Update` and the Task tool `Agent`; the card names the tool as its event does (`RAN Edit`, `RAN Task`), with the same subject",
    ),
    (
        r"Wrote \d+ lines to|Added \d+ lines?|Removed \d+ lines?|Read \d+ files?|Searched for \d+ pattern|Listed \d+ (path|director)",
        "Claude Code's own count of what a tool did; the card shows the tool's input and result themselves",
    ),
    (
        r"^• Spawned \S+ \(",
        "Codex names a spawned agent's model; the recording carries the agent's id and nickname (`Spawned <id> (<nickname>)`)",
    ),
];

/// A native line as compared: without a leading line number (a file
/// preview's gutter, `12 +`), Codex's verb before a command it ran
/// (`• Ran cmd`, which the card's label says) or a trailing ` · 8s` (a
/// timer), normalised.
fn native_line_key(line: &str) -> String {
    let verb = regex::Regex::new(r"^[•◦]\s+Ran\s+").expect("a regular expression");
    let line = verb.replace(line, "");
    let gutter = regex::Regex::new(r"^[^\w]*\d+\s+([+-]\s*)?").expect("a regular expression");
    let timer = regex::Regex::new(r"\s·\s\d+(\.\d+)?(ms|s|m)\b.*$").expect("a regular expression");
    let line = gutter.replace(&line, "");
    normalized(&timer.replace(&line, ""))
}

/// The reverse direction of AAT-AREQ4: every significant line the native
/// client drew, and whether the Activity view shows it.
#[derive(Debug, Serialize)]
struct NativeCoverage {
    /// The distinct lines the native client drew (8 or more letters and
    /// digits).
    lines: usize,
    /// Of those, its own chrome ([`NATIVE_CHROME`]).
    chrome: usize,
    /// Of the rest, the ones our view shows.
    shown: usize,
    /// The ones it shows in its own words ([`NATIVE_REWORDED`]).
    reworded: usize,
    /// `shown` as a percentage of the content lines (`lines - chrome`).
    coverage_percent: f64,
    /// The content lines our view does not show, and no rewording explains.
    missing: Vec<String>,
    /// The reworded lines, each with why.
    reworded_lines: Vec<(String, &'static str)>,
    /// The chrome lines, each with what it is.
    chrome_lines: Vec<(String, &'static str)>,
}

fn native_coverage(native: &[String], ours: &str) -> NativeCoverage {
    let ours = normalized(ours);
    let chrome: Vec<(regex::Regex, &str)> = NATIVE_CHROME
        .iter()
        .map(|(pattern, why)| (regex::Regex::new(pattern).expect("a chrome pattern"), *why))
        .collect();
    let reworded: Vec<(regex::Regex, &str)> = NATIVE_REWORDED
        .iter()
        .map(|(pattern, why)| {
            (
                regex::Regex::new(pattern).expect("a rewording pattern"),
                *why,
            )
        })
        .collect();
    let mut report = NativeCoverage {
        lines: 0,
        chrome: 0,
        shown: 0,
        reworded: 0,
        coverage_percent: 100.0,
        missing: Vec::new(),
        reworded_lines: Vec::new(),
        chrome_lines: Vec::new(),
    };
    for line in native {
        let key = native_line_key(line);
        if normalized(line).chars().count() < 8 {
            continue;
        }
        report.lines += 1;
        if let Some((_, why)) = chrome.iter().find(|(re, _)| re.is_match(line)) {
            report.chrome += 1;
            report.chrome_lines.push((line.clone(), why));
            continue;
        }
        if key.is_empty() || ours.contains(&key) {
            report.shown += 1;
        } else if let Some((_, why)) = reworded.iter().find(|(re, _)| re.is_match(line)) {
            report.reworded += 1;
            report.reworded_lines.push((line.clone(), why));
        } else {
            report.missing.push(line.clone());
        }
    }
    let content = report.lines - report.chrome;
    if content > 0 {
        report.coverage_percent = (report.shown as f64 * 1000.0 / content as f64).round() / 10.0;
    }
    report
}

/// The parity of the recording's facts between the two screens' texts,
/// with the coverage of its session event kinds.
fn parity(
    scenario: &str,
    events: Vec<(String, Vec<(&'static str, String)>)>,
    native: &str,
    ours: &str,
) -> ParityReport {
    let (native_raw, ours_raw) = (native, ours);
    let (native, ours) = (normalized(native), normalized(ours));
    let mut seen = std::collections::HashSet::new();
    let mut counts: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    let mut out = Vec::new();
    for (event, facts) in events {
        *counts.entry(event.clone()).or_default() += 1;
        for (kind, text) in facts {
            let Some(key) = fact_key(&text) else { continue };
            if !seen.insert((kind, key.id())) {
                continue;
            }
            let in_native = key.found_in(native_raw, &native);
            let in_ours = key.found_in(ours_raw, &ours);
            let omitted = (in_native && !in_ours)
                .then(|| {
                    OMISSIONS.iter().find(|(k, pattern, _)| {
                        *k == kind && normalized(&text).contains(&normalized(pattern))
                    })
                })
                .flatten()
                .map(|(_, _, reason)| *reason);
            let mut shown: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
            if shown.chars().count() > 160 {
                shown = shown.chars().take(160).collect::<String>() + "…";
            }
            // A user turn the native client hides, or shows otherwise (a
            // slash command as typed), is the harness's own (AAT-AREQ5).
            let hidden_by_both = (kind == "prompt"
                && !in_native
                && !in_ours
                && ah_tui::view_model::task_execution::native_user_input(&text).as_deref()
                    != Some(text.as_str()))
            .then_some(
                "a harness turn: the native client hides it, or shows it as typed, and so do we",
            );
            out.push(Fact {
                event: event.clone(),
                kind,
                text: shown,
                native: in_native,
                ours: in_ours,
                omitted,
                hidden_by_both,
            });
        }
    }
    let (kinds, coverage_problems) = coverage(&counts, &out);
    ParityReport {
        scenario: scenario.to_string(),
        facts_total: out.len(),
        facts_native: out.iter().filter(|f| f.native).count(),
        facts_ours: out.iter().filter(|f| f.native && f.ours).count(),
        listed_omissions: out.iter().filter(|f| f.omitted.is_some()).count(),
        unlisted_omissions: out
            .iter()
            .filter(|f| f.native && !f.ours && f.omitted.is_none())
            .count(),
        kinds,
        coverage_problems,
        hidden_by_both: out.iter().filter(|f| f.hidden_by_both.is_some()).count(),
        facts: out,
        native_lines: None,
    }
}

/// AAT-AREQ4's coverage: every kind of session event in the recording is
/// either one the native client draws, and then yields at least one fact,
/// or is listed in `NOT_DRAWN_KINDS` with why.
fn coverage(
    counts: &std::collections::BTreeMap<String, usize>,
    facts: &[Fact],
) -> (Vec<KindCoverage>, Vec<String>) {
    let mut kinds = Vec::new();
    let mut problems = Vec::new();
    for (event, &events) in counts {
        let of_kind = || facts.iter().filter(|f| &f.event == event);
        let not_drawn =
            NOT_DRAWN_KINDS.iter().find(|(k, _)| *k == event.as_str()).map(|(_, why)| *why);
        let drawn = DRAWN_KINDS.contains(&event.as_str());
        let coverage = KindCoverage {
            event: event.clone(),
            events,
            drawn_by_native: drawn,
            not_drawn,
            facts: of_kind().count(),
            facts_native: of_kind().filter(|f| f.native).count(),
            facts_ours: of_kind().filter(|f| f.native && f.ours).count(),
        };
        if !drawn && not_drawn.is_none() {
            problems.push(format!(
                "{event} ({events} events) is neither read for facts nor listed as not drawn by the native client"
            ));
        } else if drawn && coverage.facts == 0 {
            problems.push(format!("{event} ({events} events) yields no fact"));
        }
        kinds.push(coverage);
    }
    (kinds, problems)
}

/// AAT-AREQ4: every fact the native client put on screen is in our Activity
/// view, or is a listed omission, and every kind of session event the
/// recording holds is covered. Writes the report to `TUI_PARITY_OUT`.
#[test]
#[ignore = "run by scripts/capture-tui-stories.sh --parity with TUI_PARITY_* set"]
fn parity_report() -> Result<()> {
    let ahr = PathBuf::from(env("TUI_PARITY_AHR")?);
    let out = PathBuf::from(env("TUI_PARITY_OUT")?);
    let scenario = std::env::var("TUI_PARITY_SCENARIO").unwrap_or_else(|_| {
        ahr.parent()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    });
    let replay =
        ah_recorder::replay_ahr_file(&ahr).with_context(|| format!("replay {}", ahr.display()))?;
    let ours = our_text(&replay)?;
    let mut report = parity(
        &scenario,
        event_facts(&replay.events),
        &native_text(&replay),
        &ours,
    );
    report.native_lines = Some(native_coverage(&native_lines(&replay), &ours));
    if let Ok(dir) = std::env::var("TUI_PARITY_DUMP") {
        let dir = PathBuf::from(dir);
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join(format!("{scenario}.ours.txt")), &ours)?;
        std::fs::write(
            dir.join(format!("{scenario}.native-lines.txt")),
            native_lines(&replay).join("\n"),
        )?;
    }
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&out, serde_json::to_vec_pretty(&report)?)?;
    eprintln!(
        "tui-parity: {scenario}: {} facts, {} on the native screen, {} of those in ours, {} listed omissions, {} unlisted",
        report.facts_total,
        report.facts_native,
        report.facts_ours,
        report.listed_omissions,
        report.unlisted_omissions
    );
    for kind in &report.kinds {
        eprintln!(
            "tui-parity: {scenario}:   {:<30} {:>4} events  {}  {:>3} facts, {:>3} native, {:>3} ours",
            kind.event,
            kind.events,
            if kind.drawn_by_native {
                "drawn    "
            } else {
                "not drawn"
            },
            kind.facts,
            kind.facts_native,
            kind.facts_ours
        );
    }
    if let Some(native) = &report.native_lines {
        eprintln!(
            "tui-parity: {scenario}: native lines: {} drawn, {} chrome, {} shown, {} reworded, {} missing: {}% of the content shown",
            native.lines,
            native.chrome,
            native.shown,
            native.reworded,
            native.missing.len(),
            native.coverage_percent
        );
    }
    anyhow::ensure!(
        report.coverage_problems.is_empty(),
        "AAT-AREQ4 coverage:\n{}",
        report.coverage_problems.join("\n")
    );
    if let Some(native) = &report.native_lines {
        anyhow::ensure!(
            native.missing.is_empty(),
            "the native client drew {} line(s) our Activity view does not show (and AAT-AREQ4 does not list):\n{}",
            native.missing.len(),
            native.missing.join("\n")
        );
    }
    let unlisted: Vec<String> = report
        .facts
        .iter()
        .filter(|f| f.native && !f.ours && f.omitted.is_none())
        .map(|f| format!("{} ({}): {}", f.kind, f.event, f.text))
        .collect();
    anyhow::ensure!(
        unlisted.is_empty(),
        "the native client shows {} fact(s) our Activity view does not (and AAT-AREQ4 does not list):\n{}",
        unlisted.len(),
        unlisted.join("\n")
    );
    Ok(())
}

/// The comparison form ignores wrapping and case, long keys need 8
/// characters and short ones match whole tokens, and a fact only the native
/// screen shows is an unlisted omission.
#[test]
fn parity_compares_normalised_facts() {
    assert_eq!(normalized("Read  src/\n  utils.rs │"), "readsrcutilsrs");
    assert!(fact_key("ok").is_none());
    let short = fact_key("lib.rs").expect("a file name is a token");
    assert!(short.found_in("Read(src/lib.rs)", ""));
    assert!(!short.found_in("Read(src/mylib.rsx)", ""));
    assert_eq!(
        first_output_line("Chunk ID: 1\nWall time: 0.1 seconds\nOutput:\n[package]\n"),
        Some("[package]".to_string())
    );
    let report = parity(
        "t",
        vec![
            (
                "user_input".to_string(),
                vec![("prompt", "Create a utils module".to_string())],
            ),
            (
                "tool_use".to_string(),
                vec![("tool", "cargo test --all".to_string())],
            ),
        ],
        "> Create a utils\n  module\n$ cargo test --all",
        "YOU WROTE  Create a utils module",
    );
    assert_eq!(report.facts_native, 2);
    assert_eq!(report.facts_ours, 1);
    assert_eq!(report.unlisted_omissions, 1);
    assert!(!report.facts[1].ours);
    assert!(
        report.coverage_problems.is_empty(),
        "{:?}",
        report.coverage_problems
    );
}

/// Every event kind is classified, and a drawn kind that yields no fact, or
/// a kind in neither list, is a coverage problem.
#[test]
fn parity_coverage_fails_on_an_uncovered_kind() {
    let facts_of = |json: &str| {
        let mut facts = Vec::new();
        payload_facts(&serde_json::from_str(json).unwrap(), &mut facts);
        facts
    };
    assert_eq!(
        facts_of(
            r#"{"type":"tool_use","tool_name":"Task","tool_args":{"subagent_type":"x","description":"Write the tests"}}"#
        ),
        vec![("tool", "Write the tests".to_string())]
    );
    assert_eq!(
        facts_of(r#"{"type":"sub_agent","event":{"type":"thought","thought":"Inner words here"}}"#),
        vec![("message", "Inner words here".to_string())]
    );
    assert_eq!(
        facts_of(
            r#"{"type":"agent_question","prompt":"Which one?","options":"[{\"label\":\"First option\"}]"}"#
        ),
        vec![
            ("question", "Which one?".to_string()),
            ("option", "First option".to_string())
        ]
    );
    let report = parity(
        "t",
        vec![
            ("llm_usage".to_string(), vec![]),
            ("tool_result".to_string(), vec![]),
            ("brand_new_kind".to_string(), vec![]),
        ],
        "",
        "",
    );
    assert_eq!(
        report.coverage_problems.len(),
        2,
        "{:?}",
        report.coverage_problems
    );
    assert!(report.coverage_problems[0].starts_with("brand_new_kind"));
    assert!(report.coverage_problems[1].starts_with("tool_result"));
    for kind in DRAWN_KINDS {
        assert!(
            !NOT_DRAWN_KINDS.iter().any(|(k, _)| k == kind),
            "{kind} is in both lists"
        );
    }
}

/// The reverse direction compares a native line without its chrome, its
/// file-preview gutter or its timer; a line in neither our view nor the
/// rewording list is missing.
#[test]
fn native_lines_are_compared_without_chrome_gutters_or_timers() {
    let native = [
        "Working (5s • esc to interrupt)",
        "● Agent \"Create unit tests\" finished · 8s",
        "6 pub fn format_greeting(name: &str) -> String {",
        "└ Read Cargo.toml",
        "• A line the view does not show at all",
    ]
    .map(str::to_string);
    let ours = "RAN Task Create unit tests\n  Agent \"Create unit tests\" finished\n  1  pub fn format_greeting(name: &str) -> String {\n";
    let report = native_coverage(&native, ours);
    assert_eq!(report.chrome, 1, "{report:?}");
    assert_eq!(report.shown, 2, "{report:?}");
    assert_eq!(report.reworded, 1, "{report:?}");
    assert_eq!(
        report.missing,
        vec!["• A line the view does not show at all".to_string()]
    );
    assert_eq!(report.coverage_percent, 50.0);
}

/// A step's `keysFor` replaces its `keys` for the recording it names.
#[test]
fn a_step_takes_its_recordings_keys() {
    let script: KeyScript = serde_json::from_str(
        r#"{"steps":[{"name":"open-one","keys":["Up"],"keysFor":{"codex":["Up","Up"]}}]}"#,
    )
    .unwrap();
    let step = &script.steps[0];
    assert_eq!(step.keys_for.get("codex").unwrap_or(&step.keys).len(), 2);
    assert_eq!(step.keys_for.get("claude").unwrap_or(&step.keys).len(), 1);
}
