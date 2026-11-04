// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah health fix-accessibility` and `ah health fix-screen-recording` (GA8,
//! HLTH-AREQ2; `specs/CLI/repo.md` § "ah health fix-accessibility").
//!
//! One implementation, [`run_fix`], over the [`GrantService`] seam: the
//! Accessibility and Screen Recording commands differ only in the [`Grant`].
//! The fix explains first, asks `[y/N]` on a terminal (unless `--yes`), and asks
//! the daemon to raise the OS prompt, so the OS attributes the grant to Agent
//! Harbor. It never runs `sudo`, `osascript` or `tccutil`, never edits the TCC
//! database, and refuses to run as root, where the grant would attach to root.
//!
//! The result is the spec's JSON and exit status: `0` when the grant is present
//! (or the grant does not exist here), `1` when the user still has to act, a
//! request failed, or nothing was requested (`--dry-run`, no terminal), and `2`
//! for invalid arguments (clap).

use std::io::{BufRead as _, IsTerminal as _, Write as _};
use std::time::Duration;

use ah_core::desktop_input::{Grant, GrantSnapshot, GrantState, RequestOutcome};
use serde::Serialize;

use super::grants::{GrantRead, GrantService};

/// Whether the command may change anything: `Apply` asks and requests; `Explain`
/// describes the change and makes none (`--dry-run`, or no terminal without
/// `--yes`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Apply,
    Explain,
}

/// The mode a run gets from its flags and the terminal it has.
pub fn mode_for(dry_run: bool, yes: bool) -> Mode {
    let terminal = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    if dry_run || (!terminal && !yes) {
        Mode::Explain
    } else {
        Mode::Apply
    }
}

/// The options both grant commands take.
#[derive(clap::Args, Debug, Clone)]
pub struct FixGrantArgs {
    /// Explain what would be requested and request nothing
    #[arg(long, conflicts_with = "yes")]
    pub dry_run: bool,

    /// Emit the result as JSON (the explanations go to stderr)
    #[arg(long)]
    pub json: bool,

    /// Raise the request without asking and without a terminal
    #[arg(long)]
    pub yes: bool,

    /// Never open the System Settings pane
    #[arg(long)]
    pub no_open_settings: bool,
}

/// The conversation with the operator: what is said, and the `[y/N]` answers.
pub trait Operator {
    /// Tell the operator something.
    fn say(&mut self, text: &str);
    /// Ask a yes-or-no question; `true` only for an explicit yes.
    fn confirm(&mut self, question: &str) -> bool;
}

/// The operator at a terminal. `to_stderr` keeps stdout for the JSON.
pub struct TerminalOperator {
    pub to_stderr: bool,
}

impl Operator for TerminalOperator {
    fn say(&mut self, text: &str) {
        if self.to_stderr {
            eprintln!("{text}");
        } else {
            println!("{text}");
        }
    }

    fn confirm(&mut self, question: &str) -> bool {
        let mut out: Box<dyn std::io::Write> = if self.to_stderr {
            Box::new(std::io::stderr())
        } else {
            Box::new(std::io::stdout())
        };
        let _ = write!(out, "{question}");
        let _ = out.flush();
        let mut answer = String::new();
        if std::io::stdin().lock().read_line(&mut answer).is_err() {
            return false;
        }
        matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
    }
}

/// The outcome of a fix (`outcome` in the JSON).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    /// The grant is present after the run.
    Granted,
    /// The grant was present before the run; nothing was requested.
    AlreadyGranted,
    /// The user has to act (answer the dialog, switch the entry on), or nothing
    /// was requested.
    NeedsUserAction,
    /// The request could not be made.
    Failed,
    /// This platform has no such grant.
    NotApplicable,
}

impl Outcome {
    /// `0` for the outcomes where nothing is left to do, `1` otherwise.
    pub fn exit_code(self) -> i32 {
        match self {
            Outcome::Granted | Outcome::AlreadyGranted | Outcome::NotApplicable => 0,
            Outcome::NeedsUserAction | Outcome::Failed => 1,
        }
    }
}

/// What became of one change (`changes[].outcome` in the JSON).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ChangeOutcome {
    Done,
    Declined,
    Failed,
    Skipped,
}

