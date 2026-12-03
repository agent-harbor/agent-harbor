// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A relaunch's recovery of its lost execution's conversation, and the
//! attribution of each Claude Code launch's transcript to its execution
//! (`specs/Session-Lifecycle.md` § "Resume / Continuation and Account
//! Affinity").
//!
//! `AgentStartArgs::run` calls these at fixed points of a launch: the
//! `--resume-recover-cwd` check while the configuration is built,
//! [`AgentStartArgs::recover_lost_execution`] once the launch has adopted its
//! session id and before the monitor bootstrap reads the launch's arguments,
//! and [`AgentStartArgs::attribute_launch_transcript`] after the monitor
//! bootstrap and before the launch's preambles are added to its prompt.

use super::{AgentLaunchConfig, AgentSoftware, AgentStartArgs};

impl AgentStartArgs {
    /// Refuse a `--resume-recover-cwd` that is not an absolute path without
    /// `..`: only such a path names a project key the adapter reads, and
    /// anything else is refused rather than resolved against the launch's
    /// directory.
    pub(super) fn check_resume_recover_cwd(&self) -> anyhow::Result<()> {
        if let Some(lost_cwd) = self.resume_recover_cwd.as_deref() {
            if !lost_cwd.is_absolute()
                || lost_cwd
                    .components()
                    .any(|part| matches!(part, std::path::Component::ParentDir))
            {
                anyhow::bail!(
                    "--resume-recover-cwd {} is not an absolute path without `..`",
                    lost_cwd.display()
                );
            }
        }
        Ok(())
    }

    /// Resume the transcript a relaunched session's lost execution left, when
    /// it holds more of the conversation than the seeded session
    /// (`--resume-recover-cwd`; [`ah_agents::resumed_session::recover_lost_claude_session`]).
    ///
    /// Only a transcript attributed to this session's executions in the
    /// execution-transcript record
    /// ([`ah_agents::recorded_native_sessions::execution_transcripts_of`]) is
    /// a candidate, so a launch without a session id recovers nothing. On a
    /// recovery the seeded session is not carried, the launch resumes the
    /// recovered session by the resume the recovery capability registry
    /// renders, and the prompt is the one given: the relaunch is now a
    /// continuation, whose first turn is in the recovered conversation. With
    /// nothing recovered the configuration is returned as it was, the first
    /// turn composed as for any other launch.
    pub(super) fn recover_lost_execution(
        &self,
        agent_software: AgentSoftware,
        mut config: AgentLaunchConfig,
    ) -> anyhow::Result<AgentLaunchConfig> {
        let (Some(lost_cwd), AgentSoftware::Claude) =
            (self.resume_recover_cwd.as_deref(), agent_software)
        else {
            return Ok(config);
        };
        let Some(session_id) = self.session_id.as_deref() else {
            tracing::info!(
                component = "ah-cli",
                operation = "resume_recovery",
                "a relaunch with no session id has no attributed transcript to recover"
            );
            return Ok(config);
        };
        let attributed = match ah_agents::recorded_native_sessions::default_execution_ledger_path()
        {
            Some(record) => ah_agents::recorded_native_sessions::execution_transcripts_of(
                &record,
                session_id,
                &ah_core::AgentType::ClaudeCode,
            )
            .unwrap_or_else(|error| {
                tracing::warn!(
                    component = "ah-cli",
                    operation = "resume_recovery",
                    record = %record.display(),
                    %error,
                    "the execution-transcript record cannot be read; nothing is recovered"
                );
                Vec::new()
            }),
            None => Vec::new(),
        };
        let claude_dir =
            ah_agents::resumed_session::claude_config_dir(&config, config.uses_isolated_home());
        let Some(recovered) = ah_agents::resumed_session::recover_lost_claude_session(
            &claude_dir,
            lost_cwd,
            &attributed,
            config.resumed_session_file.as_deref(),
            &config.working_dir,
        )
        .map_err(|error| anyhow::anyhow!("{error}"))?
        else {
            return Ok(config);
        };
        let resume = ah_recovery_capability::registry()
            .seeded_resume(AgentSoftware::Claude)
            .map_err(|refusal| anyhow::anyhow!("cannot resume the recovered session: {refusal}"))?
            .passthrough_args(&recovered.session_id)
            .map_err(|error| anyhow::anyhow!("cannot resume the recovered session: {error}"))?;
        tracing::info!(
            component = "ah-cli",
            operation = "resume_recovery",
            source = %recovered.source.display(),
            session = %recovered.path.display(),
            "recovered the relaunched conversation from its lost execution's transcript"
        );
        config.resumed_session_file = None;
        config.passthrough_args =
            ah_agents::passthrough_args::with_claude_resume(&config.passthrough_args, resume);
        config.prompt = self.prompt.clone();
        Ok(config)
    }

