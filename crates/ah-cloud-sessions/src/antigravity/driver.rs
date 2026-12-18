// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The agy conversations behind each Antigravity call: which keys, in which
//! order, and what must be on the screen in between. The screens and keys
//! themselves are the `screen` module's; this module sequences them.
//!
//! Every call that selects a project holds the current-project lock for its
//! whole agy run (`lock` module), and checks agy's footer before it acts,
//! because an agy run by hand does not take the lock.
//!
//! Blocking: call these on a blocking thread.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use ah_process_output::ReliableOutput as _;

use super::lock::{LOCK_FILE, LockError, ProjectLock};
use super::pty::{Pty, PtyError, Spawn, tail};
use super::screen::{self, FollowScreen};

/// How long each kind of wait may take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timeouts {
    /// From starting agy to its footer.
    pub start: Duration,
    /// One step of a view (a list, a tab, a confirmation).
    pub step: Duration,
    /// From sending a prompt to the conversation's id.
    pub launch: Duration,
    /// A follow's look at a conversation.
    pub follow: Duration,
    /// How long the screen must be still to count as drawn.
    pub quiet: Duration,
    /// How long a call waits for the current-project lock.
    pub lock: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            start: Duration::from_secs(90),
            step: Duration::from_secs(30),
            launch: Duration::from_secs(180),
            follow: Duration::from_secs(45),
            quiet: Duration::from_millis(1500),
            lock: Duration::from_secs(600),
        }
    }
}

/// How agy is run.
#[derive(Clone, Debug)]
pub struct AgyConfig {
    /// The agy program.
    pub program: PathBuf,
    /// Variables for agy on top of this process's environment (an account's
    /// `HOME`, for example).
    pub env: Vec<(String, String)>,
    /// The home whose `.gemini` holds the agy login: the lock and the local
    /// conversation records are found there.
    pub agy_home: PathBuf,
    /// Agent Harbor's state directory: transcripts, launched sessions, the
    /// editor stand-in.
    pub state_dir: PathBuf,
    /// Where repositories are read for pushed branches: `<git_base><owner/name>.git`.
    pub git_base: String,
    /// The waits.
    pub timeouts: Timeouts,
}

/// The default `git_base`.
pub const GITHUB_BASE: &str = "https://github.com/";

/// Why an agy call failed. Codes are stable (`ServiceError::Service`).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct AgyError {
    /// The stable code.
    pub code: &'static str,
    /// One actionable sentence (or two).
    pub message: String,
}

fn fail(code: &'static str, message: impl Into<String>) -> AgyError {
    AgyError {
        code,
        message: message.into(),
    }
}

impl From<PtyError> for AgyError {
    fn from(e: PtyError) -> Self {
        let code = match e {
            PtyError::Io(_) => "agy_failed",
            PtyError::Timeout { .. } => "agy_timeout",
            PtyError::Exited { .. } => "agy_exited",
        };
        fail(code, format!("agy --remote-agent: {e}"))
    }
}

impl From<LockError> for AgyError {
    fn from(e: LockError) -> Self {
        let code = match e {
            LockError::Busy { .. } => "project_busy",
            LockError::Io { .. } => "agy_failed",
        };
        fail(code, e.to_string())
    }
}

/// What apply wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectWritten {
    /// The project's name (its id for `--project`).
    pub project: String,
    /// Whether it was created.
    pub created: bool,
    /// Repositories that were attached by this call.
    pub attached: Vec<String>,
}

/// What a follow saw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Followed {
    /// The classified screen.
    pub screen: FollowScreen,
    /// The project in agy's footer.
    pub project: Option<String>,
    /// The end of the screen, for the event's detail.
    pub tail: String,
}

/// The editor stand-in agy runs as `$EDITOR`: it copies the rendered setup
/// script over the file agy opens (its last non-option argument) and
/// records that it did. Typing into a real editor through a pty corrupted
/// the text (Track G, 2026-12-16), so the script is never typed.
const EDITOR_STAND_IN: &str = r#"#!/bin/sh
# Agent Harbor's $EDITOR for agy --remote-agent: writes the rendered
# env-setup.sh into the file agy opens. Written by ah-cloud-sessions.
f=
for a in "$@"; do case "$a" in -*) ;; *) f="$a" ;; esac; done
[ -n "$f" ] && [ -n "$AH_AGY_SETUP_FILE" ] && [ -n "$AH_AGY_EDITOR_MARKER" ] || exit 1
cp "$AH_AGY_SETUP_FILE" "$f" || exit 1
printf '%s\n' "$f" > "$AH_AGY_EDITOR_MARKER"
"#;