/// One change the fix considered (`changes[]` in the JSON).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Change {
    /// `raise-accessibility-prompt`, `raise-screen-recording-prompt`,
    /// `open-settings-pane`, or `restart-daemon` for `fix-daemon`.
    pub action: &'static str,
    pub outcome: ChangeOutcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl Change {
    /// A change with an outcome and, when there is one, why.
    pub fn new(action: &'static str, outcome: ChangeOutcome, detail: Option<String>) -> Self {
        Self {
            action,
            outcome,
            detail,
        }
    }
}

/// The result of `ah health fix-accessibility` and `fix-screen-recording`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GrantFixReport {
    pub grant: &'static str,
    pub applicable: bool,
    /// `granted`, `denied`, `not-determined`, `not-applicable`, or `unknown`.
    pub before: &'static str,
    pub after: &'static str,
    pub outcome: Outcome,
    pub holder: Option<String>,
    pub restart_required: bool,
    pub changes: Vec<Change>,
    pub next_steps: Vec<String>,
}

impl GrantFixReport {
    fn new(grant: Grant) -> Self {
        Self {
            grant: grant.as_str(),
            applicable: true,
            before: "unknown",
            after: "unknown",
            outcome: Outcome::NeedsUserAction,
            holder: None,
            restart_required: false,
            changes: Vec::new(),
            next_steps: Vec::new(),
        }
    }

    /// The process exit status (`0` or `1`; `2` is clap's).
    pub fn exit_code(&self) -> i32 {
        self.outcome.exit_code()
    }
}

/// The name of a grant state for the JSON, `unknown` when no answer came.
pub fn state_name(state: Option<GrantState>) -> &'static str {
    match state {
        Some(GrantState::Granted) => "granted",
        Some(GrantState::Denied) => "denied",
        Some(GrantState::NotDetermined) => "not-determined",
        Some(GrantState::NotApplicable) => "not-applicable",
        None => "unknown",
    }
}

/// The grant's name in a sentence.
pub fn title(grant: Grant) -> &'static str {
    match grant {
        Grant::Accessibility => "Accessibility",
        Grant::ScreenRecording => "Screen Recording",
    }
}

/// The change that raises the prompt for `grant`.
pub fn raise_action(grant: Grant) -> &'static str {
    match grant {
        Grant::Accessibility => "raise-accessibility-prompt",
        Grant::ScreenRecording => "raise-screen-recording-prompt",
    }
}

fn state_of(snapshot: &GrantSnapshot, grant: Grant) -> GrantState {
    match grant {
        Grant::Accessibility => snapshot.accessibility,
        Grant::ScreenRecording => snapshot.screen_recording,
    }
}

/// What the operator does next, for a grant still missing. Names Agent Harbor
/// and never a terminal.
fn next_steps(grant: Grant, eligible: bool, read: &GrantRead) -> Vec<String> {
    let fix = grant.fix_command();
    if !eligible {
        return vec![format!(
            "The Agent Harbor daemon is not eligible to hold this grant. Run `ah health fix-daemon`, then `{fix}` again."
        )];
    }
    match read {
        GrantRead::Snapshot(_) => match grant {
            Grant::Accessibility => vec![
                "Switch on Agent Harbor in System Settings → Privacy & Security → Accessibility.".to_string(),
                format!("Then run `{fix}` again to check."),
            ],
            Grant::ScreenRecording => vec![
                "Switch on Agent Harbor in System Settings → Privacy & Security → Screen Recording.".to_string(),
                "Screen Recording applies after Agent Harbor restarts: run `ah health fix-daemon`, then `ah health fix-screen-recording` to check.".to_string(),
            ],
        },
        GrantRead::NotRunning | GrantRead::Unreachable(_) | GrantRead::NotApplicable => vec![format!(
            "Run `ah health fix-daemon` to start the Agent Harbor daemon, then `{fix}` again."
        )],
    }
}

