// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah session migrate`: convert a native session for another agent and
//! install it where that agent resumes it
//! (`specs/Native-Session-Migration.md` R5, traps T6 and T10).
//!
//! The command is `ah session-file convert` plus placement. It resolves the
//! source with the same code (R1, R2: [`resolve_session_inputs`]), takes the
//! session ID and working directory from the source with the same rules (R3,
//! R4: [`prepare_native_conversion`], which calls
//! `ah_agents::session_identity`), stamps the target agent's installed
//! version, and then, instead of writing to `--output`, installs the result
//! into the target agent's own store and prints the command that resumes it.
//!
//! Live state (R6, R7). Before installing, the command checks whether the
//! source is still held by a running agent
//! ([`ah_agents::agy_session::live_source`]) and reports the source's
//! still-active scheduled and background work (`fidelity.live_state`, from
//! [`ah_agents::agy_session::live_state`]). For a Claude Code target, the
//! items that can be re-created and the ones that were dropped are assembled
//! into one re-arm prompt ([`session_live_state::claude_rearm_prompt`]),
//! which is appended to the printed resume command
//! (`claude --resume <id> '<prompt>'`) and written to `--rearm-prompt-file`.
//! It is never injected into the session file, and Claude Code's
//! `scheduled_tasks.json` is never written. With `--dry-run` the prompt file
//! is not written either: a dry run writes nothing.
//!
//! Verification (R5 `--verify`). Before installing, the exact bytes to be
//! installed are resumed by the installed `claude` with
//! `claude -p --resume <id> --fork-session --no-session-persistence <probe>`
//! ([`session_verify::verify_claude_resume`]): from a temporary copy of the
//! store, in the session's working directory, with the model endpoint
//! pointed at a loopback endpoint in ah, so nothing reaches a model and the
//! operator's Claude Code state is untouched. It passes when `claude` exits
//! successfully and the request it built carries the session's first and
//! last message. A failed verification installs nothing. With `--dry-run`
//! the planned bytes are verified the same way and nothing is installed.
//! After a real install, the installed file is read back and must be
//! byte-identical to the verified bytes.

use std::path::{Path, PathBuf};

use ah_agents::agy_session::live_source::{self as agy_live_source, AgyLiveHolder};
use ah_agents::agy_session::source::AgyDataRoots;
use ah_agents::claude_code::session_store::{self, ClaudeSessionStore};
use ah_agents::claude_code::session_verify::{self, ClaudeVerifyReport, ClaudeVerifyRequest};
use ah_agents::session_identity::{self, ResolvedIdentity};
use ah_agents::session_live_state;
use anyhow::{Context, Result, bail};
use clap::Args;
use serde::Serialize;

use crate::rest_cli::{print_json, write_stdout};
use crate::session_file_cmd::{
    InputScope, NativeReadOptions, NativeSessionConvertResult, PrepareConversionOptions,
    SessionFileAgent, SessionIdentityArgs, SessionSourceArgs, prepare_native_conversion,
    print_identity_warnings, resolve_session_inputs,
};

