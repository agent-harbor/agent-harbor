// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The confirmation a `drive` join from a link shows before it steers
//! (`specs/Intents.md` § Joining a shared session to drive it, D4;
//! `specs/Session-Sharing.md` § CLI/TUI — `ah session join`).
//!
//! When `ah session join` was started for a link from the operating system's
//! URL handler or `ah open` (`--intent-origin os`) and the server resolves the
//! token to a `drive` grant, the joiner asks in its own terminal before it
//! registers on the roster or enables the composer. The confirmation names
//! the session (its description, as the server's descriptor gives it, and
//! its id), the grant, the server origin and where the link came from;
//! nothing in it is taken from the link as it stands. Cancel is the default,
//! the drive key is ignored for the first 500 ms, and an unanswered
//! confirmation is cancelled after 60 s (`ah_intents::confirm`). "Join
//! read-only" joins with `view`.
//!
//! The prompt reads keys through [`PromptKeys`], so its rules are tested with
//! scripted keys and a scripted clock; [`TerminalKeys`] is the real terminal.

use std::io::{self, IsTerminal, Write};
use std::time::{Duration, Instant};

use ah_intents::confirm::{ANSWER_TIMEOUT, Answer, OsConfirmationGate};

/// The longest description the prompt shows, in characters.
const MAX_DESCRIPTION_CHARS: usize = 120;

/// What the confirmation names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveJoinPrompt {
    /// The shared session's id (validated by the link's parser).
    pub session_id: String,
    /// The session's description, as the server's descriptor gives it.
    pub description: Option<String>,
    /// The server origin the share is reached at.
    pub server: String,
}

/// The user's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriveJoinChoice {
    /// Join and steer the agent.
    Drive,
    /// Join with `view` instead.
    ReadOnly,
    /// Cancelled: join nothing.
    Cancelled,
    /// Not answered in 60 s: join nothing.
    TimedOut,
    /// There is no terminal to ask on: join nothing.
    NoTerminal,
}

/// A key the prompt understands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptKey {
    /// `d`: join and drive.
    Drive,
    /// `r`: join read-only.
    ReadOnly,
    /// Escape, Enter, `c`, `q` or Ctrl-C: cancel (the default).
    Cancel,
    /// Any other key: ignored.
    Other,
}

/// Where the prompt reads its keys and its time from.
pub trait PromptKeys {
    /// The current time.
    fn now(&mut self) -> Instant;
    /// The next key within `wait`, or `None` when none arrived.
    fn next_key(&mut self, wait: Duration) -> io::Result<Option<PromptKey>>;
}

/// Text from the server, made safe to print on a terminal: control
/// characters (an escape sequence could rewrite the prompt) become spaces,
/// and it is cut to `max` characters.
pub fn terminal_safe(text: &str, max: usize) -> String {
    let mut out: String =
        text.chars().map(|c| if c.is_control() { ' ' } else { c }).take(max).collect();
    if text.chars().count() > max {
        out.push('…');
    }
    out.trim().to_string()
}

/// The confirmation's text.
pub fn render(prompt: &DriveJoinPrompt) -> String {
    let session = match &prompt.description {
        Some(description) if !description.trim().is_empty() => format!(
            "{} ({})",
            terminal_safe(description, MAX_DESCRIPTION_CHARS),
            prompt.session_id
        ),
        _ => prompt.session_id.clone(),
    };
    format!(
        "A link from a browser or another app asks to join a shared session with\r\n\
         steering rights.\r\n\
         \r\n\
         \x20 Session: {session}\r\n\
         \x20 Server:  {server}\r\n\
         \x20 Grant:   drive: your prompts will steer the agent directly\r\n\
         \r\n\
         \x20 [d] Join and drive   [r] Join read-only   [Esc] Cancel\r\n",
        server = terminal_safe(&prompt.server, 256),
    )
}

/// Ask, and return the answer. Nothing is joined until this returns
/// [`DriveJoinChoice::Drive`] or [`DriveJoinChoice::ReadOnly`].
pub fn ask(
    prompt: &DriveJoinPrompt,
    keys: &mut impl PromptKeys,
    out: &mut impl Write,
) -> io::Result<DriveJoinChoice> {
    out.write_all(render(prompt).as_bytes())?;
    out.flush()?;
    let shown = keys.now();
    let mut gate = OsConfirmationGate::new();
    // The joiner shows one confirmation; the gate holds its timing rules.
    gate.open(shown).ok();
    loop {
        let now = keys.now();
        if gate.timed_out(now) {
            return Ok(DriveJoinChoice::TimedOut);
        }
        let left = ANSWER_TIMEOUT.saturating_sub(now.saturating_duration_since(shown));
        match keys.next_key(left)? {
            None => continue,
            Some(PromptKey::Drive) => match gate.confirm(keys.now()) {
                Answer::Confirmed => return Ok(DriveJoinChoice::Drive),
                Answer::TimedOut => return Ok(DriveJoinChoice::TimedOut),
                Answer::Ignored | Answer::Cancelled => continue,
            },
            Some(PromptKey::ReadOnly) => return Ok(DriveJoinChoice::ReadOnly),
            Some(PromptKey::Cancel) => {
                gate.cancel();
                return Ok(DriveJoinChoice::Cancelled);
            }
            Some(PromptKey::Other) => continue,
        }
    }
}

/// The joiner's own terminal, in raw mode while the prompt is open.
pub struct TerminalKeys {
    _private: (),
}