/// Run the fix for `grant`. The steps are the spec's, in order:
///
/// 1. not applicable here: say so and stop;
/// 2. read the daemon's grant (starting the daemon first, in `Apply` mode, when
///    it is not running);
/// 3. granted already: stop, with no request (idempotence);
/// 4. an ineligible daemon, or an unreachable one: stop and point to `fix-daemon`;
/// 5. `Explain`: describe the request and stop;
/// 6. confirm (unless `yes`), then ask the daemon for the prompt;
/// 7. when the OS will not show the prompt again, open the Settings pane (once,
///    unless `open_settings` is false);
/// 8. re-read the grant once, after two seconds, and report.
pub async fn run_fix(
    grant: Grant,
    service: &dyn GrantService,
    mode: Mode,
    yes: bool,
    open_settings: bool,
    operator: &mut dyn Operator,
) -> GrantFixReport {
    let mut report = GrantFixReport::new(grant);
    if !service.applicable() {
        report.applicable = false;
        report.outcome = Outcome::NotApplicable;
        report.after = "not-applicable";
        report.before = "not-applicable";
        operator.say(&format!(
            "{} needs no grant on this platform; nothing to do.",
            title(grant)
        ));
        return report;
    }

    let mut read = service.read().await;
    if mode == Mode::Apply && !matches!(read, GrantRead::Snapshot(_)) {
        if let Err(error) = service.start_daemon().await {
            return refuse(
                grant,
                report,
                operator,
                format!("the Agent Harbor daemon could not be started: {error}"),
                vec!["Run `ah health fix-daemon` and read its output.".to_string()],
            );
        }
        read = service.read().await;
    }
    report.before = state_name(read.state(grant));

    let snapshot = match &read {
        GrantRead::Snapshot(snapshot) => snapshot.clone(),
        GrantRead::NotRunning => {
            report.next_steps = next_steps(grant, true, &read);
            operator.say(
                "The Agent Harbor daemon is not running. Run `ah health fix-daemon` to start it.",
            );
            return report;
        }
        GrantRead::Unreachable(detail) => {
            let steps = next_steps(grant, true, &read);
            return refuse(
                grant,
                report,
                operator,
                format!("the Agent Harbor daemon does not answer ({detail})"),
                steps,
            );
        }
        GrantRead::NotApplicable => unreachable!("the applicable check returned above"),
    };
    report.holder = Some(snapshot.holder.clone());

    if state_of(&snapshot, grant) == GrantState::Granted {
        report.after = "granted";
        report.outcome = Outcome::AlreadyGranted;
        operator.say(&format!(
            "{}: Agent Harbor already has this permission; nothing to do.",
            title(grant)
        ));
        return report;
    }

    if !snapshot.eligible {
        let steps = next_steps(grant, false, &read);
        return refuse(
            grant,
            report,
            operator,
            "the Agent Harbor daemon is not eligible to hold the grant".to_string(),
            steps,
        );
    }

    if mode == Mode::Explain {
        report.changes.push(Change::new(
            raise_action(grant),
            ChangeOutcome::Skipped,
            Some(
                "no request is made: this is a dry run, or there is no terminal without --yes"
                    .to_string(),
            ),
        ));
        report.outcome = Outcome::NeedsUserAction;
        report.next_steps = next_steps(grant, true, &read);
        operator.say(&format!(
            "No request is made (dry run, or no terminal). The fix would ask Agent Harbor's daemon to raise the {} prompt.",
            title(grant)
        ));
        return report;
    }

    if !yes {
        let question = format!(
            "Ask Agent Harbor's daemon to raise the {} prompt? [y/N] ",
            title(grant)
        );
        if !operator.confirm(&question) {
            report.changes.push(Change::new(
                raise_action(grant),
                ChangeOutcome::Declined,
                None,
            ));
            report.outcome = Outcome::NeedsUserAction;
            report.next_steps = next_steps(grant, true, &read);
            operator.say("Nothing was requested.");
            return report;
        }
    }

    let mut prompt_raised = false;
    let mut suppressed = false;
    match service.request(grant).await {
        Err(error) => {
            return refuse(
                grant,
                report,
                operator,
                format!("the request to the daemon failed: {error}"),
                vec![format!(
                    "Run `{}` again once the daemon answers.",
                    grant.fix_command()
                )],
            );
        }
        Ok(RequestOutcome::AlreadyGranted) => {
            operator.say(&format!("{}: the grant is now present.", title(grant)));
        }
        Ok(RequestOutcome::PromptRaised) => {
            prompt_raised = true;
            report.changes.push(Change::new(raise_action(grant), ChangeOutcome::Done, None));
            operator.say(&format!(
                "The {} prompt was raised for Agent Harbor. Answer it, or switch Agent Harbor on in System Settings.",
                title(grant)
            ));
        }
        Ok(RequestOutcome::OsSuppressed) => {
            suppressed = true;
            report.changes.push(Change::new(
                raise_action(grant),
                ChangeOutcome::Done,
                Some("already asked; the OS does not show its prompt again".to_string()),
            ));
        }
        Ok(RequestOutcome::NotApplicable) => {
            report.changes.push(Change::new(
                raise_action(grant),
                ChangeOutcome::Failed,
                Some("the daemon reports no such grant on this platform".to_string()),
            ));
            report.outcome = Outcome::Failed;
            return report;
        }
        Ok(RequestOutcome::Failed) => {
            return refuse(
                grant,
                report,
                operator,
                "the OS refused the request".to_string(),
                vec![
                    "Switch Agent Harbor on in System Settings, then run the command again."
                        .to_string(),
                ],
            );
        }
    }

    if suppressed {
        if open_settings {
            match service.open_settings(grant) {
                Ok(()) => {
                    report.changes.push(Change::new(
                        "open-settings-pane",
                        ChangeOutcome::Done,
                        None,
                    ));
                    operator.say(&format!(
                        "Opened System Settings at {} → Agent Harbor.",
                        title(grant)
                    ));
                }
                Err(error) => report.changes.push(Change::new(
                    "open-settings-pane",
                    ChangeOutcome::Failed,
                    Some(error),
                )),
            }
        } else {
            report.changes.push(Change::new(
                "open-settings-pane",
                ChangeOutcome::Skipped,
                Some("--no-open-settings".to_string()),
            ));
        }
    }

    if prompt_raised {
        // The OS answers asynchronously: one re-read after a pause, not a poll.
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    let after = service.read().await;
    report.after = state_name(after.state(grant));
    match &after {
        GrantRead::Snapshot(snapshot) if state_of(snapshot, grant) == GrantState::Granted => {
            report.outcome = Outcome::Granted;
            // Screen Recording takes effect for the process that asked, which
            // is the daemon, only after it restarts.
            report.restart_required = grant == Grant::ScreenRecording;
            operator.say(&format!(
                "{}: granted to Agent Harbor.{}",
                title(grant),
                if report.restart_required {
                    " Restart the Agent Harbor daemon (`ah health fix-daemon`) for it to apply."
                } else {
                    ""
                }
            ));
        }
        other => {
            report.outcome = Outcome::NeedsUserAction;
            let eligible = matches!(other, GrantRead::Snapshot(snapshot) if snapshot.eligible);
            report.next_steps = next_steps(grant, eligible, other);
            operator.say(&format!(
                "{}: not granted yet. Next: {}",
                title(grant),
                report.next_steps.join(" ")
            ));
        }
    }
    report
}

/// Stop with a failure: say why, and what to do next.
fn refuse(
    grant: Grant,
    mut report: GrantFixReport,
    operator: &mut dyn Operator,
    message: String,
    next_steps: Vec<String>,
) -> GrantFixReport {
    operator.say(&format!("{}: {message}.", title(grant)));
    report.outcome = Outcome::Failed;
    report.next_steps = next_steps;
    report
}

/// Whether the effective user is root. A fix run as root would attach the
/// grant to root, so the macOS command refuses (`specs/CLI/repo.md`, "No
/// escalation").
#[cfg(unix)]
pub fn effective_uid_is_root() -> bool {
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    unsafe { libc::geteuid() == 0 }
}

#[cfg(not(unix))]
pub fn effective_uid_is_root() -> bool {
    false
}

/// `ah health fix-accessibility` / `fix-screen-recording`: runs the fix and
/// prints its report. Returns the exit status.
///
/// # Errors
/// The JSON report cannot be encoded.
pub async fn run_command(grant: Grant, args: &FixGrantArgs) -> anyhow::Result<i32> {
    if cfg!(target_os = "macos") && effective_uid_is_root() {
        eprintln!(
            "`{}` refuses to run as root: the grant would attach to root, not to Agent Harbor. Run it as your own user.",
            grant.fix_command()
        );
        return Ok(1);
    }
    let pid_file = crate::daemon::resolve_active_pid_file_path();
    let control_sock = crate::daemon::resolve_control_socket_path(None);
    let service = super::grants::grant_service_for_process(&pid_file, &control_sock);
    let mut operator = TerminalOperator {
        to_stderr: args.json,
    };
    let report = run_fix(
        grant,
        service.as_ref(),
        mode_for(args.dry_run, args.yes),
        args.yes,
        !args.no_open_settings,
        &mut operator,
    )
    .await;
    if args.json {
        #[allow(clippy::disallowed_methods)] // JSON output on stdout by design
        {
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
    }
    Ok(report.exit_code())
}