/// `ah session migrate <SOURCE> --to <AGENT>`.
#[derive(Debug, Clone, Args)]
pub struct SessionMigrateArgs {
    /// The session to migrate: a native session file, or for AntiGravity a
    /// conversation ID, conversations/<id>.db, brain/<id>/ or either
    /// transcript.
    #[arg(value_name = "SOURCE")]
    pub source: PathBuf,
    /// Target agent whose store receives the session. Installing is
    /// supported for claude-code; use `ah session-file convert` to write
    /// other formats to a file.
    #[arg(long = "to", value_enum)]
    pub to: SessionFileAgent,
    /// Source native agent format. Defaults to detection from the reference.
    #[arg(long = "from", value_enum)]
    pub from: Option<SessionFileAgent>,
    #[command(flatten)]
    pub source_args: SessionSourceArgs,
    #[command(flatten)]
    pub identity: SessionIdentityArgs,
    /// Print the installed path, the resume command and the report without
    /// writing anything.
    #[arg(long = "dry-run")]
    pub dry_run: bool,
    /// Before installing, check that the target agent loads the session with
    /// its whole history by running it non-interactively without persisting
    /// anything (Claude Code: `claude -p --resume <id> --fork-session
    /// --no-session-persistence <probe>`, in the session's working directory,
    /// from a temporary copy of the store). ah points claude's model endpoint
    /// at a loopback endpoint of its own, which answers with a fixed reply,
    /// and refuses every other destination through a blocking proxy, so
    /// nothing is sent to a model. It refuses to run when administrator-managed
    /// Claude Code settings could route claude elsewhere; only managed
    /// settings ah cannot read (such as a Windows registry policy that also
    /// sets a proxy) could still do so, and then verification fails and MAY
    /// COST MODEL TOKENS there. A failed verification installs nothing. Works
    /// with --dry-run.
    #[arg(long = "verify")]
    pub verify: bool,
    /// Also write the re-arm prompt (what to re-create of the source's
    /// scheduled work, and what was dropped) to this file. The file is not
    /// written when there is nothing to re-arm or drop, nor with --dry-run.
    /// The prompt is never put into the session file.
    #[arg(long = "rearm-prompt-file", value_name = "PATH")]
    pub rearm_prompt_file: Option<PathBuf>,
    /// Agent version to stamp in the installed session. Defaults to the
    /// installed agent's version (Claude Code: `claude --version` of the
    /// first claude on PATH, the one the printed resume command runs; Codex:
    /// `codex --version` likewise).
    #[arg(long = "target-version", value_name = "VERSION")]
    pub target_version: Option<String>,
}

/// R6's live-source report. `None` in [`SessionMigrateResult`] means not
/// checked (a source agent without a detector).
#[derive(Debug, Clone, Serialize)]
pub struct LiveSourceReport {
    /// The source conversation is still held by a running agent.
    pub live: bool,
    /// What holds it: `agy` processes naming it, held presence locks.
    pub holders: Vec<AgyLiveHolder>,
    /// Presence lock files no process holds (they do not make it live).
    pub stale_presence_locks: Vec<PathBuf>,
    /// R6's fork warning, when live.
    pub warning: Option<String>,
}

/// What happened to `--rearm-prompt-file`.
#[derive(Debug, Clone, Serialize)]
pub struct RearmPromptFileReport {
    pub path: PathBuf,
    /// `false` for a dry run, or when there is no re-arm prompt.
    pub written: bool,
}

/// The result of `ah session migrate`, in text and JSON.
#[derive(Debug, Clone, Serialize)]
pub struct SessionMigrateResult {
    /// Nothing was written.
    pub dry_run: bool,
    /// The session file is in the target store (`false` for a dry run).
    pub installed: bool,
    /// Where the session is (or, for a dry run, would be) installed.
    pub installed_path: PathBuf,
    /// The copy-pasteable command that resumes the installed session.
    pub resume_command: String,
    /// R7's re-arm prompt, also part of `resume_command` when present.
    /// `None` when there is nothing to re-arm or drop (or live state was not
    /// checked; see `fidelity.live_state`).
    pub rearm_prompt: Option<String>,
    /// `--rearm-prompt-file`, when given.
    pub rearm_prompt_file: Option<RearmPromptFileReport>,
    /// R6: whether the source is still live. `None` means not checked.
    pub live_source: Option<LiveSourceReport>,
    /// R5 `--verify`: how the target agent loaded the session. `None` when
    /// `--verify` was not given (a failed verification is an error).
    pub verification: Option<ClaudeVerifyReport>,
    /// The conversion: session ID, cwd, identity sources, fidelity (R8),
    /// target version, checksum. `output` equals `installed_path`.
    #[serde(flatten)]
    pub conversion: NativeSessionConvertResult,
}

/// A store `migrate` can install into.
#[derive(Debug, Clone)]
enum InstallTarget {
    ClaudeCode(ClaudeSessionStore),
}

impl InstallTarget {
    /// The store of `agent` for this process environment.
    fn for_agent(agent: SessionFileAgent) -> Result<Self> {
        match agent {
            SessionFileAgent::ClaudeCode => Ok(Self::ClaudeCode(ClaudeSessionStore::from_env()?)),
            other => bail!(
                "`ah session migrate` installs into claude-code's session store only; {} is not \
                 supported yet. Use `ah session-file convert --to {} --output <path>` to write \
                 the converted file yourself",
                other.as_str(),
                other.as_str()
            ),
        }
    }

