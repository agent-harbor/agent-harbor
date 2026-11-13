// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The version probe's screen-only checks (Live-Upgrades.md § Versions no
//! declaration covers, OD-20), which need a terminal and the measured idle
//! prompt and nothing else:
//!
//! - a turn ends at the declaration's idle prompt, with the scripted reply on
//!   the screen;
//! - the agent quits (and prints how to resume the conversation);
//! - a resume with that id shows the earlier reply and waits at the idle prompt;
//! - with the mock's request log, one model request of the resumed agent holds
//!   both the first turn's prompt and the next one typed (the history was sent
//!   to the model, not only drawn).
//!
//! - with a turn-end marker, the agent's own turn-end signal (its hook) fired.
//!
//! The relay check (the tool as a relay child) is the scenario driver's other
//! half.

use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::probe_mock::RequestLog;
use crate::probe_tmux::PrivateTmux;
use crate::record::Ui;
use crate::screen::{PromptFrame, classify_screen};

/// What the scenario types for the first turn the checks drive. It is distinctive
/// so that finding it in a later model request means the history was sent.
pub const FIRST_PROMPT: &str = "probe turn one";

/// What is typed after the resume, a turn that sends the history to the model.
pub const SECOND_PROMPT: &str = "probe turn two";

/// The pause between the text and its Enter: codex reads a burst of characters
/// ending in Enter as a paste (`idle-prompts.md`).
const ENTER_DELAY: Duration = Duration::from_secs(1);

/// How often the screen is read while waiting for it to change.
const POLL: Duration = Duration::from_millis(100);

/// How long a screen must keep showing what is waited for. The agents draw the
/// composer while a turn still runs and again once it is done, so one sighting
/// of the prompt with the reply is not yet the end of the turn.
const SETTLE: Duration = Duration::from_millis(1000);

/// The shortest conversation id taken from a quit message: every agent's is a
/// UUID or `ses_…` token, and a shorter word after the marker (`--resume to …`
/// in a tip) is not one.
const MIN_ID_LEN: usize = 8;

/// The file a turn-end hook writes to, and what its line says when the agent's
/// own turn-end signal fired (the hook is wired by `prepare_agent_lab`).
#[derive(Clone, Debug)]
pub struct TurnEndMarker {
    pub path: PathBuf,
    /// Text a line of the file holds when the turn ended: another edge's line
    /// (a turn start) or another turn's (codex also notifies for its own title
    /// request) does not hold it.
    pub expect: String,
}

impl TurnEndMarker {
    /// Whether the marker has a line that says the turn ended.
    pub fn fired(&self) -> bool {
        std::fs::read_to_string(&self.path)
            .is_ok_and(|text| text.lines().any(|line| line.contains(&self.expect)))
    }
}

/// What ends the agent at its idle prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuitSteps {
    /// A command typed and submitted (`/exit`).
    Text(String),
    /// Keys sent one after the other (`C-c` twice for agy).
    Keys(Vec<String>),
}

/// One agent, set up to run the scenario: how to start and resume it, what its
/// idle prompt is, how it quits and how a resume names the conversation.
#[derive(Clone, Debug)]
pub struct LabSession {
    /// The command line that starts the agent.
    pub launch: Vec<String>,
    /// The command line that resumes a conversation: `{exe}` is the executable
    /// being probed and `{id}` the conversation the quit printed.
    pub resume_template: String,
    /// The text just before the conversation id in what the agent prints when
    /// it quits (`--resume `, `-s `).
    pub resume_id_after: String,
    pub env: Vec<(String, String)>,
    pub cwd: PathBuf,
    /// The executable under probe, which `{exe}` stands for.
    pub executable: PathBuf,
    pub idle_prompt: String,
    pub prompt_frame: PromptFrame,
    pub quit: QuitSteps,
    /// The text the scenario's answer puts on the screen.
    pub reply: String,
    /// The mock's request log. `None` leaves the history check unmade.
    pub request_log: Option<RequestLog>,
    /// The turn-end hook's marker. `None` leaves that check unmade.
    pub turn_end: Option<TurnEndMarker>,
    /// How long each wait for the screen (a first draw, a quit) may take.
    pub ready_timeout: Duration,
}

