// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Bringing a session's own pane to the front for Next and Prev
//! (`specs/Agent-Activity-TUI-PRD.md` § "What Next does to the screen" and its
//! 2026-11-19 amendment;
//! `specs/Terminal-Multiplexers/TUI-Multiplexers-Overview.md` § External
//! focus commands).
//!
//! [`PaneNavigator::focus`] runs the steps in order:
//!
//! 1. focus a local pane that carries the session's marker
//!    (`@ah_attach_session` on tmux; [`LocalFocus`]);
//! 2. otherwise run the user's `locate-command` when one is set and the
//!    session's pane record is incomplete, filling the record from the JSON
//!    object it prints;
//! 3. run the user's `focus-command` with the record's placeholders.
//!
//! When none of them brings the pane to the front the caller takes its own
//! next step (for Next: following the session in this window). The commands
//! are argv arrays, never handed to a shell ([`substitute`]); a command that
//! runs past `command-timeout` is killed — that child only — and its stderr
//! becomes a status-row notice. Agent Harbor ships no command: the user's
//! configuration ([`MultiplexerNavigation`]) supplies them.

use std::collections::BTreeMap;
use std::io::Read as _;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub use ah_config_types::multiplexer_navigation::MultiplexerNavigation;

/// Where a session's pane is, as recorded when the pane was created (or as
/// `locate-command` printed it). Every field is optional: a session launched
/// outside a multiplexer has none.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PaneRecord {
    /// The host the session runs on, as the server records it.
    pub host: Option<String>,
    /// The multiplexer backend (`tmux`).
    pub multiplexer: Option<String>,
    /// The multiplexer session (tmux: `#{session_name}`).
    pub mux_session: Option<String>,
    /// The window's name.
    pub window: Option<String>,
    /// The window's id (tmux: `@3`).
    pub window_id: Option<String>,
    /// The pane's id (tmux: `%7`).
    pub pane: Option<String>,
}

impl PaneRecord {
    /// Whether the record says where the pane is: its host, its window and
    /// its pane.
    pub fn is_complete(&self) -> bool {
        self.host.is_some() && self.window_id.is_some() && self.pane.is_some()
    }

    /// Fill the fields this record lacks from `other`.
    fn fill_from(&mut self, other: PaneRecord) {
        let fill = |mine: &mut Option<String>, theirs: Option<String>| {
            if mine.is_none() {
                *mine = theirs.filter(|value| !value.is_empty());
            }
        };
        fill(&mut self.host, other.host);
        fill(&mut self.multiplexer, other.multiplexer);
        fill(&mut self.mux_session, other.mux_session);
        fill(&mut self.window, other.window);
        fill(&mut self.window_id, other.window_id);
        fill(&mut self.pane, other.pane);
    }
}

/// The session a navigation step lands on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NavigationTarget {
    pub session_id: String,
    pub session_name: Option<String>,
    /// Where its pane is, as far as Agent Harbor knows.
    pub pane: PaneRecord,
}

impl NavigationTarget {
    /// The placeholder values of this target, with `local_host` the name of
    /// the machine the viewer runs on (§ External focus commands,
    /// "Placeholders"). A placeholder without a value is absent.
    pub fn placeholders(&self, local_host: Option<&str>) -> BTreeMap<&'static str, String> {
        let mut values = BTreeMap::new();
        let mut put = |name: &'static str, value: Option<&str>| {
            if let Some(value) = value.filter(|value| !value.is_empty()) {
                values.insert(name, value.to_string());
            }
        };
        put("session_id", Some(&self.session_id));
        put("session_name", self.session_name.as_deref());
        put("host", self.pane.host.as_deref());
        put("multiplexer", self.pane.multiplexer.as_deref());
        put("mux_session", self.pane.mux_session.as_deref());
        put("window", self.pane.window.as_deref());
        put("window_id", self.pane.window_id.as_deref());
        put("pane", self.pane.pane.as_deref());
        put("local_host", local_host);
        values
    }
}

/// The argv `argv` with its placeholders (`{host}`, `{pane}`, …) replaced
/// by `values`. An element that names a placeholder with no value is
/// dropped whole, never passed as an empty or half-filled argument. Text in
/// braces that is not a placeholder name stays as written. No shell is
/// involved: each element stays one argument, whatever it contains.
///
/// The first element is the program: if it names a placeholder with no
/// value, the whole command is dropped (an empty argv, which is not run),
/// so the next argument is never run as the program.
pub fn substitute(argv: &[String], values: &BTreeMap<&'static str, String>) -> Vec<String> {
    let Some((program, args)) = argv.split_first() else {
        return Vec::new();
    };
    let Some(program) = substitute_element(program, values) else {
        return Vec::new();
    };
    std::iter::once(program)
        .chain(args.iter().filter_map(|element| substitute_element(element, values)))
        .collect()
}