/// The agy driver.
#[derive(Clone, Debug)]
pub struct Agy {
    config: AgyConfig,
}

/// One agy run: the pty, and the lock it holds (dropped after the pty, so
/// agy has exited before another call switches projects).
struct Run {
    pty: Option<Pty>,
    _lock: ProjectLock,
    _scratch: tempfile::TempDir,
    setup_file: PathBuf,
    editor_marker: PathBuf,
}

impl Run {
    fn pty(&mut self) -> &mut Pty {
        self.pty.as_mut().expect("the pty is taken only by finish")
    }

    /// Leave agy (it has exited, or is killed, before the lock is
    /// released).
    fn finish(mut self) {
        if let Some(pty) = self.pty.take() {
            pty.close(screen::EXIT_KEYS, Duration::from_secs(3));
        }
    }
}

impl Agy {
    /// A driver for `config`.
    pub fn new(config: AgyConfig) -> Self {
        Self { config }
    }

    /// The configuration.
    pub fn config(&self) -> &AgyConfig {
        &self.config
    }

    fn dir(&self) -> PathBuf {
        self.config.state_dir.join("antigravity")
    }

    /// The lock every agy call of this login takes.
    pub fn lock_path(&self) -> PathBuf {
        self.config.agy_home.join(".gemini").join(LOCK_FILE)
    }

    /// Where agy keeps local conversation records (`<uuid>.pb`; *assumed*
    /// to hold remote conversations too, `conversation_id_from_files`).
    fn conversations_dir(&self) -> PathBuf {
        self.config
            .agy_home
            .join(".gemini")
            .join("antigravity-cli")
            .join("conversations")
    }

    /// Take the lock and start `agy --remote-agent <extra>`, up to its
    /// footer.
    fn start(&self, operation: &str, extra: &[String]) -> Result<Run, AgyError> {
        let lock = ProjectLock::acquire(&self.lock_path(), operation, self.config.timeouts.lock)?;
        let dir = self.dir();
        let io = |what: &str, e: std::io::Error| fail("agy_failed", format!("{what}: {e}"));
        std::fs::create_dir_all(dir.join("tmp"))
            .map_err(|e| io("create the state directory", e))?;
        let editor = dir.join("ah-agy-editor");
        write_executable(&editor, EDITOR_STAND_IN)
            .map_err(|e| io("write the editor stand-in", e))?;
        let scratch = tempfile::Builder::new()
            .prefix("agy-")
            .tempdir_in(dir.join("tmp"))
            .map_err(|e| io("create a scratch directory", e))?;
        let setup_file = scratch.path().join("env-setup.sh");
        let editor_marker = scratch.path().join("editor-wrote");
        let mut args = vec!["--remote-agent".to_string()];
        args.extend(extra.iter().cloned());
        let mut env = self.config.env.clone();
        let editor_s = editor.display().to_string();
        env.push(("EDITOR".into(), editor_s.clone()));
        env.push(("VISUAL".into(), editor_s));
        env.push(("AH_AGY_SETUP_FILE".into(), setup_file.display().to_string()));
        env.push((
            "AH_AGY_EDITOR_MARKER".into(),
            editor_marker.display().to_string(),
        ));
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let slug: String = operation
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .take(48)
            .collect();
        let mut pty = Pty::spawn(&Spawn {
            program: self.config.program.clone(),
            args,
            env,
            cwd: Some(scratch.path().to_path_buf()),
            transcript: Some(dir.join("transcripts").join(format!("{stamp}-{slug}.log"))),
        })?;
        self.reach_footer(&mut pty)?;
        Ok(Run {
            pty: Some(pty),
            _lock: lock,
            _scratch: scratch,
            setup_file,
            editor_marker,
        })
    }