/// What the screen showed in the three checks. Each is independent evidence: a
/// later check that needs an earlier one's result (a resume needs the id the quit
/// printed) is `false` when that did not happen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScreenObservation {
    /// After the turn the screen shows the reply and the idle prompt.
    pub turn_ends_at_idle: bool,
    /// The quit ended the process with status 0.
    pub quit_exits: bool,
    /// The resumed agent shows the reply of the first run at its idle prompt.
    pub resume_shows_reply: bool,
    /// After the resume, one model request held the first turn's prompt and the
    /// second prompt typed. `None` when the check was not made: the session has
    /// no request log, or the resume did not show the first reply, so no second
    /// prompt was typed.
    pub resume_history_sent: Option<bool>,
    /// The agent's own turn-end signal fired for the first turn. `None` when the
    /// session has no marker (the agent's hook cannot be exercised on this lab).
    pub turn_end_fired: Option<bool>,
}

/// Runs the screen-only checks. An `Err` is a host that could not run the
/// terminal (no tmux, no process slot), never a verdict on the agent.
pub fn run_screen_checks(session: &LabSession) -> io::Result<ScreenObservation> {
    let mut observed = ScreenObservation {
        turn_ends_at_idle: false,
        quit_exits: false,
        resume_shows_reply: false,
        resume_history_sent: None,
        turn_end_fired: None,
    };
    let terminal = PrivateTmux::start(&session.cwd, &session.env, &session.launch)?;
    if !wait_for_screen(&terminal, session, |screen| is_idle(session, screen))? {
        return Ok(observed);
    }
    terminal.send_text(FIRST_PROMPT)?;
    std::thread::sleep(ENTER_DELAY);
    terminal.send_key("Enter")?;
    observed.turn_ends_at_idle = wait_for_screen(&terminal, session, |screen| {
        screen.contains(&session.reply) && is_idle(session, screen)
    })?;
    // The hook is a separate signal from the screen: it is read whether or not
    // the screen reached the idle prompt, and waited for only when it did (a
    // turn that never ended has no end to report).
    if let Some(marker) = &session.turn_end {
        observed.turn_end_fired = Some(if observed.turn_ends_at_idle {
            wait_until(session.ready_timeout, || Ok(marker.fired()))?
        } else {
            marker.fired()
        });
    }
    if !observed.turn_ends_at_idle {
        return Ok(observed);
    }

    match &session.quit {
        QuitSteps::Text(text) => {
            terminal.send_text(text)?;
            std::thread::sleep(ENTER_DELAY);
            terminal.send_key("Enter")?;
        }
        QuitSteps::Keys(keys) => {
            for key in keys {
                terminal.send_key(key)?;
                std::thread::sleep(ENTER_DELAY);
            }
        }
    }
    // Any exit ends the wait, so an agent that crashes on quit fails at once
    // instead of after the full timeout; only status 0 is a clean quit.
    let mut status = None;
    wait_until(session.ready_timeout, || {
        status = terminal.exit_status()?;
        Ok(status.is_some())
    })?;
    observed.quit_exits = status == Some(0);
    if !observed.quit_exits {
        return Ok(observed);
    }
    let Some(id) = conversation_id(&terminal.scrollback()?, &session.resume_id_after) else {
        return Ok(observed);
    };
    drop(terminal);

    // What the mock logged up to here was the first run's: the resumed agent's
    // requests are what comes after.
    let mark = session.request_log.as_ref().map(RequestLog::mark);
    let resumed = PrivateTmux::start(&session.cwd, &session.env, &resume_argv(session, &id))?;
    observed.resume_shows_reply = wait_for_screen(&resumed, session, |screen| {
        screen.contains(&session.reply) && is_idle(session, screen)
    })?;
    if let (Some(log), Some(mark), true) = (&session.request_log, mark, observed.resume_shows_reply)
    {
        observed.resume_history_sent = Some(history_reaches_model(&resumed, session, log, mark)?);
    }
    Ok(observed)
}

/// How far the sub-agent check's turn got ([`run_sub_agent_turn`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubAgentTurn {
    /// The agent never drew its idle prompt: nothing was typed.
    NeverIdle,
    /// The prompt was typed and the screen never showed the reply at the idle
    /// prompt: the turn that launches the sub-agent did not end in time.
    NoReply,
    /// The turn ended and the caller's `done` never held in time: no task
    /// notified.
    NoNotification,
    /// The turn ended and `done` held.
    Ran,
}

