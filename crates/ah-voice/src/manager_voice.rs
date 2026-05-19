// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Live-manager voice prompt and call-state models.
//!
//! These types form the deterministic VMC1 foundation described in
//! `specs/Public/Voice-Channel.md`. They are transport-neutral so WebUI,
//! Telegram, desktop capture, and future realtime bridges can share the same
//! prompt snapshot and serialized call-state contract.

use crate::VoiceCallEndReason;
use serde::{Deserialize, Serialize};

/// Prompt text plus the exact structured snapshot used to assemble it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveManagerVoicePrompt {
    pub text: String,
    pub snapshot: LiveManagerVoicePromptSnapshot,
}

/// Stable prompt assembly input for a live-manager voice call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveManagerVoicePromptContext {
    pub call: LiveManagerVoiceCallContext,
    pub backends: LiveManagerVoiceBackendSelection,
    pub consent: LiveManagerVoiceConsentPolicy,
    #[serde(default)]
    pub source_context: Vec<LiveManagerVoiceSourceContextSummary>,
    #[serde(default)]
    pub assistant_reports: Vec<LiveManagerVoiceAssistantReportSummary>,
}

/// Deterministic prompt snapshot suitable for tests, audit logs, and UI state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveManagerVoicePromptSnapshot {
    pub call: LiveManagerVoiceCallContext,
    pub backends: LiveManagerVoiceBackendSelection,
    pub consent: LiveManagerVoiceConsentPolicy,
    pub source_context: Vec<LiveManagerVoiceSourceContextSummary>,
    pub assistant_reports: Vec<LiveManagerVoiceAssistantReportSummary>,
}

/// Call identity and source context available to the live responder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveManagerVoiceCallContext {
    pub call_id: String,
    pub source: LiveManagerVoiceCallSource,
    pub lifecycle: LiveManagerVoiceCallLifecycle,
    pub locale: Option<String>,
    pub participant: Option<LiveManagerVoiceParticipant>,
    pub channel: Option<LiveManagerVoiceChannelIdentity>,
}

/// Source that opened or activated a live manager voice call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LiveManagerVoiceCallSource {
    WebUi {
        route: String,
        workspace_id: Option<String>,
        project_id: Option<String>,
        task_id: Option<String>,
        session_id: Option<String>,
        selected_text_summary: Option<String>,
        focused_artifact_uri: Option<String>,
    },
    Telegram {
        chat_id: String,
        thread_id: Option<String>,
        user_id: Option<String>,
        username: Option<String>,
        recent_thread_summary: Option<String>,
    },
    DesktopPushToTalk {
        app_name: Option<String>,
        window_title: Option<String>,
        screen_context_summary: Option<String>,
    },
    DesktopHoldToTalk {
        app_name: Option<String>,
        window_title: Option<String>,
        screen_context_summary: Option<String>,
    },
    AlwaysOnLeaderWake {
        leader_phrase: String,
        wake_suffix: Option<String>,
        app_name: Option<String>,
        window_title: Option<String>,
        screen_context_summary: Option<String>,
    },
    WebRtcBridge {
        client_id: Option<String>,
    },
    Other {
        label: String,
    },
}

/// UI and transport lifecycle state for a live manager voice call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveManagerVoiceCallLifecycle {
    Idle,
    Connecting,
    Listening,
    UserSpeaking,
    Thinking,
    AssistantSpeaking,
    Interrupted,
    Reconnecting,
    Ended,
    Error,
}

/// A call participant identity after policy filtering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveManagerVoiceParticipant {
    pub user_id: Option<String>,
    pub display_name: Option<String>,
}

/// Channel identity after policy filtering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveManagerVoiceChannelIdentity {
    pub channel_id: Option<String>,
    pub thread_id: Option<String>,
    pub display_name: Option<String>,
}

/// Selected backend ids and capabilities relevant to live responder behavior.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveManagerVoiceBackendSelection {
    pub asr_backend_id: String,
    #[serde(default)]
    pub asr_backend_location: LiveManagerVoiceBackendLocation,
    #[serde(default)]
    pub asr_language: Option<String>,
    pub tts_backend_id: String,
    #[serde(default)]
    pub tts_backend_location: LiveManagerVoiceBackendLocation,
    #[serde(default)]
    pub tts_language: Option<String>,
    pub vad_backend_id: Option<String>,
    pub live_responder_backend_id: Option<String>,
    pub supports_reasoning_controls: bool,
}