    /// Wait for agy's footer, dismissing its start screen as Track G did
    /// (Enter, then Escape, once the start screen is drawn and still); a
    /// sign-in, a GitHub connection prompt or the day's environment time
    /// ends the call with its actionable error.
    fn reach_footer(&self, pty: &mut Pty) -> Result<(), AgyError> {
        let t = self.config.timeouts;
        let ready = |s: &str| blocking_prompt(s).is_some() || screen::footer_project(s).is_some();
        // Something drawn, then still: the start screen (or the footer).
        pty.wait_for("agy's start screen", t.start, |s| {
            (!s.trim().is_empty()).then_some(())
        })?;
        let drawn = pty.settle(t.quiet, t.start);
        if !ready(&drawn) {
            pty.send(screen::ENTER)?;
            pty.settle(t.quiet, t.step);
            escape(pty)?;
        }
        pty.wait_for("agy's footer (remote · <project>)", t.start, |s| {
            ready(s).then_some(())
        })?;
        if let Some(err) = blocking_prompt(&pty.screen()) {
            return Err(err);
        }
        Ok(())
    }

    /// Open `/projects` and wait for its list.
    fn open_projects(&self, pty: &mut Pty) -> Result<String, AgyError> {
        pty.mark();
        escape(pty)?;
        pty.send(screen::PROJECTS_COMMAND)?;
        pty.send(screen::ENTER)?;
        Ok(
            pty.wait_for("the /projects list", self.config.timeouts.step, |s| {
                s.contains(screen::NEW_PROJECT_ROW).then(|| s.to_string())
            })?,
        )
    }

    /// Move the selection down until `wanted` holds for the selected row.
    /// `Ok(false)` when the list ended (a row came round again, or the
    /// selection stopped moving) without it.
    fn select(
        &self,
        pty: &mut Pty,
        what: &str,
        wanted: impl Fn(&str) -> bool,
    ) -> Result<bool, AgyError> {
        let t = self.config.timeouts;
        let mut seen = BTreeSet::new();
        for _ in 0..200 {
            let now = pty.settle(Duration::from_millis(200).min(t.quiet), t.step);
            let Some(row) = screen::selected_row(&now) else {
                return Err(fail(
                    "agy_unexpected_screen",
                    format!(
                        "no selected row while looking for {what}; the screen ended: {}",
                        tail(&now)
                    ),
                ));
            };
            if wanted(&row) {
                return Ok(true);
            }
            if !seen.insert(row) {
                return Ok(false);
            }
            pty.send(screen::DOWN)?;
        }
        Ok(false)
    }

    /// Select `project` in an open projects list. `Ok(false)` when absent.
    fn select_project(&self, pty: &mut Pty, project: &str) -> Result<bool, AgyError> {
        let listed = screen::project_rows(&pty.since_mark());
        if !listed.iter().any(|n| n == project) {
            return Ok(false);
        }
        self.select(pty, &format!("project {project}"), |row| {
            screen::row_is_project(row, project)
        })
    }

    /// Make `project` agy's current project, and check the footer says so.
    fn switch_to(&self, pty: &mut Pty, project: &str) -> Result<(), AgyError> {
        let t = self.config.timeouts;
        self.open_projects(pty)?;
        if !self.select_project(pty, project)? {
            escape(pty)?;
            return Err(fail(
                "project_not_found",
                format!(
                    "agy has no remote project {project:?}; apply the environment first \
                     (ah cloud env apply <environment> --service antigravity)"
                ),
            ));
        }
        pty.mark();
        pty.send(screen::ENTER)?;
        pty.wait_for("the project's actions", t.step, |s| {
            s.contains(screen::SWITCH_ACTION).then_some(())
        })?;
        if !self.select(pty, "Switch to project", |r| {
            r.contains(screen::SWITCH_ACTION)
        })? {
            return Err(fail(
                "agy_unexpected_screen",
                "the project's actions have no Switch to project",
            ));
        }
        pty.mark();
        pty.send(screen::ENTER)?;
        pty.wait_for("the switch confirmation", t.step, |s| {
            s.contains(screen::SWITCH_PROMPT).then_some(())
        })?;
        pty.mark();
        pty.send(screen::CONFIRM_SWITCH)?;
        let shown = pty.wait_for("the footer to name the project", t.step, |s| {
            screen::footer_project(s)
        })?;
        check_footer(&shown, project)
    }