impl TerminalKeys {
    /// Enter raw mode on the terminal, or `None` when standard input or
    /// output is not a terminal (the joiner then cannot ask, and joins
    /// nothing).
    pub fn open() -> io::Result<Option<Self>> {
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            return Ok(None);
        }
        crossterm::terminal::enable_raw_mode()?;
        Ok(Some(Self { _private: () }))
    }
}

impl Drop for TerminalKeys {
    fn drop(&mut self) {
        let _ = crossterm::terminal::disable_raw_mode();
    }
}

impl PromptKeys for TerminalKeys {
    fn now(&mut self) -> Instant {
        Instant::now()
    }

    fn next_key(&mut self, wait: Duration) -> io::Result<Option<PromptKey>> {
        use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
        if !event::poll(wait)? {
            return Ok(None);
        }
        let Event::Key(key) = event::read()? else {
            return Ok(Some(PromptKey::Other));
        };
        if key.kind != KeyEventKind::Press {
            return Ok(Some(PromptKey::Other));
        }
        Ok(Some(match key.code {
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                PromptKey::Cancel
            }
            KeyCode::Char('d') | KeyCode::Char('D') => PromptKey::Drive,
            KeyCode::Char('r') | KeyCode::Char('R') => PromptKey::ReadOnly,
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('c') | KeyCode::Char('q') => {
                PromptKey::Cancel
            }
            _ => PromptKey::Other,
        }))
    }
}

/// Ask on the joiner's terminal ([`DriveJoinChoice::NoTerminal`] without one).
pub fn ask_on_terminal(prompt: &DriveJoinPrompt) -> io::Result<DriveJoinChoice> {
    let Some(mut keys) = TerminalKeys::open()? else {
        return Ok(DriveJoinChoice::NoTerminal);
    };
    let mut stdout = io::stdout();
    let choice = ask(prompt, &mut keys, &mut stdout);
    drop(keys);
    writeln!(stdout)?;
    choice
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    /// Keys at given offsets from the start, and a clock that moves to each
    /// key's time as it is read (or to the end of the wait when none is left).
    struct Script {
        start: Instant,
        now: Instant,
        keys: VecDeque<(Duration, PromptKey)>,
    }

    impl Script {
        fn new(keys: &[(u64, PromptKey)]) -> Self {
            let start = Instant::now();
            Self {
                start,
                now: start,
                keys: keys.iter().map(|(ms, key)| (Duration::from_millis(*ms), *key)).collect(),
            }
        }
    }

    impl PromptKeys for Script {
        fn now(&mut self) -> Instant {
            self.now
        }

        fn next_key(&mut self, wait: Duration) -> io::Result<Option<PromptKey>> {
            match self.keys.front() {
                Some((at, _)) if self.start + *at <= self.now + wait => {
                    let (at, key) = self.keys.pop_front().unwrap();
                    self.now = self.now.max(self.start + at);
                    Ok(Some(key))
                }
                _ => {
                    self.now += wait;
                    Ok(None)
                }
            }
        }
    }

    fn prompt() -> DriveJoinPrompt {
        DriveJoinPrompt {
            session_id: "01J9V5ABCD".into(),
            description: Some("Fix the flaky migration test".into()),
            server: "https://ah.example.com".into(),
        }
    }

    fn run(keys: &[(u64, PromptKey)]) -> DriveJoinChoice {
        ask(&prompt(), &mut Script::new(keys), &mut Vec::new()).unwrap()
    }

    #[test]
    fn it_names_the_session_the_server_and_the_grant() {
        let text = render(&prompt());
        for part in [
            "Fix the flaky migration test (01J9V5ABCD)",
            "Server:  https://ah.example.com",
            "drive: your prompts will steer the agent directly",
            "A link from a browser or another app",
        ] {
            assert!(text.contains(part), "{part:?} missing from {text:?}");
        }
    }

    #[test]
    fn drive_is_ignored_for_500_ms_then_confirms() {
        assert_eq!(
            run(&[(100, PromptKey::Drive), (600, PromptKey::Drive)]),
            DriveJoinChoice::Drive
        );
        // A single early press does not confirm; the prompt then times out.
        assert_eq!(run(&[(100, PromptKey::Drive)]), DriveJoinChoice::TimedOut);
    }

    #[test]
    fn cancel_read_only_and_timeout() {
        assert_eq!(run(&[(700, PromptKey::Cancel)]), DriveJoinChoice::Cancelled);
        assert_eq!(run(&[(10, PromptKey::ReadOnly)]), DriveJoinChoice::ReadOnly);
        assert_eq!(run(&[(700, PromptKey::Other)]), DriveJoinChoice::TimedOut);
        assert_eq!(
            run(&[(60_001, PromptKey::Drive)]),
            DriveJoinChoice::TimedOut
        );
        assert_eq!(run(&[]), DriveJoinChoice::TimedOut);
    }

    #[test]
    fn server_text_cannot_write_escape_sequences() {
        let mut hostile = prompt();
        hostile.description = Some("ok\x1b[2J\x1b]0;pwned\x07 done".into());
        hostile.server = "https://x\r\nGrant: view".into();
        let text = render(&hostile);
        assert!(!text.contains('\x1b') && !text.contains('\x07'));
        assert!(text.contains("Server:  https://x  Grant: view"));
        assert_eq!(terminal_safe(&"x".repeat(200), 120).chars().count(), 121);
    }
}