/// The names [`NavigationTarget::placeholders`] may fill.
const PLACEHOLDERS: [&str; 9] = [
    "session_id",
    "session_name",
    "host",
    "multiplexer",
    "mux_session",
    "window",
    "window_id",
    "pane",
    "local_host",
];

fn substitute_element(element: &str, values: &BTreeMap<&'static str, String>) -> Option<String> {
    let mut out = String::with_capacity(element.len());
    let mut rest = element;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        match after.find('}') {
            Some(close) if PLACEHOLDERS.contains(&&after[..close]) => {
                out.push_str(values.get(&after[..close])?);
                rest = &after[close + 1..];
            }
            _ => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    Some(out)
}

/// How a command ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandOutcome {
    /// It exited with status 0; what it printed.
    Succeeded { stdout: String },
    /// It exited with another status (`None`: killed by a signal).
    Failed { code: Option<i32>, stderr: String },
    /// It ran past the timeout and was killed.
    TimedOut { stderr: String },
    /// It could not be started.
    NotStarted(String),
}

/// Run `argv` (no shell) with stdin closed, wait at most `timeout`, and
/// kill the child — only the child it started — when it runs past it.
///
/// The output is read until the pipes close or the deadline passes,
/// whichever comes first: a command that exits while a process it left
/// behind keeps its stdout or stderr open (an `ssh` whose `ControlPersist`
/// master lingers, a daemon started on the way) is done when it exits, and
/// does not hold Next until that process ends.
pub fn run_command(argv: &[String], timeout: Duration) -> CommandOutcome {
    let Some((program, args)) = argv.split_first() else {
        return CommandOutcome::NotStarted("an empty command".to_string());
    };
    let mut child = match Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => return CommandOutcome::NotStarted(format!("{program}: {error}")),
    };
    let stdout = PipeReader::spawn(child.stdout.take().map(|p| Box::new(p) as BoxedPipe));
    let stderr = PipeReader::spawn(child.stderr.take().map(|p| Box::new(p) as BoxedPipe));
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() >= deadline => break None,
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(_) => break None,
        }
    };
    let Some(status) = status else {
        // The command's own child only: its pid, never a group or a pattern.
        let _ = child.kill();
        let _ = child.wait();
        // A grandchild that kept the pipes open must not hold the viewer:
        // what was read so far is taken, the readers are abandoned.
        return CommandOutcome::TimedOut {
            stderr: stderr.take(Instant::now()),
        };
    };
    let stdout = stdout.take(deadline);
    let stderr = stderr.take(deadline);
    if status.success() {
        CommandOutcome::Succeeded { stdout }
    } else {
        CommandOutcome::Failed {
            code: status.code(),
            stderr,
        }
    }
}

type BoxedPipe = Box<dyn std::io::Read + Send>;

/// A thread reading one of a command's pipes into a shared buffer, so the
/// caller can take what was read by a deadline without waiting for EOF.
struct PipeReader {
    text: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    done: std::sync::mpsc::Receiver<()>,
}

impl PipeReader {
    fn spawn(pipe: Option<BoxedPipe>) -> Self {
        let text = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let (sender, done) = std::sync::mpsc::channel();
        let sink = std::sync::Arc::clone(&text);
        std::thread::spawn(move || {
            if let Some(mut pipe) = pipe {
                let mut chunk = [0u8; 4096];
                loop {
                    match pipe.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(read) => match sink.lock() {
                            Ok(mut text) => text.extend_from_slice(&chunk[..read]),
                            Err(_) => break,
                        },
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(_) => break,
                    }
                }
            }
            let _ = sender.send(());
        });
        Self { text, done }
    }

    /// What was read once the pipe closed, or by `deadline` if it is still
    /// open then.
    fn take(self, deadline: Instant) -> String {
        let _ = self.done.recv_timeout(deadline.saturating_duration_since(Instant::now()));
        let text = self.text.lock().map(|text| text.clone()).unwrap_or_default();
        String::from_utf8_lossy(&text).into_owned()
    }
}

/// Step 1: a pane of the enclosing multiplexer that carries the session's
/// marker.
pub trait LocalFocus {
    /// Bring the pane marked with `session_id` to the front; whether one was.
    fn focus_marked_pane(&self, session_id: &str) -> bool;
}

/// No enclosing multiplexer: no marked pane is ever found.
pub struct NoLocalFocus;