/// Runtime location for a selected voice backend.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveManagerVoiceBackendLocation {
    Local,
    Remote,
    Hybrid,
    #[default]
    Unspecified,
}

/// Consent policy and scoped permissions for the current call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveManagerVoiceConsentPolicy {
    pub policy_id: String,
    pub scope: LiveManagerVoiceConsentScope,
    #[serde(default)]
    pub standing_authorizations: Vec<String>,
    #[serde(default)]
    pub required_confirmations: Vec<String>,
}

/// Source/context/action permissions granted to the live call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveManagerVoiceConsentScope {
    pub read_call_context: bool,
    pub read_source_context: bool,
    pub expose_context_outside_call: bool,
    pub mutate_tasks_or_sessions: bool,
    pub launch_or_stop_agents: bool,
    pub use_screen_or_channel_context: bool,
}

/// Bounded source-context item included in the prompt snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveManagerVoiceSourceContextSummary {
    pub key: String,
    pub source: String,
    pub summary: String,
    pub resource_uri: Option<String>,
    pub redacted: bool,
}

/// Concise report from a background manager thinking assistant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveManagerVoiceAssistantReportSummary {
    pub assistant_id: String,
    pub objective: String,
    pub status: LiveManagerVoiceAssistantReportStatus,
    pub summary: String,
    #[serde(default)]
    pub blockers: Vec<String>,
}

/// Report status for background manager thinking assistants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveManagerVoiceAssistantReportStatus {
    Running,
    Blocked,
    Completed,
    Failed,
}

/// Serialized call state exposed to source surfaces.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveManagerVoiceCallState {
    pub call: LiveManagerVoiceCallContext,
    pub backends: LiveManagerVoiceBackendSelection,
    pub consent: LiveManagerVoiceConsentPolicy,
    pub lifecycle: LiveManagerVoiceCallLifecycleState,
    pub transcript: LiveManagerVoiceTranscriptState,
    pub tts_playback: LiveManagerVoiceTtsPlaybackState,
    #[serde(default)]
    pub assistant_reports: Vec<LiveManagerVoiceAssistantReportSummary>,
}

/// Lifecycle details, including terminal and exceptional state metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum LiveManagerVoiceCallLifecycleState {
    Idle,
    Connecting,
    Listening,
    UserSpeaking,
    Thinking,
    AssistantSpeaking,
    Interrupted {
        interrupted_turn_id: Option<String>,
        replacement_turn_id: Option<String>,
    },
    Reconnecting {
        attempt: u32,
        last_error: Option<String>,
    },
    Ended {
        reason: LiveManagerVoiceCallEndReason,
    },
    Error {
        code: String,
        message: String,
        recoverable: bool,
    },
}

/// End reasons compatible with `VoiceCallEndReason` plus planned transport cases.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveManagerVoiceCallEndReason {
    ClientClosed,
    UserRequested,
    AgentCompleted,
    IdleTimeout,
    MaxDuration,
    TransportReconnectFailed,
    TransportLost,
    Error,
}

impl From<VoiceCallEndReason> for LiveManagerVoiceCallEndReason {
    fn from(reason: VoiceCallEndReason) -> Self {
        match reason {
            VoiceCallEndReason::ClientClosed => Self::ClientClosed,
            VoiceCallEndReason::UserRequested => Self::UserRequested,
            VoiceCallEndReason::AgentCompleted => Self::AgentCompleted,
            VoiceCallEndReason::IdleTimeout => Self::IdleTimeout,
            VoiceCallEndReason::MaxDuration => Self::MaxDuration,
            VoiceCallEndReason::TransportReconnectFailed => Self::TransportReconnectFailed,
            VoiceCallEndReason::TransportLost => Self::TransportLost,
        }
    }
}

/// Transcript state separated from TTS and assistant reports.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveManagerVoiceTranscriptState {
    #[serde(default)]
    pub turns: Vec<LiveManagerVoiceTranscriptTurn>,
    pub partial_user_utterance: Option<String>,
}

/// One transcript turn visible in the call state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveManagerVoiceTranscriptTurn {
    pub turn_id: String,
    pub speaker: LiveManagerVoiceTranscriptSpeaker,
    pub text: String,
    pub final_turn: bool,
}

/// Transcript speaker role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveManagerVoiceTranscriptSpeaker {
    User,
    Assistant,
    System,
}