    /// Attribute the transcript a Claude Code launch of an Agent Harbor
    /// session writes to this execution, in the execution-transcript record
    /// ([`ah_agents::recorded_native_sessions::EXECUTION_LEDGER_FILE_NAME`]),
    /// without changing what Claude Code is given. A relaunch after this
    /// execution is lost recovers its conversation only from an attributed
    /// transcript ([`Self::recover_lost_execution`]), and the recorder
    /// attributes one only once it follows it, which a process lost early may
    /// never reach.
    ///
    /// - A launch whose conversation is named before the agent starts is
    ///   attributed at once: `<id>.jsonl` under the working directory's
    ///   project key, where `<id>` is the id the monitor bootstrap pins
    ///   (`AgentLaunchConfig::monitor_bootstrap`), or else the one the launch's
    ///   own arguments name (the session it resumes in place, the id a fork
    ///   names, `--session-id`;
    ///   [`ah_agents::passthrough_args::claude_own_conversation_id`]).
    /// - A launch that neither resumes nor continues a session and names no
    ///   conversation lets Claude Code name it. Its transcript is attributed
    ///   once it appears, and only on positive evidence: the one new
    ///   transcript under the project key, attributed by no one yet, whose
    ///   first user message was recorded in this launch's directory and ends
    ///   with this launch's prompt. It is attributed as soon as it is the one
    ///   match, since the launcher can be killed a moment later, and revoked
    ///   if a second match appears within a settle window
    ///   ([`ah_agents::resumed_session::LaunchTranscriptWatch`]).
    ///   The arguments are left as they are: `--session-id` is the monitor
    ///   bootstrap's alone (`specs/Agent-Notification-Channel.md`).
    /// - A launch that resumes or continues a session it does not name (the
    ///   picker, `--continue`), and a launch without an Agent Harbor session
    ///   id, are not attributed.
    ///
    /// A failure to write is logged.
    pub(super) fn attribute_launch_transcript(
        &self,
        agent_software: AgentSoftware,
        config: &AgentLaunchConfig,
    ) {
        use ah_agents::passthrough_args as passthrough;
        if agent_software != AgentSoftware::Claude {
            return;
        }
        let Some(session_id) = self.session_id.as_deref() else {
            return;
        };
        let Some(ledger) =
            ah_agents::recorded_native_sessions::RecordedNativeSessionsLedger::for_session(
                session_id,
            )
        else {
            return;
        };
        let claude_dir =
            ah_agents::resumed_session::claude_config_dir(config, config.uses_isolated_home());
        let attributions = ledger.execution_path();
        let revoker = ledger.clone();
        let record = move |conversation: &str, transcript: &std::path::Path| {
            if let Err(error) =
                ledger.record_execution(&ah_core::AgentType::ClaudeCode, conversation, transcript)
            {
                tracing::warn!(
                    component = "ah-cli",
                    operation = "resume_recovery",
                    %error,
                    "could not attribute the launch's transcript to this execution"
                );
            }
        };
        let named = config
            .monitor_bootstrap
            .as_ref()
            .and_then(|launch| launch.conversation_id.clone())
            .or_else(|| passthrough::claude_own_conversation_id(&config.passthrough_args));
        if let Some(conversation) = named {
            let project = dunce::canonicalize(&config.working_dir)
                .unwrap_or_else(|_| config.working_dir.clone());
            let transcript = claude_dir
                .join("projects")
                .join(ah_core::agent_paths::claude_project_dir_name(&project))
                .join(format!("{conversation}.jsonl"));
            record(&conversation, &transcript);
            return;
        }
        if passthrough::claude_resumes_or_continues(&config.passthrough_args) {
            return;
        }
        let Some(watch) = ah_agents::resumed_session::LaunchTranscriptWatch::before_launch(
            &claude_dir,
            &config.working_dir,
            config.prompt.as_deref(),
        ) else {
            return;
        };
        let watch = watch.refusing_attributed_in(attributions);
        // Claude Code writes its transcript when its first turn starts; a
        // launch whose agent never gets that far attributes nothing.
        if let Err(error) = watch.spawn(
            std::time::Duration::from_millis(250),
            ah_agents::resumed_session::LAUNCH_TRANSCRIPT_SETTLE,
            std::time::Duration::from_secs(15 * 60),
            record,
            move |conversation: &str, transcript: &std::path::Path| {
                if let Err(error) = revoker.revoke_execution(
                    &ah_core::AgentType::ClaudeCode,
                    conversation,
                    transcript,
                ) {
                    tracing::warn!(
                        component = "ah-cli",
                        operation = "resume_recovery",
                        %error,
                        "could not revoke a contradicted attribution of the launch's transcript"
                    );
                }
            },
        ) {
            tracing::warn!(
                component = "ah-cli",
                operation = "resume_recovery",
                %error,
                "could not watch for the launch's transcript; it is not attributed"
            );
        }
    }
}
