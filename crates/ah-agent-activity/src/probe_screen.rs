// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The version probe's screen-only checks (Live-Upgrades.md § Versions no
//! declaration covers, OD-20), which need a terminal and the measured idle
//! prompt and nothing else:
//!
//! - a turn ends at the declaration's idle prompt, with the scripted reply on
//!   the screen;
//! - the agent quits (and prints how to resume the conversation);
//! - a resume with that id shows the earlier reply and waits at the idle prompt.
//!
//! The hook, relay and mock checks (the turn-end report, the tool as a relay
//! child, the mock having received the earlier turns) are the scenario driver's
//! other half.

use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::probe_tmux::PrivateTmux;
use crate::record::Ui;
use crate::screen::{PromptFrame, classify_screen};

/// What the scenario types for the one turn the checks drive.
const PROMPT_TEXT: &str = "say hi";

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
}

/// Runs the screen-only checks. An `Err` is a host that could not run the
/// terminal (no tmux, no process slot), never a verdict on the agent.
pub fn run_screen_checks(session: &LabSession) -> io::Result<ScreenObservation> {
    let mut observed = ScreenObservation {
        turn_ends_at_idle: false,
        quit_exits: false,
        resume_shows_reply: false,
    };
    let terminal = PrivateTmux::start(&session.cwd, &session.env, &session.launch)?;
    if !wait_for_screen(&terminal, session, |screen| is_idle(session, screen))? {
        return Ok(observed);
    }
    terminal.send_text(PROMPT_TEXT)?;
    std::thread::sleep(ENTER_DELAY);
    terminal.send_key("Enter")?;
    observed.turn_ends_at_idle = wait_for_screen(&terminal, session, |screen| {
        screen.contains(&session.reply) && is_idle(session, screen)
    })?;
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

    let resumed = PrivateTmux::start(&session.cwd, &session.env, &resume_argv(session, &id))?;
    observed.resume_shows_reply = wait_for_screen(&resumed, session, |screen| {
        screen.contains(&session.reply) && is_idle(session, screen)
    })?;
    Ok(observed)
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