/// TTS playback state used by WebUI, Telegram, and desktop surfaces.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum LiveManagerVoiceTtsPlaybackState {
    Idle,
    Queued {
        utterance_id: String,
    },
    Playing {
        utterance_id: String,
        backend_id: String,
    },
    Ducking {
        utterance_id: String,
        reason: String,
    },
    Stopped {
        utterance_id: Option<String>,
    },
    Error {
        message: String,
    },
}

/// Assemble the deterministic live-manager voice prompt and metadata snapshot.
pub fn assemble_live_manager_voice_prompt(
    context: &LiveManagerVoicePromptContext,
) -> LiveManagerVoicePrompt {
    let snapshot = LiveManagerVoicePromptSnapshot {
        call: context.call.clone(),
        backends: context.backends.clone(),
        consent: normalize_consent_policy(context.consent.clone()),
        source_context: sorted_source_context(context.source_context.clone()),
        assistant_reports: sorted_assistant_reports(context.assistant_reports.clone()),
    };

    let text = render_prompt(&snapshot);
    LiveManagerVoicePrompt { text, snapshot }
}

fn render_prompt(snapshot: &LiveManagerVoicePromptSnapshot) -> String {
    let mut lines = vec![
        "Live Manager Voice Responder Prompt".to_string(),
        String::new(),
        format!("Call id: {}", snapshot.call.call_id),
        format!("Source: {}", source_label(&snapshot.call.source)),
        format!("Lifecycle: {:?}", snapshot.call.lifecycle),
        format!(
            "Participant identity: {}",
            participant_summary(snapshot.call.participant.as_ref())
        ),
        format!(
            "Channel identity: {}",
            channel_identity_summary(snapshot.call.channel.as_ref())
        ),
        format!(
            "Locale: {}",
            snapshot.call.locale.as_deref().unwrap_or("unspecified")
        ),
        format!(
            "ASR backend id: {} location={:?} language={}",
            snapshot.backends.asr_backend_id,
            snapshot.backends.asr_backend_location,
            snapshot
                .backends
                .asr_language
                .as_deref()
                .unwrap_or("unspecified")
        ),
        format!(
            "TTS backend id: {} location={:?} language={}",
            snapshot.backends.tts_backend_id,
            snapshot.backends.tts_backend_location,
            snapshot
                .backends
                .tts_language
                .as_deref()
                .unwrap_or("unspecified")
        ),
        format!(
            "VAD backend id: {}",
            snapshot.backends.vad_backend_id.as_deref().unwrap_or("none")
        ),
        format!(
            "Live responder backend id: {}",
            snapshot
                .backends
                .live_responder_backend_id
                .as_deref()
                .unwrap_or("unspecified")
        ),
        String::new(),
        "Response contract: keep spoken answers brief and latency-first; answer quickly, usually with one short spoken response. Use one or two short spoken paragraphs by default. Do not read logs, code, tables, or long lists aloud; say when details will be placed in the UI, transcript, or a context file.".to_string(),
        "Clarification contract: only answer clear audio or text. If audio is unclear, partial, noisy, silent, or unintelligible, or if the request is vague or incomplete, ask one brief clarification or fallback question before acting.".to_string(),
    ];

    if snapshot.backends.supports_reasoning_controls {
        lines.push(
            "Reasoning contract: use low reasoning effort, disable deep reasoning, and minimize thinking for the live voice responder where the selected backend supports those controls; deeper reasoning belongs in asynchronous Manager Thinking Assistants.".to_string(),
        );
    } else {
        lines.push(
            "Reasoning contract: minimize visible thinking and keep the live voice responder latency-oriented even when backend-level reasoning controls are unavailable; deeper reasoning belongs in asynchronous Manager Thinking Assistants.".to_string(),
        );
    }

    lines.extend([
        "Delegation contract: immediately acknowledge long-running or uncertain work, then delegate exploration, repository inspection, active task discovery, project/session discovery, and context gathering to Manager Thinking Assistants instead of blocking the spoken turn.".to_string(),
        "Assistant work contract: the live responder stays available for real-time speech while Manager Thinking Assistants may use deeper reasoning, parallel tool calls, and subagents as appropriate.".to_string(),
        "To-do/context contract: maintain a call-specific to-do/context file through existing context-file and memory mechanisms, and treat that file as a UI context resource for the call.".to_string(),
        "Discovery contract: Manager Thinking Assistants must use Agent Harbor REST/API resources as ground truth for active workspaces, projects, tasks, sessions, channels, WebUI route/state, desktop app/window/screen context, transcript/call state, and future gaze signals when opt-in exists.".to_string(),
        "Reporting contract: Manager Thinking Assistants must report frequently to the live responder with concise ranked findings, blockers, and next actions; stale or missing reports must remain visible.".to_string(),
        "Interruption contract: treat barge-in as normal. Stop or duck stale TTS playback/local playback, accept mid-answer corrections, capture the new utterance, update the current goal, align conversation state with what the user actually heard, and do not continue stale speech after interruption; transport-specific mechanics vary.".to_string(),
        "Consent contract: ask before mutating tasks, sessions, or projects; launching or stopping agents; intervening in active work; destructive or hard-to-reverse actions; or exposing captured screen, page, desktop, or channel context outside this call.".to_string(),
        format!("Consent policy id: {}", snapshot.consent.policy_id),
        format!("Consent scope: {}", consent_scope_summary(&snapshot.consent.scope)),
    ]);

    if !snapshot.consent.standing_authorizations.is_empty() {
        lines.push(format!(
            "Standing authorizations: {}",
            snapshot.consent.standing_authorizations.join("; ")
        ));
    }
    if !snapshot.consent.required_confirmations.is_empty() {
        lines.push(format!(
            "Required confirmations: {}",
            snapshot.consent.required_confirmations.join("; ")
        ));
    }

    lines.push(String::new());
    lines.push("Source-specific context:".to_string());
    lines.extend(render_source_details(&snapshot.call.source));
    if snapshot.source_context.is_empty() {
        lines.push("- none supplied".to_string());
    } else {
        for item in &snapshot.source_context {
            lines.push(format!(
                "- {} [{}]: {}{}{}",
                item.key,
                item.source,
                item.summary,
                item.resource_uri.as_ref().map(|uri| format!(" uri={uri}")).unwrap_or_default(),
                if item.redacted { " redacted=true" } else { "" }
            ));
        }
    }

    lines.push(String::new());
    lines.push("Assistant report summaries:".to_string());
    if snapshot.assistant_reports.is_empty() {
        lines.push("- none".to_string());
    } else {
        for report in &snapshot.assistant_reports {
            lines.push(format!(
                "- {} [{:?}] objective={} summary={} blockers={}",
                report.assistant_id,
                report.status,
                report.objective,
                report.summary,
                if report.blockers.is_empty() {
                    "none".to_string()
                } else {
                    report.blockers.join("; ")
                }
            ));
        }
    }

    lines.join("\n")
}

