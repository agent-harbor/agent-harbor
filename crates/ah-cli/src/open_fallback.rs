// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Where `ah open` takes a link no viewer or dashboard took
//! (`specs/Handling-AH-URL-Scheme.md` AUL-AREQ4 and AUL-AREQ5, operator
//! 2026-12-04):
//!
//! 1. the desktop app, when it is installed: it is handed the link itself and
//!    decides, delivers and asks as its protocol handler does;
//! 2. otherwise the route the app would load, in the default browser, when
//!    the user's daemon (which serves the WebUI) is already running;
//! 3. otherwise nowhere: `ah open` says to start `ah tui` or `ah webui`.
//!
//! Nothing here starts a daemon or a WebUI. A link that must be confirmed and
//! reaches no app is asked about on `ah open`'s own terminal, and refused when
//! there is none.

use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ah_intents::confirm::{ANSWER_TIMEOUT, Answer, OsConfirmationGate};
use ah_intents::{Intent, OpenPage, SessionPopup};

/// The environment variable naming the desktop app's executable, which takes
/// the place of the installed app's (tests; a portable install); `none` means
/// no app, whatever is installed.
pub const APP_ENV: &str = "AH_DESKTOP_APP";

/// `text` as one path segment of a route (RFC 3986 `pchar` without `:`, which
/// the WebUI's router would read as a parameter).
fn segment(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// The WebUI route the app would load for `intent`, built from its validated
/// parts only; `None` for an intent with no page.
pub fn route_for(intent: &Intent) -> Option<String> {
    let panel = |session: &str, panel: Option<&str>| match panel {
        Some(panel) => format!("/tasks/{}?panel={panel}", segment(session)),
        None => format!("/tasks/{}", segment(session)),
    };
    match intent {
        Intent::OpenPage {
            page: OpenPage::Task { id, feedback, .. },
            ..
        } => Some(match feedback {
            Some(feedback) => format!(
                "/tasks/{}?feedback={}",
                segment(id.as_str()),
                segment(feedback.as_str())
            ),
            None => format!("/tasks/{}", segment(id.as_str())),
        }),
        Intent::OpenPage {
            page: OpenPage::Portal { page },
            ..
        } => ah_link_surface::portal_page(page).map(|entry| entry.route.to_string()),
        // The WebUI has no version popup: the task page with none
        // (`specs/Intents.md` § Open a session popup).
        Intent::SessionPopup { session, popup } => Some(panel(
            session.as_str(),
            match popup {
                SessionPopup::Cost => Some("cost"),
                SessionPopup::Context => Some("context"),
                SessionPopup::Account => Some("account"),
                SessionPopup::Version => None,
            },
        )),
        Intent::AccountSwitch { session, .. } => Some(panel(session.as_str(), Some("account"))),
        _ => None,
    }
}

/// How the installed desktop app is started with a link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    /// The program to run.
    pub program: PathBuf,
    /// The arguments before the link.
    pub args: Vec<String>,
}

/// The installed desktop app, found where its installers put it
/// (`electron-app/electron-builder.yml`: product name `Agent Harbor`, Linux
/// executable `agent-harbor-gui`), or named by [`APP_ENV`].
pub fn find_app() -> Option<App> {
    let direct = |program: PathBuf| App {
        program,
        args: Vec::new(),
    };
    if let Some(program) = std::env::var_os(APP_ENV).filter(|value| !value.is_empty()) {
        if program == "none" {
            return None;
        }
        return Some(direct(PathBuf::from(program)));
    }
    if cfg!(target_os = "macos") {
        // `open -a` delivers the link as the app's `open-url` event.
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let bundles = [
            Some(PathBuf::from("/Applications")),
            home.map(|h| h.join("Applications")),
        ];
        return bundles
            .into_iter()
            .flatten()
            .map(|dir| dir.join("Agent Harbor.app"))
            .find(|bundle| bundle.is_dir())
            .map(|bundle| App {
                program: PathBuf::from("/usr/bin/open"),
                args: vec!["-a".to_string(), bundle.to_string_lossy().into_owned()],
            });
    }
    if cfg!(windows) {
        let candidates = [
            std::env::var_os("LOCALAPPDATA").map(|dir| PathBuf::from(dir).join("Programs")),
            std::env::var_os("ProgramFiles").map(PathBuf::from),
        ];
        return candidates
            .into_iter()
            .flatten()
            .map(|dir| dir.join("Agent Harbor").join("Agent Harbor.exe"))
            .find(|exe| exe.is_file())
            .map(direct);
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join("agent-harbor-gui"))
        .find(|exe| exe.is_file())
        .map(direct)
}