impl LocalFocus for NoLocalFocus {
    fn focus_marked_pane(&self, _session_id: &str) -> bool {
        false
    }
}

/// The enclosing multiplexer's marked pane
/// (`ah_tui_multiplexer::attach_placement::ATTACH_SESSION_MARKER`).
pub struct MarkerFocus {
    mux: Box<dyn ah_mux_core::Multiplexer + Send + Sync>,
}

impl MarkerFocus {
    /// The multiplexer the viewer runs inside (tmux, zellij, GNU screen);
    /// `None` outside any.
    pub fn enclosing() -> Option<Self> {
        let name = ah_mux::detect_active_external_multiplexer()?;
        ah_mux::multiplexer_by_name(&name).ok().map(|mux| Self { mux })
    }
}

impl LocalFocus for MarkerFocus {
    fn focus_marked_pane(&self, session_id: &str) -> bool {
        let marker = ah_tui_multiplexer::attach_placement::ATTACH_SESSION_MARKER;
        let Ok(panes) = self.mux.find_tagged_panes(marker, session_id) else {
            return false;
        };
        let Some(found) = panes.into_iter().next() else {
            return false;
        };
        let window = self.mux.focus_window(&found.window).is_ok();
        let pane = found.pane == found.window || self.mux.focus_pane(&found.pane).is_ok();
        window && pane
    }
}

/// What [`PaneNavigator::focus`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FocusOutcome {
    /// The target's pane is in front (step 1 or the focus command).
    Focused,
    /// No step brought it to the front; the caller takes its own next step.
    /// `notice` is what the status row says about a command that failed.
    NotFocused { notice: Option<String> },
}

/// The navigation steps of § External focus commands.
pub struct PaneNavigator {
    local: Box<dyn LocalFocus>,
    commands: MultiplexerNavigation,
    local_host: Option<String>,
}

impl PaneNavigator {
    /// A navigator with `local` as step 1 and the user's `commands`;
    /// `local_host` fills `{local_host}`.
    pub fn new(
        local: Box<dyn LocalFocus>,
        commands: MultiplexerNavigation,
        local_host: Option<String>,
    ) -> Self {
        Self {
            local,
            commands,
            local_host,
        }
    }

    /// The navigator of this host: the enclosing multiplexer's marked panes
    /// and the commands of the host's own configuration layers
    /// ([`host_navigation_config`]). A configuration that does not parse
    /// gives no commands; the error is logged.
    pub fn for_this_host() -> Self {
        let commands = host_navigation_config().unwrap_or_else(|error| {
            tracing::warn!(%error, "multiplexer.navigation is not usable; no focus commands");
            MultiplexerNavigation::default()
        });
        let local: Box<dyn LocalFocus> = match MarkerFocus::enclosing() {
            Some(marker) => Box::new(marker),
            None => Box::new(NoLocalFocus),
        };
        Self::new(local, commands, local_host_name())
    }

    fn timeout(&self) -> Duration {
        Duration::from_secs(self.commands.timeout_secs())
    }

    /// Bring `target`'s pane to the front: its marked local pane, else the
    /// focus command (after the locate command, when the record is
    /// incomplete).
    pub fn focus(&self, target: &NavigationTarget) -> FocusOutcome {
        if self.local.focus_marked_pane(&target.session_id) {
            return FocusOutcome::Focused;
        }
        let mut target = target.clone();
        let mut notices = Vec::new();
        if let Some(locate) = &self.commands.locate_command {
            if !target.pane.is_complete() {
                let argv = substitute(locate, &target.placeholders(self.local_host.as_deref()));
                match run_command(&argv, self.timeout()) {
                    CommandOutcome::Succeeded { stdout } => {
                        match serde_json::from_str::<PaneRecord>(stdout.trim()) {
                            Ok(found) => target.pane.fill_from(found),
                            Err(_) => notices.push(
                                "locate-command printed no JSON object of the pane".to_string(),
                            ),
                        }
                    }
                    outcome => notices.extend(notice("locate-command", &outcome, self.timeout())),
                }
            }
        }
        if let Some(focus) = &self.commands.focus_command {
            let argv = substitute(focus, &target.placeholders(self.local_host.as_deref()));
            match run_command(&argv, self.timeout()) {
                CommandOutcome::Succeeded { .. } => return FocusOutcome::Focused,
                outcome => notices.extend(notice("focus-command", &outcome, self.timeout())),
            }
        }
        FocusOutcome::NotFocused {
            notice: (!notices.is_empty()).then(|| notices.join(" \u{b7} ")),
        }
    }
}