    /// Write the project: create it when it does not exist, attach the
    /// declared repositories, and replace its setup script with `script`.
    pub fn apply_project(
        &self,
        project: &str,
        repos: &[String],
        script: &str,
    ) -> Result<ProjectWritten, AgyError> {
        let t = self.config.timeouts;
        let mut run = self.start(&format!("apply project {project}"), &[])?;
        std::fs::write(&run.setup_file, script)
            .map_err(|e| fail("agy_failed", format!("write the setup script: {e}")))?;
        let pty = run.pty();
        self.open_projects(pty)?;
        let created = if self.select_project(pty, project)? {
            pty.mark();
            pty.send(screen::ENTER)?;
            pty.wait_for("the project's actions", t.step, |s| {
                s.contains(screen::EDIT_ACTION).then_some(())
            })?;
            if !self.select(pty, "Edit", |r| r.trim() == screen::EDIT_ACTION)? {
                return Err(fail(
                    "agy_unexpected_screen",
                    "the project's actions have no Edit",
                ));
            }
            pty.mark();
            pty.send(screen::ENTER)?;
            pty.wait_for("the project form", t.step, |s| {
                s.contains(screen::NAME_FIELD).then_some(())
            })?;
            false
        } else {
            if !self.select(pty, "+ New project", |r| {
                r.contains(screen::NEW_PROJECT_ROW)
            })? {
                return Err(fail(
                    "agy_unexpected_screen",
                    "the projects list has no + New project",
                ));
            }
            pty.mark();
            pty.send(screen::ENTER)?;
            pty.wait_for("the new-project form", t.step, |s| {
                s.contains(screen::NAME_FIELD).then_some(())
            })?;
            // The name is prefilled from the working directory: clear it.
            pty.send(&screen::BACKSPACE.repeat(128))?;
            pty.send(project)?;
            true
        };
        // Connections: every declared repository attached.
        pty.mark();
        pty.send(screen::RIGHT)?;
        pty.wait_for("the Connections tab", t.step, |s| {
            s.contains(screen::CONNECTIONS_TAB).then_some(())
        })?;
        let shown = pty.settle(t.quiet, t.step);
        if screen::github_not_connected(&shown)
            || screen::asks_for_github_connection(&shown).is_some()
        {
            escape(pty)?;
            return Err(github_not_connected(project, &shown));
        }
        let rows = screen::repository_rows(&shown);
        let missing: Vec<&String> =
            repos.iter().filter(|r| !rows.iter().any(|(row, _)| row == *r)).collect();
        if !missing.is_empty() {
            escape(pty)?;
            return Err(github_app_missing(project, &missing));
        }
        let mut attached = Vec::new();
        for repo in repos {
            let checked = rows.iter().any(|(row, on)| row == repo && *on);
            if checked {
                continue;
            }
            if !self.select(pty, repo, |r| r.trim_start_matches("[ ]").trim() == repo)? {
                return Err(fail(
                    "agy_unexpected_screen",
                    format!("could not select repository {repo}"),
                ));
            }
            pty.mark();
            pty.send(screen::SPACE)?;
            pty.wait_for(&format!("{repo} to be attached"), t.step, |s| {
                screen::repository_rows(s).iter().any(|(r, on)| r == repo && *on).then_some(())
            })?;
            attached.push(repo.clone());
        }
        // Setup Script: written through the editor stand-in.
        pty.mark();
        pty.send(screen::RIGHT)?;
        pty.wait_for("the Setup Script tab", t.step, |s| {
            screen::OPEN_EDITOR_ROWS.iter().any(|r| s.contains(r)).then_some(())
        })?;
        if !self.select(pty, "Open in editor", |r| {
            screen::OPEN_EDITOR_ROWS.iter().any(|e| r.contains(e))
        })? {
            return Err(fail(
                "agy_unexpected_screen",
                "the Setup Script tab has no editor row",
            ));
        }
        let _ = std::fs::remove_file(&run.editor_marker);
        let marker = run.editor_marker.clone();
        let pty = run.pty();
        pty.mark();
        pty.send(screen::ENTER)?;
        pty.wait_for("agy to run $EDITOR on the setup script", t.step, |_| {
            marker.exists().then_some(())
        })?;
        pty.settle(t.quiet, t.step);
        // Save, and see the project listed.
        pty.mark();
        pty.send(screen::SAVE)?;
        pty.wait_for(&format!("project {project} to be saved"), t.step, |s| {
            screen::project_rows(s).iter().any(|n| n == project).then_some(())
        })?;
        run.finish();
        Ok(ProjectWritten {
            project: project.to_string(),
            created,
            attached,
        })
    }