/// Runs one turn for the sub-agent check (Live-Upgrades.md § Versions no
/// declaration covers, "The sub-agent check"): starts the agent, types
/// `prompt` at its idle prompt, waits for the screen to show `reply` at the
/// idle prompt (the turn that launched the sub-agent ended) and then for
/// `done` (what the caller reads the sub-agent's end from), and quits the
/// agent, so it writes nothing more while the caller reads its transcripts.
/// An `Err` is a host that could not run the terminal.
pub fn run_sub_agent_turn(
    session: &LabSession,
    prompt: &str,
    reply: &str,
    mut done: impl FnMut() -> io::Result<bool>,
) -> io::Result<SubAgentTurn> {
    let terminal = PrivateTmux::start(&session.cwd, &session.env, &session.launch)?;
    if !wait_for_screen(&terminal, session, |screen| is_idle(session, screen))? {
        return Ok(SubAgentTurn::NeverIdle);
    }
    terminal.send_text(prompt)?;
    std::thread::sleep(ENTER_DELAY);
    terminal.send_key("Enter")?;
    let reached = if !wait_for_screen(&terminal, session, |screen| {
        screen.contains(reply) && is_idle(session, screen)
    })? {
        SubAgentTurn::NoReply
    } else if !wait_until(session.ready_timeout, &mut done)? {
        SubAgentTurn::NoNotification
    } else {
        SubAgentTurn::Ran
    };
    // Whether the agent quits cleanly is the screen checks' business: a quit
    // that fails here changes nothing in what the turn showed, and the
    // terminal (and so the agent) ends when it is dropped.
    if let QuitSteps::Text(text) = &session.quit {
        let quit = terminal.send_text(text).and_then(|()| {
            std::thread::sleep(ENTER_DELAY);
            terminal.send_key("Enter")
        });
        if quit.is_ok() {
            let _ = wait_until(session.ready_timeout, || {
                Ok(terminal.exit_status()?.is_some())
            });
        }
    }
    Ok(reached)
}

/// Types the second prompt into the resumed agent and waits for the mock to log
/// one request that holds both prompts. An agent that drew the earlier turn
/// but starts a new conversation sends the second prompt alone.
fn history_reaches_model(
    terminal: &PrivateTmux,
    session: &LabSession,
    log: &RequestLog,
    mark: u64,
) -> io::Result<bool> {
    terminal.send_text(SECOND_PROMPT)?;
    std::thread::sleep(ENTER_DELAY);
    terminal.send_key("Enter")?;
    // The first prompt must be in the very request that carries the second: an
    // agent that sent them apart did not send the history.
    wait_until(session.ready_timeout, || {
        log.mentions_since(mark, &[FIRST_PROMPT, SECOND_PROMPT])
    })
}

/// Whether `screen` is the agent's measured idle prompt. The question
/// recognizer is the recorder's, not the probe's, so it is assumed blind
/// (`question_on_screen == false`), the strictest reading.
fn is_idle(session: &LabSession, screen: &str) -> bool {
    classify_screen(screen, &session.idle_prompt, session.prompt_frame, false) == Ui::IdlePrompt
}

fn wait_for_screen(
    terminal: &PrivateTmux,
    session: &LabSession,
    mut wanted: impl FnMut(&str) -> bool,
) -> io::Result<bool> {
    let mut holding_since: Option<Instant> = None;
    wait_until(session.ready_timeout, || {
        if !wanted(&terminal.screen()?) {
            holding_since = None;
            return Ok(false);
        }
        Ok(holding_since.get_or_insert_with(Instant::now).elapsed() >= SETTLE)
    })
}

/// Polls `done` until it holds or `timeout` passes.
fn wait_until(timeout: Duration, mut done: impl FnMut() -> io::Result<bool>) -> io::Result<bool> {
    let deadline = Instant::now() + timeout;
    loop {
        if done()? {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
        std::thread::sleep(POLL);
    }
}

/// The conversation id the agent printed when it quit: the token after the
/// last `after`. An id is one word of letters, digits, `-` and `_`, at least
/// [`MIN_ID_LEN`] long.
fn conversation_id(screen: &str, after: &str) -> Option<String> {
    if after.is_empty() {
        return None;
    }
    let tail = &screen[screen.rfind(after)? + after.len()..];
    let id: String = tail
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .collect();
    (id.len() >= MIN_ID_LEN).then_some(id)
}

/// The resume command line: the template with the executable and the id.
fn resume_argv(session: &LabSession, id: &str) -> Vec<String> {
    session
        .resume_template
        .split_whitespace()
        .map(|word| {
            word.replace("{exe}", &session.executable.display().to_string())
                .replace("{id}", id)
        })
        .collect()
}