/// The status-row notice of a command that did not succeed: its stderr's
/// last line when it wrote one, else how it ended.
fn notice(key: &str, outcome: &CommandOutcome, timeout: Duration) -> Option<String> {
    let raw_last_line = |stderr: &str| {
        stderr.lines().map(str::trim).rfind(|line| !line.is_empty()).map(str::to_string)
    };
    let last_line = |stderr: &str| raw_last_line(stderr).map(|line| format!("{key}: {line}"));
    Some(match outcome {
        CommandOutcome::Succeeded { .. } => return None,
        CommandOutcome::Failed { code, stderr } => {
            last_line(stderr).unwrap_or_else(|| match code {
                Some(code) => format!("{key} exited with status {code}"),
                None => format!("{key} was killed by a signal"),
            })
        }
        CommandOutcome::TimedOut { stderr } => {
            let timed_out = format!("{key} timed out after {}s", timeout.as_secs());
            match raw_last_line(stderr) {
                Some(line) => format!("{timed_out}: {line}"),
                None => timed_out,
            }
        }
        CommandOutcome::NotStarted(error) => format!("{key} could not start: {error}"),
    })
}

/// The name of the machine the viewer runs on (`{local_host}`).
fn local_host_name() -> Option<String> {
    let mut buffer = [0u8; 256];
    // SAFETY: the buffer is valid for its whole length; gethostname writes at
    // most that many bytes.
    let status = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) };
    if status != 0 {
        return None;
    }
    let end = buffer.iter().position(|&byte| byte == 0).unwrap_or(buffer.len());
    String::from_utf8(buffer[..end].to_vec()).ok().filter(|name| !name.is_empty())
}

/// `[multiplexer.navigation]` from the host's own layers (system, user,
/// environment), never a repository's or a workspace's (§ External focus
/// commands, "Scope").
pub fn host_navigation_config() -> Result<MultiplexerNavigation, String> {
    let paths = config_core::paths::Paths {
        repo: None,
        repo_user: None,
        cli_config: None,
        ..config_core::paths::discover_paths(None)
    };
    let resolved = config_core::load_all(&paths, None).map_err(|error| error.to_string())?;
    ah_config_types::multiplexer_navigation::from_host_json(&resolved.json)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    fn target() -> NavigationTarget {
        NavigationTarget {
            session_id: "s-1".to_string(),
            session_name: Some("fix login".to_string()),
            pane: PaneRecord {
                host: Some("build-host".to_string()),
                window_id: Some("@3".to_string()),
                pane: Some("%7".to_string()),
                ..PaneRecord::default()
            },
        }
    }

    /// Every placeholder is filled in place; an element whose placeholder
    /// has no value is dropped, not passed empty; a value with spaces or
    /// shell syntax stays one argument; braces that name no placeholder stay.
    #[test]
    fn substitution_fills_and_drops_elements() {
        let values = target().placeholders(Some("viewer-host"));
        let out = substitute(
            &argv(&[
                "focus",
                "--host={host}",
                "{window_id}.{pane}",
                "{mux_session}",
                "--window={window}",
                "{session_name}",
                "{local_host}",
                "{not-a-placeholder}",
                ";",
            ]),
            &values,
        );
        assert_eq!(
            out,
            argv(&[
                "focus",
                "--host=build-host",
                "@3.%7",
                "fix login",
                "viewer-host",
                "{not-a-placeholder}",
                ";",
            ])
        );
        assert!(!out.iter().any(String::is_empty));
    }

    /// A program element whose placeholder has no value drops the whole
    /// command; the next argument never becomes the program.
    #[test]
    fn an_unfilled_program_placeholder_drops_the_command() {
        let values = BTreeMap::from([("pane", "%3".to_string())]);
        assert!(substitute(&argv(&["{host}", "rm", "{pane}"]), &values).is_empty());
        assert!(matches!(
            run_command(&[], Duration::from_secs(1)),
            CommandOutcome::NotStarted(_)
        ));
    }

    #[test]
    fn a_record_is_complete_with_its_host_window_and_pane() {
        assert!(target().pane.is_complete());
        let mut partial = PaneRecord {
            host: Some("h".to_string()),
            ..PaneRecord::default()
        };
        assert!(!partial.is_complete());
        partial.fill_from(PaneRecord {
            host: Some("other".to_string()),
            window_id: Some("@1".to_string()),
            pane: Some("%2".to_string()),
            ..PaneRecord::default()
        });
        assert_eq!(partial.host.as_deref(), Some("h"));
        assert!(partial.is_complete());
    }
}