    /// Switch to `project`, send `prompt` as a new remote conversation, and
    /// answer its id once agy shows it.
    pub fn launch(&self, project: &str, prompt: &str) -> Result<String, AgyError> {
        let t = self.config.timeouts;
        let mut run = self.start(&format!("launch in project {project}"), &[])?;
        let pty = run.pty();
        self.switch_to(pty, project)?;
        let before = list_conversations(&self.conversations_dir());
        pty.mark();
        escape(pty)?;
        pty.send(&screen::bracketed_paste(prompt))?;
        pty.settle(t.quiet, t.step);
        pty.send(screen::ENTER)?;
        let dir = self.conversations_dir();
        let id = pty.wait_for("the remote conversation's id", t.launch, |s| {
            if blocking_prompt(s).is_some() {
                return Some(Err(()));
            }
            screen::conversation_id(s)
                .or_else(|| conversation_id_from_files(&before, &list_conversations(&dir)))
                .map(Ok)
        })?;
        let shown = pty.since_mark();
        let id = match id {
            Ok(id) => id,
            Err(()) => {
                return Err(blocking_prompt(&shown)
                    .unwrap_or_else(|| fail("agy_unexpected_screen", tail(&shown))));
            }
        };
        // The view must still be on the project: another agy switching it
        // would have sent the prompt elsewhere.
        if let Some(now) = screen::footer_project(&pty.settle(t.quiet, t.step)) {
            check_footer(&now, project).map_err(|e| AgyError {
                message: format!(
                    "{} The conversation {id} may have started there.",
                    e.message
                ),
                ..e
            })?;
        }
        run.finish();
        Ok(id)
    }

    /// Open the conversation and read what it shows now.
    pub fn follow(&self, conversation: &str) -> Result<Followed, AgyError> {
        let t = self.config.timeouts;
        // A blocking prompt at start (sign-in, GitHub, environment time)
        // fails the start; `AntigravityService::poll` maps it to a state.
        let mut run = self.start(
            &format!("follow conversation {conversation}"),
            &[format!("--conversation={conversation}")],
        )?;
        run.pty().settle(t.quiet, t.follow);
        let full = run.pty().screen();
        run.finish();
        Ok(Followed {
            screen: screen::classify_follow(&full),
            project: screen::footer_project(&full),
            tail: tail(&full),
        })
    }

    /// Send `message` into the conversation (sent now even when agy would
    /// queue it behind a running turn).
    pub fn send(&self, conversation: &str, message: &str) -> Result<(), AgyError> {
        let t = self.config.timeouts;
        let mut run = self.start(
            &format!("send to conversation {conversation}"),
            &[format!("--conversation={conversation}")],
        )?;
        let pty = run.pty();
        pty.mark();
        pty.send(&screen::bracketed_paste(message))?;
        pty.settle(t.quiet, t.step);
        pty.send(screen::ENTER)?;
        let shown = pty.settle(t.quiet, t.step);
        if shown.contains("to send immediately") {
            pty.send(screen::SEND_QUEUED_NOW)?;
            pty.settle(t.quiet, t.step);
        }
        run.finish();
        Ok(())
    }