/// Hand `url` to `app` (its second-instance argument path, or `open-url`); the
/// app is not waited for.
pub fn hand_to_app(app: &App, url: &str) -> io::Result<()> {
    std::process::Command::new(&app.program)
        .args(&app.args)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(drop)
}

/// The base URL (`http://127.0.0.1:<port>/`) of the WebUI the user's running
/// daemon serves; `None` when no daemon answers on its control socket. Starts
/// nothing.
pub async fn running_webui_base(control_sock: &Path) -> Option<String> {
    let connected = tokio::time::timeout(
        Duration::from_secs(2),
        ah_ipc::connect_trusted(control_sock),
    )
    .await;
    if !matches!(connected, Ok(Ok(_))) {
        return None;
    }
    let pid_file = crate::daemon::resolve_active_pid_file_path();
    let pid = ah_server::pidfile::read_pid_file_opt(&pid_file).ok()??;
    let rest = pid.rest?;
    crate::daemon::local_rest_base_url_from_pid_endpoint(&pid_file, &rest).ok()
}

/// Open `url` (an `http://` URL on the local daemon) in the default browser.
pub fn open_in_browser(url: &str) -> io::Result<()> {
    let mut command = if cfg!(target_os = "macos") {
        let mut command = std::process::Command::new("open");
        command.arg(url);
        command
    } else if cfg!(windows) {
        // `start`'s first quoted argument is the window title.
        let mut command = std::process::Command::new("cmd");
        command.args(["/C", "start", "", url]);
        command
    } else {
        let mut command = std::process::Command::new("xdg-open");
        command.arg(url);
        command
    };
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(drop)
}

// ── The terminal confirmation (AUL-AREQ5) ───────────────────────────────────

/// A key the link prompt understands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkKey {
    /// `o`: open.
    Open,
    /// Escape, Enter (the default), `n`, `c`, `q` or Ctrl-C: cancel.
    Cancel,
    /// Any other key: ignored.
    Other,
}

/// The answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkChoice {
    Open,
    Cancelled,
    TimedOut,
}

/// Where the prompt reads its keys and its time from.
pub trait LinkKeys {
    fn now(&mut self) -> Instant;
    fn next_key(&mut self, wait: Duration) -> io::Result<Option<LinkKey>>;
}

/// The prompt's text, for a link that asks to `action` (words of Agent
/// Harbor's, never the link's).
pub fn render(action: &str) -> String {
    format!(
        "A link from a browser or another app asks to {action}.\r\n\
         No Agent Harbor window is open to ask in.\r\n\
         \r\n\
         \x20 [o] Open   [Enter] Cancel\r\n"
    )
}

/// Ask, with the rules of a confirmation from `os`: Cancel the default, `o`
/// ignored for the first 500 ms, cancelled after 60 s.
pub fn ask(action: &str, keys: &mut impl LinkKeys, out: &mut impl Write) -> io::Result<LinkChoice> {
    out.write_all(render(action).as_bytes())?;
    out.flush()?;
    let shown = keys.now();
    let mut gate = OsConfirmationGate::new();
    gate.open(shown).ok();
    loop {
        let now = keys.now();
        if gate.timed_out(now) {
            return Ok(LinkChoice::TimedOut);
        }
        let left = ANSWER_TIMEOUT.saturating_sub(now.saturating_duration_since(shown));
        match keys.next_key(left)? {
            None | Some(LinkKey::Other) => continue,
            Some(LinkKey::Open) => match gate.confirm(keys.now()) {
                Answer::Confirmed => return Ok(LinkChoice::Open),
                Answer::TimedOut => return Ok(LinkChoice::TimedOut),
                Answer::Ignored | Answer::Cancelled => continue,
            },
            Some(LinkKey::Cancel) => return Ok(LinkChoice::Cancelled),
        }
    }
}

/// The terminal `ah open` runs on, in raw mode while the prompt is open.
struct TerminalLinkKeys;

impl TerminalLinkKeys {
    /// `None` when standard input or standard error is not a terminal
    /// (standard output carries the JSON answer).
    fn open() -> io::Result<Option<Self>> {
        if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
            return Ok(None);
        }
        crossterm::terminal::enable_raw_mode()?;
        Ok(Some(Self))
    }
}

impl Drop for TerminalLinkKeys {
    fn drop(&mut self) {
        let _ = crossterm::terminal::disable_raw_mode();
    }
}

impl LinkKeys for TerminalLinkKeys {
    fn now(&mut self) -> Instant {
        Instant::now()
    }

