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
//! Seams for later milestones of the plan
//! (`milestones/Native-Session-Migration.milestones.org`):
//!
//! - M4 (R6, R7): [`SessionMigrateResult::live_source`] and
//!   [`SessionMigrateResult::rearm_prompt`] are `null` (not checked) until
//!   live-state extraction lands; the re-arm prompt is then appended to the
//!   resume command ([`InstallTarget::resume_command`] already takes it) and
//!   written to `--rearm-prompt-file`. Until then `--rearm-prompt-file` is
//!   refused rather than accepted and ignored.
//! - M5 (R5 `--verify`): `--verify` is refused with a "not implemented yet"
//!   error until it runs `claude -p --resume <id> --fork-session
//!   --no-session-persistence <probe>` against the installed file.
//!
//! Both refusals happen before anything is read or written.

use std::path::{Path, PathBuf};

use ah_agents::claude_code::session_store::{self, ClaudeSessionStore};
use ah_agents::session_identity::{self, ResolvedIdentity};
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
    /// Check that the target agent loads the installed session by running it
    /// non-interactively without persisting anything (Claude Code:
    /// `claude -p --resume <id> --fork-session --no-session-persistence`).
    /// This sends the session to the model and MAY COST MODEL TOKENS on a
    /// large session. Not implemented yet: the command refuses it.
    #[arg(long = "verify")]
    pub verify: bool,
    /// Write the prompt that re-arms the source's scheduled work in the
    /// target agent to this file. Not implemented yet: the command refuses
    /// it.
    #[arg(long = "rearm-prompt-file", value_name = "PATH")]
    pub rearm_prompt_file: Option<PathBuf>,
    /// Agent version to stamp in the installed session. Defaults to the
    /// installed agent's version (Claude Code: `claude --version` of the
    /// first claude on PATH, the one the printed resume command runs).
    #[arg(long = "target-version", value_name = "VERSION")]
    pub target_version: Option<String>,
}

/// R6's live-source report (M4). `None` in [`SessionMigrateResult`] means
/// not checked.
#[derive(Debug, Clone, Serialize)]
pub struct LiveSourceReport {
    /// The source conversation is still held by a running agent.
    pub live: bool,
    /// What holds it (an `agy` process, a presence lock).
    pub holders: Vec<String>,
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
    /// `None` until live-state extraction lands (M4).
    pub rearm_prompt: Option<String>,
    /// R6: whether the source is still live. `None` means not checked (M4).
    pub live_source: Option<LiveSourceReport>,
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

    /// The command that resumes the installed session, with R7's re-arm
    /// prompt appended when there is one.
    fn resume_command(
        &self,
        identity: &ResolvedIdentity,
        rearm_prompt: Option<&str>,
    ) -> Result<String> {
        match self {
            Self::ClaudeCode(_) => Ok(session_store::claude_resume_command(
                required_cwd(identity)?,
                &identity.session_id,
                rearm_prompt,
            )),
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
        self.refuse_unimplemented_flags()?;
        let target = InstallTarget::for_agent(self.to)?;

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

        let installed_path = if self.dry_run {
            planned_path
        } else {
            target.install(&prepared.identity, &prepared.content.bytes)?
        };
        print_identity_warnings(&prepared.identity);

        // M4 fills these from the live-state extraction.
        let rearm_prompt: Option<String> = None;
        let live_source: Option<LiveSourceReport> = None;
        let resume_command = target.resume_command(&prepared.identity, rearm_prompt.as_deref())?;
        Ok(SessionMigrateResult {
            dry_run: self.dry_run,
            installed: !self.dry_run,
            installed_path: installed_path.clone(),
            resume_command,
            rearm_prompt,
            live_source,
            conversion: prepared.into_result(installed_path),
        })
    }

    /// `--verify` (M5) and `--rearm-prompt-file` (M4) are part of the
    /// interface but not implemented yet. Accepting and ignoring them would
    /// tell the operator something was checked or written when it was not.
    fn refuse_unimplemented_flags(&self) -> Result<()> {
        if self.verify {
            bail!(
                "--verify is not implemented yet (Native-Session-Migration milestone M5); nothing \
                 was migrated. Migrate without it, then check the session by hand with \
                 `claude -p --resume <session-id> --fork-session --no-session-persistence \
                 '<probe>'` run in the session's working directory (this may cost model tokens)"
            );
        }
        if let Some(path) = &self.rearm_prompt_file {
            bail!(
                "--rearm-prompt-file {} is not implemented yet: live-state extraction (scheduled \
                 and background work) lands with Native-Session-Migration milestone M4; nothing \
                 was migrated. Migrate without it; the report says live state was not checked",
                path.display()
            );
        }
        Ok(())
    }
}

/// The text result: where the session went, how to resume it, then the
/// identity and fidelity report (R8).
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
            None => "not checked (whether a running agent still holds the source is not detected \
                     yet)"
                .to_string(),
            Some(report) if !report.live => "not live".to_string(),
            Some(report) => format!(
                "LIVE ({}): the copy is a fork; stop the source before using it",
                report.holders.join(", ")
            ),
        },
    );
    out.push_str(if result.dry_run {
        "Resume with (after migrating without --dry-run):\n"
    } else {
        "Resume with:\n"
    });
    out.push_str(&format!("  {}\n", result.resume_command));
    out
}