    /// Whether `branch` exists in `repo` (`owner/name`), read with
    /// `git ls-remote` from [`AgyConfig::git_base`].
    pub fn branch_pushed(&self, repo: &str, branch: &str) -> Result<Option<String>, AgyError> {
        let url = repo_url(&self.config.git_base, repo);
        let out = Command::new("git")
            .args(["ls-remote", "--exit-code", "--heads", "--", &url])
            .arg(format!("refs/heads/{branch}"))
            .env("GIT_TERMINAL_PROMPT", "0")
            .reliable_output()
            .map_err(|e| fail("git_failed", format!("run git ls-remote: {e}")))?;
        match out.status.code() {
            Some(0) => Ok(String::from_utf8_lossy(&out.stdout)
                .split_whitespace()
                .next()
                .map(str::to_string)),
            Some(2) => Ok(None),
            _ => Err(fail(
                "git_failed",
                format!(
                    "git ls-remote {repo}: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ),
            )),
        }
    }
}

/// The clone URL of `repo` (`owner/name`) under `git_base`.
pub fn repo_url(git_base: &str, repo: &str) -> String {
    format!("{git_base}{repo}.git")
}

/// Escape, then a pause: a key typed right after it would be read as an
/// alt chord (terminals cannot tell ESC `/` from alt+`/`); Track G paused
/// after Escape too.
fn escape(pty: &mut Pty) -> Result<(), PtyError> {
    pty.send(screen::ESCAPE)?;
    std::thread::sleep(ESCAPE_PAUSE);
    Ok(())
}

/// The pause after Escape (agy's and most TUIs' escape timeout is shorter).
const ESCAPE_PAUSE: Duration = Duration::from_millis(250);

/// A prompt that stops agy until a person acts: sign-in, a GitHub
/// connection, the day's environment time.
fn blocking_prompt(screen_text: &str) -> Option<AgyError> {
    if screen::asks_for_sign_in(screen_text) {
        return Some(fail(
            "login_required",
            "agy is not signed in for this account: run `agy` once and sign in with Google \
             (remote agents need Google AI Pro or Ultra on a personal account)",
        ));
    }
    if screen::environment_time_exhausted(screen_text) {
        return Some(fail(
            "environment_time_exhausted",
            "today's remote-agent environment time is used up; it resets at midnight Pacific",
        ));
    }
    if let Some(org) = screen::asks_for_github_connection(screen_text) {
        let org_text = if org.is_empty() {
            "the repository's organization".to_string()
        } else {
            org
        };
        return Some(fail(
            "github_app_missing",
            format!(
                "agy asks to connect GitHub for {org_text}: the {} GitHub App must be installed \
                 there ({}) and GitHub connected in a browser sign-in; then run the command again",
                screen::GITHUB_APP,
                screen::GITHUB_APP_INSTALL_URL
            ),
        ));
    }
    None
}

fn github_not_connected(project: &str, shown: &str) -> AgyError {
    blocking_prompt(shown).unwrap_or_else(|| {
        fail(
            "github_not_connected",
            format!(
                "GitHub is not connected for agy's remote projects (project {project}): connect it \
                 once in a browser (agy /projects → Connections → GitHub, or the Antigravity web \
                 app), then run the command again"
            ),
        )
    })
}

fn github_app_missing(project: &str, missing: &[&String]) -> AgyError {
    let owners: BTreeSet<&str> = missing.iter().filter_map(|r| r.split('/').next()).collect();
    let owners: Vec<&str> = owners.into_iter().collect();
    let repos: Vec<&str> = missing.iter().map(|r| r.as_str()).collect();
    fail(
        "github_app_missing",
        format!(
            "agy cannot attach {} to project {project}: it lists only repositories of owners where \
             the {} GitHub App is installed. An owner of {} installs it at {}, then run \
             `ah cloud env apply` again",
            repos.join(", "),
            screen::GITHUB_APP,
            owners.join(", "),
            screen::GITHUB_APP_INSTALL_URL
        ),
    )
}

fn check_footer(shown: &str, project: &str) -> Result<(), AgyError> {
    if shown == project {
        Ok(())
    } else {
        Err(fail(
            "project_switched",
            format!(
                "agy's current project is {shown:?}, not {project:?}: another agy CLI of this login \
                 switched it (agy CLIs share one current project). Close agy sessions started by hand \
                 and run the command again."
            ),
        ))
    }
}

/// The ids of agy's local conversation records (`<id>.pb`).
fn list_conversations(dir: &Path) -> BTreeSet<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return BTreeSet::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.strip_suffix(".pb").map(str::to_string)
        })
        .filter(|id| screen::is_session_id(id))
        .collect()
}

/// The one conversation record that appeared during a launch (*assumed*
/// fallback when agy shows no id: its local `conversations/<id>.pb`). The
/// lock makes the launch the only Agent Harbor agy call; two new records
/// are ambiguous and answer none.
fn conversation_id_from_files(
    before: &BTreeSet<String>,
    after: &BTreeSet<String>,
) -> Option<String> {
    let mut new = after.difference(before);
    match (new.next(), new.next()) {
        (Some(id), None) => Some(id.clone()),
        _ => None,
    }
}

fn write_executable(path: &Path, text: &str) -> std::io::Result<()> {
    if std::fs::read_to_string(path).is_ok_and(|t| t == text) {
        return Ok(());
    }
    // A uniquely named temporary file renamed over the target: callers on
    // other threads or processes may write it at the same time.
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    std::io::Write::write_all(&mut tmp, text.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o755))?;
    }
    tmp.persist(path).map(|_| ()).map_err(|e| e.error)
}