    /// Where a session with `identity` goes, refusing an ID already in the
    /// store. Runs before conversion, so a refused migration costs nothing.
    fn place(&self, identity: &ResolvedIdentity) -> Result<PathBuf> {
        match self {
            Self::ClaudeCode(store) => {
                let cwd = required_cwd(identity)?;
                store.ensure_session_id_free(&identity.session_id)?;
                Ok(store.session_path(cwd, &identity.session_id))
            }
        }
    }

    /// Install `bytes` and return the installed path.
    fn install(&self, identity: &ResolvedIdentity, bytes: &[u8]) -> Result<PathBuf> {
        match self {
            Self::ClaudeCode(store) => {
                Ok(store.install(required_cwd(identity)?, &identity.session_id, bytes)?)
            }
        }
    }

    /// R5 `--verify`: the target agent resumes `bytes` with their whole
    /// history.
    async fn verify(
        &self,
        identity: &ResolvedIdentity,
        bytes: &[u8],
    ) -> Result<ClaudeVerifyReport> {
        match self {
            Self::ClaudeCode(_) => Ok(session_verify::verify_claude_resume(ClaudeVerifyRequest {
                session_bytes: bytes,
                session_id: &identity.session_id,
                cwd: required_cwd(identity)?,
            })
            .await?),
        }
    }

    /// The command that resumes the installed session, with R7's re-arm
    /// prompt appended when there is one.
    fn resume_command(
        &self,
        identity: &ResolvedIdentity,
        rearm_prompt: Option<&str>,
    ) -> Result<String> {
        match self {
            Self::ClaudeCode(_) => session_store::claude_resume_command(
                required_cwd(identity)?,
                &identity.session_id,
                rearm_prompt,
            )
            .map_err(|error| {
                anyhow::anyhow!("cannot print the Claude Code resume command: {error}")
            }),
        }
    }
}

/// The resolved cwd. Claude Code keys its store by cwd, so identity
/// resolution has already refused a session without one; this only guards
/// that invariant.
fn required_cwd(identity: &ResolvedIdentity) -> Result<&Path> {
    identity
        .cwd
        .as_deref()
        .context("the migrated session has no working directory; pass --cwd <dir>")
}

impl SessionMigrateArgs {
    pub async fn run(self, json: bool) -> Result<()> {
        let result = self.migrate().await?;
        if json {
            print_json(&result)
        } else {
            write_stdout(format_migrate_result(&result))
        }
    }