    fn next_key(&mut self, wait: Duration) -> io::Result<Option<LinkKey>> {
        use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
        if !event::poll(wait)? {
            return Ok(None);
        }
        let Event::Key(key) = event::read()? else {
            return Ok(Some(LinkKey::Other));
        };
        if key.kind != KeyEventKind::Press {
            return Ok(Some(LinkKey::Other));
        }
        Ok(Some(match key.code {
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => LinkKey::Cancel,
            KeyCode::Char('o') | KeyCode::Char('O') => LinkKey::Open,
            KeyCode::Esc
            | KeyCode::Enter
            | KeyCode::Char('n')
            | KeyCode::Char('c')
            | KeyCode::Char('q') => LinkKey::Cancel,
            _ => LinkKey::Other,
        }))
    }
}

/// Ask on `ah open`'s terminal; `None` when there is none (AUL-AREQ5: the
/// link is then refused).
pub fn ask_on_terminal(action: &str) -> io::Result<Option<LinkChoice>> {
    let Some(mut keys) = TerminalLinkKeys::open()? else {
        return Ok(None);
    };
    let mut stderr = io::stderr();
    let choice = ask(action, &mut keys, &mut stderr);
    drop(keys);
    writeln!(stderr)?;
    choice.map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn intent(url: &str) -> Intent {
        ah_intents::parse_intent(url).expect("a valid link")
    }

    #[test]
    fn each_link_has_the_route_the_app_would_load() {
        assert_eq!(
            route_for(&intent("agent-harbor://session/ses-abc123/popup/cost")).as_deref(),
            Some("/tasks/ses-abc123?panel=cost")
        );
        assert_eq!(
            route_for(&intent("agent-harbor://session/ses-abc123/popup/version")).as_deref(),
            Some("/tasks/ses-abc123"),
            "the WebUI has no version popup"
        );
        assert_eq!(
            route_for(&intent(
                "agent-harbor://account/switch?session=ses-abc123&to=claude:w"
            ))
            .as_deref(),
            Some("/tasks/ses-abc123?panel=account")
        );
        assert_eq!(
            route_for(&intent("agent-harbor://task/01JTASK1")).as_deref(),
            Some("/tasks/01JTASK1")
        );
        assert_eq!(
            route_for(&intent("agent-harbor://account-limits")).as_deref(),
            Some("/portal/account-limits")
        );
        // A chat-history id: its colons are one segment's.
        assert_eq!(
            route_for(&intent("agent-harbor://task/claude:me:thread1")).as_deref(),
            Some("/tasks/claude%3Ame%3Athread1")
        );
    }

    /// Keys at given offsets from a start, then silence.
    struct Scripted {
        start: Instant,
        at: Duration,
        keys: Vec<(Duration, LinkKey)>,
    }

    impl LinkKeys for Scripted {
        fn now(&mut self) -> Instant {
            self.start + self.at
        }
        fn next_key(&mut self, wait: Duration) -> io::Result<Option<LinkKey>> {
            if self.keys.is_empty() {
                self.at += wait;
                return Ok(None);
            }
            let (at, key) = self.keys.remove(0);
            self.at = at;
            Ok(Some(key))
        }
    }

    fn answer(keys: Vec<(Duration, LinkKey)>) -> LinkChoice {
        let mut keys = Scripted {
            start: Instant::now(),
            at: Duration::ZERO,
            keys,
        };
        let mut out = Vec::new();
        let choice = ask("open this session's cost popup", &mut keys, &mut out).unwrap();
        let shown = String::from_utf8(out).unwrap();
        assert!(shown.starts_with(
            "A link from a browser or another app asks to open this session's cost popup."
        ));
        choice
    }

    #[test]
    fn open_counts_only_after_500_ms_and_cancel_is_the_default() {
        let ms = Duration::from_millis;
        assert_eq!(
            answer(vec![(ms(100), LinkKey::Open)]),
            LinkChoice::TimedOut,
            "too early, then silence"
        );
        assert_eq!(
            answer(vec![(ms(100), LinkKey::Open), (ms(600), LinkKey::Open)]),
            LinkChoice::Open
        );
        assert_eq!(
            answer(vec![(ms(700), LinkKey::Cancel)]),
            LinkChoice::Cancelled
        );
        assert_eq!(
            answer(vec![(ms(700), LinkKey::Other)]),
            LinkChoice::TimedOut
        );
        assert_eq!(
            answer(vec![(Duration::from_secs(61), LinkKey::Open)]),
            LinkChoice::TimedOut,
            "an answer after 60 s is a timeout"
        );
    }
}