fn normalize_consent_policy(
    mut policy: LiveManagerVoiceConsentPolicy,
) -> LiveManagerVoiceConsentPolicy {
    policy.standing_authorizations.sort();
    policy.required_confirmations.sort();
    policy
}

fn sorted_source_context(
    mut source_context: Vec<LiveManagerVoiceSourceContextSummary>,
) -> Vec<LiveManagerVoiceSourceContextSummary> {
    source_context.sort_by(|left, right| {
        left.key
            .cmp(&right.key)
            .then_with(|| left.source.cmp(&right.source))
            .then_with(|| left.summary.cmp(&right.summary))
            .then_with(|| left.resource_uri.cmp(&right.resource_uri))
            .then_with(|| left.redacted.cmp(&right.redacted))
    });
    source_context
}

fn sorted_assistant_reports(
    mut reports: Vec<LiveManagerVoiceAssistantReportSummary>,
) -> Vec<LiveManagerVoiceAssistantReportSummary> {
    for report in &mut reports {
        report.blockers.sort();
    }
    reports.sort_by(|left, right| {
        left.assistant_id
            .cmp(&right.assistant_id)
            .then_with(|| left.objective.cmp(&right.objective))
            .then_with(|| left.status.cmp(&right.status))
            .then_with(|| left.summary.cmp(&right.summary))
            .then_with(|| left.blockers.cmp(&right.blockers))
    });
    reports
}

fn source_label(source: &LiveManagerVoiceCallSource) -> &'static str {
    match source {
        LiveManagerVoiceCallSource::WebUi { .. } => "webui",
        LiveManagerVoiceCallSource::Telegram { .. } => "telegram",
        LiveManagerVoiceCallSource::DesktopPushToTalk { .. } => "desktop_push_to_talk",
        LiveManagerVoiceCallSource::DesktopHoldToTalk { .. } => "desktop_hold_to_talk",
        LiveManagerVoiceCallSource::AlwaysOnLeaderWake { .. } => "always_on_leader_wake",
        LiveManagerVoiceCallSource::WebRtcBridge { .. } => "webrtc_bridge",
        LiveManagerVoiceCallSource::Other { .. } => "other",
    }
}