    /// Migrate and install (or, with `--dry-run`, only plan) the session.
    pub async fn migrate(&self) -> Result<SessionMigrateResult> {
        let target = InstallTarget::for_agent(self.to)?;
        self.check_rearm_prompt_file()?;

        let mut inputs = resolve_session_inputs(
            &self.source,
            self.from,
            &self.source_args,
            InputScope::OneFile,
        )?;
        if inputs.len() != 1 {
            bail!(
                "{} resolves to {} sessions; `ah session migrate` migrates one",
                self.source.display(),
                inputs.len()
            );
        }
        let input = inputs.remove(0);
        input.warn_if_lossy();
        let overrides = self.identity.overrides();
        let (prepared, planned_path) = prepare_native_conversion(
            &input.path,
            PrepareConversionOptions {
                read: NativeReadOptions {
                    source_agent: input.agent.or(self.from),
                    agy_data_dirs: &self.source_args.agy_data_dirs,
                    agy_database: input.agy_database.as_deref(),
                    sqlite_session_id: None,
                },
                target_agent: self.to,
                identity: &overrides,
                lossy_fallback: input.lossy_fallback.clone(),
                up_to_event_index: None,
                // R7: a re-arm prompt is never injected into the session file.
                message: None,
                target_version: self.target_version.as_deref(),
            },
            |identity| target.place(identity),
        )
        .await?;

        // R6: checked before installing. Never stops the source.
        let live_source = match prepared.from {
            SessionFileAgent::AntiGravity => Some(
                self.detect_live_agy_source(&input.path, prepared.source_session_id.as_deref()),
            ),
            _ => None,
        };
        // R7: the re-arm prompt, for a target that has one.
        let rearm_prompt = match (&target, &prepared.fidelity.live_state) {
            (InstallTarget::ClaudeCode(_), Some(items)) => session_live_state::claude_rearm_prompt(
                source_agent_name(prepared.from),
                items,
                live_source.as_ref().is_some_and(|report| report.live),
            ),
            _ => None,
        };

        // R5 --verify: before installing, so a session that does not load is
        // never installed.
        let verification = if self.verify {
            let report = target.verify(&prepared.identity, &prepared.content.bytes).await.map_err(
                |err| {
                    anyhow::anyhow!(
                        "--verify failed: {err:#}. Nothing was installed{}",
                        if self.dry_run {
                            " (dry run)"
                        } else {
                            "; migrate without --verify to install it anyway"
                        }
                    )
                },
            )?;
            Some(report)
        } else {
            None
        };

        let installed_path = if self.dry_run {
            planned_path
        } else {
            target.install(&prepared.identity, &prepared.content.bytes)?
        };
        if verification.is_some() && !self.dry_run {
            let installed = std::fs::read(&installed_path).with_context(|| {
                format!(
                    "reading back the installed session {}",
                    installed_path.display()
                )
            })?;
            if installed != prepared.content.bytes {
                bail!(
                    "the installed session {} differs from the verified bytes; it was not \
                     verified",
                    installed_path.display()
                );
            }
        }
        print_identity_warnings(&prepared.identity);

        let rearm_prompt_file = match &self.rearm_prompt_file {
            None => None,
            Some(path) => {
                let written = match (&rearm_prompt, self.dry_run) {
                    (Some(prompt), false) => {
                        std::fs::write(path, format!("{prompt}\n")).with_context(|| {
                            format!(
                                "the session was installed at {}, but writing the re-arm prompt \
                                 to {} failed",
                                installed_path.display(),
                                path.display()
                            )
                        })?;
                        true
                    }
                    _ => false,
                };
                Some(RearmPromptFileReport {
                    path: path.clone(),
                    written,
                })
            }
        };
        let resume_command = target.resume_command(&prepared.identity, rearm_prompt.as_deref())?;
        Ok(SessionMigrateResult {
            dry_run: self.dry_run,
            installed: !self.dry_run,
            installed_path: installed_path.clone(),
            resume_command,
            rearm_prompt,
            rearm_prompt_file,
            live_source,
            verification,
            conversion: prepared.into_result(installed_path),
        })
    }

    /// `--rearm-prompt-file` must name a file in an existing directory.
    /// Checked first, so a bad path refuses the migration before anything is
    /// installed (and a dry run predicts the real run).
    fn check_rearm_prompt_file(&self) -> Result<()> {
        let Some(path) = &self.rearm_prompt_file else {
            return Ok(());
        };
        if path.is_dir() {
            bail!(
                "--rearm-prompt-file {} is a directory; name a file",
                path.display()
            );
        }
        let parent = path.parent().filter(|parent| !parent.as_os_str().is_empty());
        if let Some(parent) = parent {
            if !parent.is_dir() {
                bail!(
                    "--rearm-prompt-file {}: directory {} does not exist; nothing was migrated",
                    path.display(),
                    parent.display()
                );
            }
        }
        Ok(())
    }

    /// R6 for an AntiGravity source: an `agy` process naming the
    /// conversation, or a held presence lock under its data root or any
    /// known root.
    fn detect_live_agy_source(
        &self,
        transcript: &Path,
        conversation_id: Option<&str>,
    ) -> LiveSourceReport {
        let conversation_id = conversation_id
            .map(str::to_string)
            .or_else(|| ah_agents::agy_session::source::conversation_id_from_path(transcript));
        let Some(conversation_id) = conversation_id else {
            return LiveSourceReport {
                live: false,
                holders: Vec::new(),
                stale_presence_locks: Vec::new(),
                warning: None,
            };
        };
        let mut roots: Vec<PathBuf> =
            agy_live_source::data_root_of_transcript(transcript).into_iter().collect();
        roots.extend(
            AgyDataRoots::for_current_user(&self.source_args.agy_data_dirs)
                .roots()
                .iter()
                .map(|root| root.path.clone()),
        );
        let report = agy_live_source::detect_live_agy_source(&conversation_id, &roots);
        LiveSourceReport {
            live: report.live,
            holders: report.holders,
            stale_presence_locks: report.stale_presence_locks,
            warning: report.warning,
        }
    }
}