fn render_source_details(source: &LiveManagerVoiceCallSource) -> Vec<String> {
    match source {
        LiveManagerVoiceCallSource::WebUi {
            route,
            workspace_id,
            project_id,
            task_id,
            session_id,
            selected_text_summary,
            focused_artifact_uri,
        } => vec![format!(
            "- WebUI route={route} workspace={} project={} task={} session={} selected_text={} focused_artifact={}",
            optional(workspace_id),
            optional(project_id),
            optional(task_id),
            optional(session_id),
            optional(selected_text_summary),
            optional(focused_artifact_uri)
        )],
        LiveManagerVoiceCallSource::Telegram {
            chat_id,
            thread_id,
            user_id,
            username,
            recent_thread_summary,
        } => vec![format!(
            "- Telegram chat_id={chat_id} thread={} user_id={} username={} recent_thread={}",
            optional(thread_id),
            optional(user_id),
            optional(username),
            optional(recent_thread_summary)
        )],
        LiveManagerVoiceCallSource::DesktopPushToTalk {
            app_name,
            window_title,
            screen_context_summary,
        } => vec![format!(
            "- Desktop push-to-talk app={} window={} screen_context={}",
            optional(app_name),
            optional(window_title),
            optional(screen_context_summary)
        )],
        LiveManagerVoiceCallSource::DesktopHoldToTalk {
            app_name,
            window_title,
            screen_context_summary,
        } => vec![format!(
            "- Desktop hold-to-talk app={} window={} screen_context={}",
            optional(app_name),
            optional(window_title),
            optional(screen_context_summary)
        )],
        LiveManagerVoiceCallSource::AlwaysOnLeaderWake {
            leader_phrase,
            wake_suffix,
            app_name,
            window_title,
            screen_context_summary,
        } => vec![format!(
            "- Always-on leader wake leader_phrase={leader_phrase} wake_suffix={} app={} window={} screen_context={}",
            optional(wake_suffix),
            optional(app_name),
            optional(window_title),
            optional(screen_context_summary)
        )],
        LiveManagerVoiceCallSource::WebRtcBridge { client_id } => {
            vec![format!("- WebRTC bridge client_id={}", optional(client_id))]
        }
        LiveManagerVoiceCallSource::Other { label } => {
            vec![format!("- Other source label={label}")]
        }
    }
}

fn consent_scope_summary(scope: &LiveManagerVoiceConsentScope) -> String {
    [
        ("read_call_context", scope.read_call_context),
        ("read_source_context", scope.read_source_context),
        (
            "expose_context_outside_call",
            scope.expose_context_outside_call,
        ),
        ("mutate_tasks_or_sessions", scope.mutate_tasks_or_sessions),
        ("launch_or_stop_agents", scope.launch_or_stop_agents),
        (
            "use_screen_or_channel_context",
            scope.use_screen_or_channel_context,
        ),
    ]
    .into_iter()
    .map(|(name, allowed)| format!("{name}={allowed}"))
    .collect::<Vec<_>>()
    .join(", ")
}

fn participant_summary(participant: Option<&LiveManagerVoiceParticipant>) -> String {
    match participant {
        Some(participant) => format!(
            "user_id={} display_name={}",
            optional(&participant.user_id),
            optional(&participant.display_name)
        ),
        None => "none".to_string(),
    }
}

fn channel_identity_summary(channel: Option<&LiveManagerVoiceChannelIdentity>) -> String {
    match channel {
        Some(channel) => format!(
            "channel_id={} thread_id={} display_name={}",
            optional(&channel.channel_id),
            optional(&channel.thread_id),
            optional(&channel.display_name)
        ),
        None => "none".to_string(),
    }
}