/// How the re-arm prompt names the source agent.
fn source_agent_name(agent: SessionFileAgent) -> &'static str {
    match agent {
        SessionFileAgent::AntiGravity => "AntiGravity (agy)",
        other => other.as_str(),
    }
}

/// The text result: where the session went, the identity and fidelity
/// report (R8) with the live-state items (R7), the live-source check and its
/// fork warning (R6), the re-arm prompt file, and the resume command with
/// the re-arm prompt.
pub fn format_migrate_result(result: &SessionMigrateResult) -> String {
    let conversion = &result.conversion;
    let mut out = format!(
        "{} {} ({}) -> {}\n",
        if result.dry_run {
            "Dry run: would migrate"
        } else {
            "Migrated"
        },
        conversion.input.display(),
        conversion.from.as_str(),
        conversion.to.as_str(),
    );
    let mut line = |label: &str, value: String| {
        out.push_str(&format!("  {label:<13}{value}\n"));
    };
    if result.dry_run {
        line(
            "Planned:",
            format!(
                "{} (dry run: nothing was written)",
                result.installed_path.display()
            ),
        );
    } else {
        line("Installed:", result.installed_path.display().to_string());
    }
    if let Some(version) = &conversion.target_version {
        line("Version:", version.to_string());
    }
    out.push_str(&session_identity::format_identity_report(
        &conversion.identity,
        &conversion.fidelity,
    ));
    let mut line = |label: &str, value: String| {
        out.push_str(&format!("  {label:<13}{value}\n"));
    };
    line(
        "Live source:",
        match &result.live_source {
            None => "not checked (no live-source detector for this source agent)".to_string(),
            Some(report) if !report.live => {
                let mut text =
                    "not live (no agy process names it, no held presence lock)".to_string();
                if !report.stale_presence_locks.is_empty() {
                    text.push_str(&format!(
                        "; stale presence lock(s) nobody holds: {}",
                        report
                            .stale_presence_locks
                            .iter()
                            .map(|path| path.display().to_string())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                }
                text
            }
            Some(report) => format!(
                "LIVE: {}",
                report.holders.iter().map(ToString::to_string).collect::<Vec<_>>().join("; ")
            ),
        },
    );
    line(
        "Re-arm:",
        match (&result.rearm_prompt, &result.rearm_prompt_file) {
            (None, file) => {
                let why = if result.conversion.fidelity.live_state.is_none() {
                    "live state not checked"
                } else {
                    "nothing to re-arm or drop"
                };
                match file {
                    None => format!("none ({why})"),
                    Some(file) => format!("none ({why}); {} not written", file.path.display()),
                }
            }
            (Some(_), None) => "prompt appended to the resume command below".to_string(),
            (Some(_), Some(file)) if file.written => format!(
                "prompt appended to the resume command below and written to {}",
                file.path.display()
            ),
            (Some(_), Some(file)) => format!(
                "prompt appended to the resume command below; {} not written (dry run)",
                file.path.display()
            ),
        },
    );
    line(
        "Verified:",
        match &result.verification {
            None => "not checked (--verify resumes it with the installed claude first)".to_string(),
            Some(report) => format!(
                "yes: {}{} resumed {} with {} and sent its first and last message (nothing was \
                 sent to a model)",
                report.claude_binary.display(),
                report
                    .claude_version
                    .as_ref()
                    .map(|version| format!(" {version}"))
                    .unwrap_or_default(),
                if result.dry_run {
                    "the planned session"
                } else {
                    "the session before it was installed"
                },
                match report.loaded.history_messages {
                    Some(count) => format!("{count} history message(s)"),
                    None => "its history".to_string(),
                },
            ),
        },
    );
    if let Some(warning) = result.live_source.as_ref().and_then(|report| report.warning.as_ref()) {
        out.push_str(&format!("WARNING: {warning}\n"));
    }
    out.push_str(if result.dry_run {
        "Resume with (after migrating without --dry-run):\n"
    } else {
        "Resume with:\n"
    });
    out.push_str(&format!("  {}\n", result.resume_command));
    out
}