fn optional(value: &Option<String>) -> &str {
    value.as_deref().unwrap_or("none")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{File, create_dir_all};
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TestLog {
        path: PathBuf,
        file: File,
    }

    impl TestLog {
        fn new(test_name: &str) -> Self {
            let dir = std::env::temp_dir().join("agent-harbor-test-logs/ah-voice-vmc1");
            create_dir_all(&dir).expect("create VMC1 test log directory");
            let timestamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system time after epoch")
                .as_nanos();
            let path = dir.join(format!("{test_name}-{timestamp}.log"));
            let mut file = File::create(&path).expect("create VMC1 test log");
            writeln!(file, "test={test_name}").expect("write VMC1 test log header");
            Self { path, file }
        }

        fn record(&mut self, message: impl AsRef<str>) {
            writeln!(self.file, "{}", message.as_ref()).expect("write VMC1 test log");
        }
    }

    #[test]
    fn webui_prompt_snapshot_contains_required_voice_contracts() {
        let mut log = TestLog::new("webui_prompt_snapshot_contains_required_voice_contracts");
        let prompt = assemble_live_manager_voice_prompt(&sample_context(
            "vmc1-webui",
            LiveManagerVoiceCallSource::WebUi {
                route: "/workspaces/ws-1/projects/proj-1/tasks/task-7".to_string(),
                workspace_id: Some("ws-1".to_string()),
                project_id: Some("proj-1".to_string()),
                task_id: Some("task-7".to_string()),
                session_id: Some("sess-2".to_string()),
                selected_text_summary: Some("selected failing test output".to_string()),
                focused_artifact_uri: Some("ah://artifact/logs/test.log".to_string()),
            },
        ));
        log.record(&prompt.text);

        assert_prompt_contracts(&prompt.text, &log.path);
        assert!(
            prompt.text.contains("Source: webui"),
            "log={}",
            log.path.display()
        );
        assert!(
            prompt
                .text
                .contains("WebUI route=/workspaces/ws-1/projects/proj-1/tasks/task-7"),
            "log={}",
            log.path.display()
        );
        assert!(
            prompt.text.contains("Participant identity: user_id=user-1"),
            "log={}",
            log.path.display()
        );
        assert!(
            prompt.text.contains("Channel identity: channel_id=web-channel-1"),
            "log={}",
            log.path.display()
        );
    }

    #[test]
    fn telegram_prompt_snapshot_contains_channel_context() {
        let mut log = TestLog::new("telegram_prompt_snapshot_contains_channel_context");
        let prompt = assemble_live_manager_voice_prompt(&sample_context(
            "vmc1-telegram",
            LiveManagerVoiceCallSource::Telegram {
                chat_id: "tg-chat-42".to_string(),
                thread_id: Some("thread-9".to_string()),
                user_id: Some("tg-user-1".to_string()),
                username: Some("zahary".to_string()),
                recent_thread_summary: Some(
                    "user asked about current deployment blockers".to_string(),
                ),
            },
        ));
        log.record(&prompt.text);

        assert_prompt_contracts(&prompt.text, &log.path);
        assert!(
            prompt.text.contains("Source: telegram"),
            "log={}",
            log.path.display()
        );
        assert!(
            prompt.text.contains("Telegram chat_id=tg-chat-42"),
            "log={}",
            log.path.display()
        );
    }

    #[test]
    fn desktop_push_to_talk_prompt_snapshot_contains_desktop_context() {
        let mut log = TestLog::new("desktop_push_to_talk_prompt_snapshot_contains_desktop_context");
        let prompt = assemble_live_manager_voice_prompt(&sample_context(
            "vmc1-desktop-ptt",
            LiveManagerVoiceCallSource::DesktopPushToTalk {
                app_name: Some("Code".to_string()),
                window_title: Some("agent-harbor - manager_voice.rs".to_string()),
                screen_context_summary: Some("metadata-only active editor context".to_string()),
            },
        ));
        log.record(&prompt.text);

        assert_prompt_contracts(&prompt.text, &log.path);
        assert!(
            prompt.text.contains("Source: desktop_push_to_talk"),
            "log={}",
            log.path.display()
        );
        assert!(
            prompt.text.contains("Desktop push-to-talk app=Code"),
            "log={}",
            log.path.display()
        );
    }

    #[test]
    fn always_on_leader_wake_prompt_snapshot_contains_leader_context() {
        let mut log = TestLog::new("always_on_leader_wake_prompt_snapshot_contains_leader_context");
        let prompt = assemble_live_manager_voice_prompt(&sample_context(
            "vmc1-always-on",
            LiveManagerVoiceCallSource::AlwaysOnLeaderWake {
                leader_phrase: "harbor".to_string(),
                wake_suffix: Some("check the current task".to_string()),
                app_name: Some("Terminal".to_string()),
                window_title: Some("just test-rust-package ah-voice".to_string()),
                screen_context_summary: Some("screen capture not granted".to_string()),
            },
        ));
        log.record(&prompt.text);

        assert_prompt_contracts(&prompt.text, &log.path);
        assert!(
            prompt.text.contains("Source: always_on_leader_wake"),
            "log={}",
            log.path.display()
        );
        assert!(
            prompt.text.contains("leader_phrase=harbor"),
            "log={}",
            log.path.display()
        );
    }

    #[test]
    fn prompt_snapshot_sorts_context_reports_and_consent_lists() {
        let mut log = TestLog::new("prompt_snapshot_sorts_context_reports_and_consent_lists");
        let prompt = assemble_live_manager_voice_prompt(&sample_context(
            "vmc1-sort",
            LiveManagerVoiceCallSource::WebRtcBridge {
                client_id: Some("browser-1".to_string()),
            },
        ));
        log.record(serde_json::to_string_pretty(&prompt.snapshot).expect("serialize snapshot"));

        assert_eq!(prompt.snapshot.source_context[0].key, "active_task");
        assert_eq!(prompt.snapshot.source_context[1].key, "workspace");
        assert_eq!(
            prompt.snapshot.assistant_reports[0].assistant_id,
            "assistant-a"
        );
        assert_eq!(
            prompt.snapshot.consent.required_confirmations,
            vec!["destructive actions", "expose channel context"]
        );
    }

    #[test]
    fn call_state_json_round_trips_reconnecting_interrupted_and_end_reasons() {
        let mut log =
            TestLog::new("call_state_json_round_trips_reconnecting_interrupted_and_end_reasons");
        let reconnecting = sample_state(LiveManagerVoiceCallLifecycleState::Reconnecting {
            attempt: 2,
            last_error: Some("websocket closed".to_string()),
        });
        let interrupted = sample_state(LiveManagerVoiceCallLifecycleState::Interrupted {
            interrupted_turn_id: Some("assistant-3".to_string()),
            replacement_turn_id: Some("user-4".to_string()),
        });
        let ended = sample_state(LiveManagerVoiceCallLifecycleState::Ended {
            reason: LiveManagerVoiceCallEndReason::from(VoiceCallEndReason::UserRequested),
        });

        for state in [reconnecting, interrupted, ended] {
            let json = serde_json::to_string_pretty(&state).expect("serialize call state");
            log.record(&json);
            let parsed: LiveManagerVoiceCallState =
                serde_json::from_str(&json).expect("deserialize call state");
            assert_eq!(parsed, state, "log={}", log.path.display());
        }

        let json = serde_json::to_string(&LiveManagerVoiceCallEndReason::ClientClosed)
            .expect("serialize end reason");
        assert_eq!(json, "\"client_closed\"");
    }

    fn assert_prompt_contracts(text: &str, log_path: &Path) {
        for required in [
            "keep spoken answers brief",
            "latency-first",
            "one short spoken response",
            "Clarification contract",
            "If audio is unclear",
            "vague or incomplete",
            "low reasoning effort",
            "disable deep reasoning",
            "minimize thinking",
            "deeper reasoning belongs in asynchronous Manager Thinking Assistants",
            "delegate exploration, repository inspection, active task discovery",
            "Manager Thinking Assistants",
            "live responder stays available for real-time speech",
            "parallel tool calls",
            "call-specific to-do/context file",
            "UI context resource",
            "Agent Harbor REST/API resources as ground truth",
            "active workspaces, projects, tasks, sessions, channels",
            "WebUI route/state",
            "desktop app/window/screen context",
            "transcript/call state",
            "future gaze signals when opt-in exists",
            "report frequently",
            "concise ranked findings",
            "stale or missing reports must remain visible",
            "barge-in",
            "Stop or duck stale TTS playback",
            "align conversation state with what the user actually heard",
            "transport-specific mechanics vary",
            "ask before mutating tasks",
            "exposing captured screen, page, desktop, or channel context outside this call",
            "Source-specific context:",
        ] {
            assert!(
                text.contains(required),
                "missing required prompt clause `{required}`, log={}",
                log_path.display()
            );
        }
    }

    fn sample_context(
        call_id: &str,
        source: LiveManagerVoiceCallSource,
    ) -> LiveManagerVoicePromptContext {
        LiveManagerVoicePromptContext {
            call: LiveManagerVoiceCallContext {
                call_id: call_id.to_string(),
                source,
                lifecycle: LiveManagerVoiceCallLifecycle::Listening,
                locale: Some("en-US".to_string()),
                participant: Some(LiveManagerVoiceParticipant {
                    user_id: Some("user-1".to_string()),
                    display_name: Some("User One".to_string()),
                }),
                channel: Some(LiveManagerVoiceChannelIdentity {
                    channel_id: Some("web-channel-1".to_string()),
                    thread_id: Some("thread-1".to_string()),
                    display_name: Some("Manager voice".to_string()),
                }),
            },
            backends: LiveManagerVoiceBackendSelection {
                asr_backend_id: "fixture-local-asr".to_string(),
                asr_backend_location: LiveManagerVoiceBackendLocation::Local,
                asr_language: Some("en-US".to_string()),
                tts_backend_id: "fixture-remote-tts".to_string(),
                tts_backend_location: LiveManagerVoiceBackendLocation::Remote,
                tts_language: Some("en-US".to_string()),
                vad_backend_id: Some("fixture-vad".to_string()),
                live_responder_backend_id: Some("fixture-live".to_string()),
                supports_reasoning_controls: true,
            },
            consent: LiveManagerVoiceConsentPolicy {
                policy_id: "strict-current-call".to_string(),
                scope: LiveManagerVoiceConsentScope {
                    read_call_context: true,
                    read_source_context: true,
                    expose_context_outside_call: false,
                    mutate_tasks_or_sessions: false,
                    launch_or_stop_agents: false,
                    use_screen_or_channel_context: true,
                },
                standing_authorizations: vec![
                    "read current task".to_string(),
                    "read workspace".to_string(),
                ],
                required_confirmations: vec![
                    "expose channel context".to_string(),
                    "destructive actions".to_string(),
                ],
            },
            source_context: vec![
                LiveManagerVoiceSourceContextSummary {
                    key: "workspace".to_string(),
                    source: "webui".to_string(),
                    summary: "workspace ws-1 has one active project".to_string(),
                    resource_uri: Some("ah://workspace/ws-1".to_string()),
                    redacted: false,
                },
                LiveManagerVoiceSourceContextSummary {
                    key: "active_task".to_string(),
                    source: "manager".to_string(),
                    summary: "task task-7 is waiting for test verification".to_string(),
                    resource_uri: Some("ah://task/task-7".to_string()),
                    redacted: false,
                },
            ],
            assistant_reports: vec![
                LiveManagerVoiceAssistantReportSummary {
                    assistant_id: "assistant-b".to_string(),
                    objective: "inspect recent failures".to_string(),
                    status: LiveManagerVoiceAssistantReportStatus::Running,
                    summary: "collecting test output".to_string(),
                    blockers: vec![],
                },
                LiveManagerVoiceAssistantReportSummary {
                    assistant_id: "assistant-a".to_string(),
                    objective: "summarize active task".to_string(),
                    status: LiveManagerVoiceAssistantReportStatus::Completed,
                    summary: "active task requires focused Rust tests".to_string(),
                    blockers: vec!["needs user consent for channel history".to_string()],
                },
            ],
        }
    }

    fn sample_state(lifecycle: LiveManagerVoiceCallLifecycleState) -> LiveManagerVoiceCallState {
        LiveManagerVoiceCallState {
            call: sample_context(
                "vmc1-state",
                LiveManagerVoiceCallSource::DesktopHoldToTalk {
                    app_name: Some("Agent Harbor".to_string()),
                    window_title: Some("Voice".to_string()),
                    screen_context_summary: None,
                },
            )
            .call,
            backends: sample_context(
                "vmc1-state",
                LiveManagerVoiceCallSource::WebRtcBridge { client_id: None },
            )
            .backends,
            consent: sample_context(
                "vmc1-state",
                LiveManagerVoiceCallSource::WebRtcBridge { client_id: None },
            )
            .consent,
            lifecycle,
            transcript: LiveManagerVoiceTranscriptState {
                turns: vec![LiveManagerVoiceTranscriptTurn {
                    turn_id: "user-1".to_string(),
                    speaker: LiveManagerVoiceTranscriptSpeaker::User,
                    text: "What is blocked?".to_string(),
                    final_turn: true,
                }],
                partial_user_utterance: None,
            },
            tts_playback: LiveManagerVoiceTtsPlaybackState::Playing {
                utterance_id: "assistant-1".to_string(),
                backend_id: "fixture-tts".to_string(),
            },
            assistant_reports: vec![LiveManagerVoiceAssistantReportSummary {
                assistant_id: "assistant-a".to_string(),
                objective: "find blockers".to_string(),
                status: LiveManagerVoiceAssistantReportStatus::Running,
                summary: "checking current project".to_string(),
                blockers: vec![],
            }],
        }
    }
}
