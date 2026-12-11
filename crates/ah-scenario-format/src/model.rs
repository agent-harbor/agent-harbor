// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use serde::{Deserialize, Serialize};
use serde_yaml::Value;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

/// Root Scenario-Format structure (see specs/Scenario-Format.md).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Scenario {
    pub name: String,
    #[serde(default)]
    pub tags: Vec<String>,
    pub terminal_ref: Option<String>,
    /// Optional natural-language description used for fuzzy matching.
    pub initial_prompt: Option<String>,
    /// Multi-Participant-Sessions M0: the top-level participant roster. Each
    /// entry declares an actor a `userInputs` / `userEdits` / `userCommand`
    /// event can be delivered `as:`. Empty in a solo-owner scenario.
    #[serde(default)]
    pub participants: Vec<ScenarioParticipant>,
    pub repo: Option<RepoConfig>,
    pub ah: Option<AhConfig>,
    pub server: Option<ServerConfig>,
    pub acp: Option<AcpConfig>,
    #[serde(default)]
    pub rules: Option<Rules>,
    /// Fleet configuration for multi-executor scenarios.
    #[serde(default)]
    pub fleet: Option<FleetConfig>,
    #[serde(default)]
    pub timeline: Vec<TaggedTimelineEvent>,
    pub expect: Option<ExpectConfig>,
}

impl Scenario {
    /// Compute the effective initial prompt as defined in the spec:
    /// the first `userInputs` event after `sessionStart`, otherwise the
    /// first `userInputs` event in the timeline. Falls back to the legacy
    /// `initialPrompt` field when no prompt can be derived.
    pub fn effective_initial_prompt(&self) -> Option<String> {
        let mut first_any: Option<String> = None;
        let mut first_after_boundary: Option<String> = None;
        let mut after_session_start = false;

        for tagged in &self.timeline {
            match &tagged.event {
                TimelineEvent::SessionStart { .. } => {
                    after_session_start = true;
                    first_after_boundary = None; // Reset when we hit a new boundary
                }
                TimelineEvent::UserInputs { user_inputs } => {
                    for entry in user_inputs {
                        if let Some(prompt) = extract_prompt_from_input_content(&entry.input) {
                            if after_session_start && first_after_boundary.is_none() {
                                first_after_boundary = Some(prompt.clone());
                            }
                            if first_any.is_none() {
                                first_any = Some(prompt);
                            }
                            break; // Only take the first input from each userInputs event
                        }
                    }
                }
                _ => {}
            }
        }

        first_after_boundary.or(first_any).or_else(|| self.initial_prompt.clone())
    }

    /// Returns true if the scenario uses any legacy timeline constructs.
    pub fn has_legacy_timeline(&self) -> bool {
        false
    }

    /// Split timeline events into historical (pre-boundary) and live (post-boundary)
    /// segments using the first `sessionStart` marker. If no boundary is present,
    /// all events are treated as live.
    pub fn partition_by_session_start(&self) -> SessionTimeline<'_> {
        let mut historical = Vec::new();
        let mut live = Vec::new();
        let mut session_start: Option<&SessionStartData> = None;
        let mut session_start_meta: Option<&serde_yaml::Value> = None;
        let mut after_boundary = false;

        for tagged in &self.timeline {
            match &tagged.event {
                TimelineEvent::SessionStart {
                    session_start: data,
                    meta,
                } => {
                    if session_start.is_none() {
                        session_start = Some(data);
                        session_start_meta = meta.as_ref();
                    }
                    after_boundary = true;
                }
                _ => {
                    if after_boundary {
                        live.push(&tagged.event);
                    } else {
                        historical.push(&tagged.event);
                    }
                }
            }
        }

        SessionTimeline {
            historical,
            live,
            session_start,
            session_start_meta,
        }
    }

    /// Like [`partition_by_session_start`](Self::partition_by_session_start) but
    /// filters events by role. An event is included when:
    /// - it has no role tag (global event, visible to everyone), OR
    /// - its role tag matches `role`, OR
    /// - `role` has a synthetic suffix (`_iterN`, milestone id, or both) and no
    ///   exact match exists, in which case the event role is compared against
    ///   the role with progressively-stripped trailing `_…` segments until a
    ///   match is found (or fallback is exhausted), OR
    /// - `role` is `None` (no filter — backwards compat for single-role scenarios).
    ///
    /// The progressive-fallback design lets the loop driver construct unique,
    /// long role names like `implementation_m1_iter0` while the scenario file
    /// keeps short, human-friendly role tags like `implementation` — the
    /// mock-agent quietly walks down the chain until it finds events tagged
    /// with one of the suffix-stripped variants.
    pub fn partition_by_session_start_for_role(&self, role: Option<&str>) -> SessionTimeline<'_> {
        let mut historical = Vec::new();
        let mut live = Vec::new();
        let mut session_start: Option<&SessionStartData> = None;
        let mut session_start_meta: Option<&serde_yaml::Value> = None;
        let mut after_boundary = false;
        let exact_role_exists = role.is_some_and(|filter_role| {
            self.timeline.iter().any(|tagged| tagged.role.as_deref() == Some(filter_role))
        });
        let fallback_candidates: Vec<&str> = if exact_role_exists {
            Vec::new()
        } else {
            role.map(role_fallback_chain).unwrap_or_default()
        };

        for tagged in &self.timeline {
            // Check role filter: skip events tagged for a different role.
            if let Some(filter_role) = role {
                if let Some(ref event_role) = tagged.role {
                    let exact_match = event_role == filter_role;
                    let fallback_match = !exact_role_exists
                        && fallback_candidates.iter().any(|candidate| event_role == candidate);
                    if !exact_match && !fallback_match {
                        continue;
                    }
                }
                // Events with no role tag (tagged.role == None) pass through.
            }

            match &tagged.event {
                TimelineEvent::SessionStart {
                    session_start: data,
                    meta,
                } => {
                    if session_start.is_none() {
                        session_start = Some(data);
                        session_start_meta = meta.as_ref();
                    }
                    after_boundary = true;
                }
                _ => {
                    if after_boundary {
                        live.push(&tagged.event);
                    } else {
                        historical.push(&tagged.event);
                    }
                }
            }
        }

        SessionTimeline {
            historical,
            live,
            session_start,
            session_start_meta,
        }
    }

    /// Validate the scenario against ACP specification requirements
    pub fn validate_acp_requirements(&self) -> Result<(), String> {
        self.validate_acp_requirements_with_base(None)
    }

    /// Validate the scenario against ACP specification requirements with optional
    /// filesystem context (used to validate referenced resources).
    pub fn validate_acp_requirements_with_base(
        &self,
        base_dir: Option<&Path>,
    ) -> Result<(), String> {
        let mut session_start_seen: Option<&SessionStartData> = None;
        let effective_prompt_caps = compute_effective_prompt_caps(&self.acp);

        // Track loadSession capability alignment with timeline boundaries.
        let _load_session_enabled = self
            .acp
            .as_ref()
            .and_then(|a| a.capabilities.as_ref())
            .and_then(|c| c.load_session)
            .unwrap_or(false);

        // Validate ACP configuration if present
        if let Some(acp) = &self.acp {
            validate_acp_config(acp)?;
        }

        // Validate content blocks in timeline
        for tagged in &self.timeline {
            match &tagged.event {
                TimelineEvent::UserInputs { user_inputs, .. } => {
                    for input in user_inputs {
                        // Validate _meta field if present
                        if let Some(meta) = &input.meta {
                            validate_meta_field(meta)?;
                        }
                        if let Some(expected) = &input.expected_response {
                            validate_expected_prompt_response(expected)?;
                        }

                        match &input.input {
                            InputContent::Rich(blocks) => {
                                for block in blocks {
                                    validation::validate_rich_content_block(block, base_dir)?;
                                }
                                // Validate capability requirements for rich content
                                validation::validate_content_capabilities(
                                    blocks,
                                    &Some(effective_prompt_caps.clone()),
                                )?;
                            }
                            InputContent::Text(_) => {
                                // Text content is always allowed
                            }
                        }
                    }
                }
                TimelineEvent::LlmResponse {
                    llm_response, meta, ..
                } => {
                    // Validate _meta field if present
                    if let Some(meta) = meta {
                        validate_meta_field(meta)?;
                    }

                    for element in llm_response {
                        if let ResponseElement::Assistant { assistant } = element {
                            for step in assistant {
                                match &step.content {
                                    ContentBlock::Rich(block) => {
                                        validation::validate_rich_content_block(block, base_dir)?;
                                        validation::validate_content_capabilities(
                                            std::slice::from_ref(block),
                                            &Some(effective_prompt_caps.clone()),
                                        )?;
                                    }
                                    ContentBlock::Text(_) => {
                                        // Text content is always allowed
                                    }
                                }
                            }
                        }
                    }
                }
                TimelineEvent::SetModel { meta, .. } => {
                    // setModel is an unstable ACP feature - require explicit opt-in
                    if let Some(acp) = &self.acp {
                        if !acp.unstable.unwrap_or(false) {
                            return Err("setModel event requires unstable ACP features to be enabled (set 'unstable: true' in acp config)".to_string());
                        }
                    } else {
                        return Err("setModel event requires ACP configuration with unstable features enabled".to_string());
                    }
                    if let Some(meta) = meta {
                        validate_meta_field(meta)?;
                    }
                }
                TimelineEvent::AgentPermissionRequest {
                    agent_permission_request,
                    meta,
                } => {
                    // Validate permission request data
                    agent_permission_request.validate()?;
                    if let Some(meta) = meta {
                        validate_meta_field(meta)?;
                    }
                }
                TimelineEvent::AgentQuestion {
                    agent_question,
                    meta,
                } => {
                    // Validate the agentQuestion event structure.
                    agent_question.validate()?;
                    if let Some(meta) = meta {
                        validate_meta_field(meta)?;
                    }
                }
                TimelineEvent::AgentFileReads {
                    meta: Some(meta), ..
                } => {
                    validate_meta_field(meta)?;
                }
                TimelineEvent::AgentFileReads { .. } => {}
                TimelineEvent::Log {
                    meta: Some(meta), ..
                } => {
                    validate_meta_field(meta)?;
                }
                TimelineEvent::Log { .. } => {}
                TimelineEvent::Initialize { initialize } => {
                    if let Some(meta) = &initialize.meta {
                        validate_meta_field(meta)?;
                    }
                    if let Some(expected) = &initialize.expected_response {
                        if let Some(meta) = &expected.meta {
                            validate_meta_field(meta)?;
                        }
                    }
                }
                TimelineEvent::SessionStart {
                    session_start,
                    meta,
                } => {
                    if session_start_seen.is_some() {
                        return Err(
                            "Only a single sessionStart boundary is supported per scenario"
                                .to_string(),
                        );
                    }
                    session_start_seen = Some(session_start);
                    if let Some(meta) = meta {
                        validate_meta_field(meta)?;
                    }
                    if let Some(expected) = &session_start.expected_prompt_response {
                        validate_expected_prompt_response(expected)?;
                    }
                }
                TimelineEvent::AgentPlan {
                    meta: Some(meta), ..
                } => {
                    validate_meta_field(meta)?;
                }
                TimelineEvent::AgentPlan { .. } => {}
                TimelineEvent::SetMode {
                    meta: Some(meta), ..
                } => {
                    validate_meta_field(meta)?;
                }
                TimelineEvent::SetMode { .. } => {}
                TimelineEvent::EnterPlanMode {
                    enter_plan_mode,
                    meta,
                } => {
                    enter_plan_mode.validate()?;
                    if let Some(meta) = meta {
                        validate_meta_field(meta)?;
                    }
                }
                TimelineEvent::EnterMode { enter_mode, meta } => {
                    enter_mode.validate()?;
                    if let Some(meta) = meta {
                        validate_meta_field(meta)?;
                    }
                }
                _ => {} // Other events don't have content blocks to validate
            }
        }

        // Enforce alignment between capability advertisement and timeline usage.
        let has_session_boundary = session_start_seen.is_some();
        if let Some(acp_cfg) = &self.acp {
            if let Some(load_cap) = acp_cfg.capabilities.as_ref().and_then(|c| c.load_session) {
                if load_cap && !has_session_boundary {
                    return Err("acp.capabilities.loadSession is true but no sessionStart boundary was found in the timeline".to_string());
                }
                if !load_cap && has_session_boundary {
                    return Err("timeline contains sessionStart but acp.capabilities.loadSession is not enabled".to_string());
                }
            }
        }

        Ok(())
    }
}

/// Compute effective prompt capabilities, falling back to baseline when ACP config is absent.
fn compute_effective_prompt_caps(acp: &Option<AcpConfig>) -> AcpPromptCapabilities {
    acp.as_ref()
        .and_then(|a| a.capabilities.as_ref())
        .map(|caps| caps.effective_prompt_capabilities())
        .unwrap_or_else(|| AcpPromptCapabilities {
            image: Some(false),
            audio: Some(false),
            embedded_context: Some(false),
        })
}

/// Partitioned view of a scenario timeline around an optional sessionStart boundary.
#[derive(Debug)]
pub struct SessionTimeline<'a> {
    pub historical: Vec<&'a TimelineEvent>,
    pub live: Vec<&'a TimelineEvent>,
    pub session_start: Option<&'a SessionStartData>,
    pub session_start_meta: Option<&'a serde_yaml::Value>,
}

/// Validate _meta field structure
pub fn validate_meta_field(meta: &serde_yaml::Value) -> Result<(), String> {
    // Basic validation - _meta should be a mapping
    match meta {
        serde_yaml::Value::Mapping(_) => Ok(()),
        _ => Err("_meta field must be a mapping/object".to_string()),
    }
}

/// Validate expected prompt response blocks (sessionStart and per-userInputs)
fn validate_expected_prompt_response(expected: &ExpectedPromptResponse) -> Result<(), String> {
    if let Some(meta) = &expected.meta {
        validate_meta_field(meta)?;
    }
    if let Some(stop_reason) = &expected.stop_reason {
        if stop_reason.trim().is_empty() {
            return Err("expectedResponse.stopReason cannot be empty".to_string());
        }
    }
    if let Some(session_id) = &expected.session_id {
        if session_id.trim().is_empty() {
            return Err("expectedResponse.sessionId cannot be empty".to_string());
        }
    }
    Ok(())
}

/// Validate ACP configuration
pub fn validate_acp_config(acp: &AcpConfig) -> Result<(), String> {
    // Validate MCP server configurations
    if let Some(servers) = &acp.mcp_servers {
        let caps = acp.capabilities.as_ref().and_then(|c| c.mcp_capabilities.as_ref());
        for server in servers {
            if server.name.is_empty() {
                return Err("MCP server name cannot be empty".to_string());
            }
            // For stdio transport (command-based), validate command is present
            if server.command.is_some() && server.command.as_ref().unwrap().is_empty() {
                return Err(format!("MCP server '{}' has empty command", server.name));
            }
            // Validate environment variable names
            if let Some(env) = &server.env {
                for key in env.keys() {
                    if key.is_empty() {
                        return Err(
                            "MCP server environment variable name cannot be empty".to_string()
                        );
                    }
                    // Basic validation - environment variable names should not contain certain characters
                    if key.contains('=') || key.contains('\0') {
                        return Err(format!("Invalid environment variable name: {}", key));
                    }
                }
            }
            // If no command, treat as HTTP/SSE transport and require capability declarations
            if server.command.is_none() {
                match caps {
                    Some(mcp_caps)
                        if mcp_caps.http.unwrap_or(false) || mcp_caps.sse.unwrap_or(false) => {}
                    _ => {
                        return Err(format!(
                            "MCP server '{}' appears to use HTTP/SSE transport but neither http nor sse capability is enabled",
                            server.name
                        ));
                    }
                }
            }
        }
    }

    // Validate advertised models (optional; uses unstable ACP models)
    if let Some(models) = &acp.models {
        for m in models {
            if m.model_id.trim().is_empty() {
                return Err("acp.models entries must include a non-empty modelId".to_string());
            }
            if let Some(name) = &m.name {
                if name.trim().is_empty() {
                    return Err(format!("acp.models entry {} has an empty name", m.model_id));
                }
            }
        }
    }

    // Validate capabilities consistency
    if let Some(capabilities) = &acp.capabilities {
        // Validate MCP capabilities against server configurations
        if let Some(mcp_caps) = &capabilities.mcp_capabilities {
            // If SSE transport is enabled, warn (it's deprecated)
            if mcp_caps.sse.unwrap_or(false) {
                warn_sse_deprecated();
            }
        }
    }

    Ok(())
}

/// A declared participant in a multi-participant scenario
/// (Multi-Participant-Sessions M0). Referenced by the optional `as:` actor on
/// `userInputs` / `userEdits` / `userCommand` events; the harness maps each to a
/// `Participant` and drives delivery through `Session::deliver(from:)`.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ScenarioParticipant {
    /// Stable roster id used by an event's `as:` actor.
    pub id: String,
    /// Participant kind: `owner | collaborator | manager | channel | agent |
    /// human`. Defaults to `owner` when omitted.
    #[serde(default)]
    pub kind: Option<String>,
    /// Display name shown to the agent / UI (defaults to `id`). Spec field is
    /// `display`; `displayName` is accepted as an alias.
    #[serde(default, rename = "display", alias = "displayName")]
    pub display_name: Option<String>,
    /// Trust posture: `trusted | untrusted` (defaults follow the kind).
    #[serde(default)]
    pub trust: Option<String>,
    /// Session-Sharing M7: the share grant an invited collaborator/viewer holds
    /// (`view | suggest | drive`), governing what they may do once they join.
    #[serde(default)]
    pub grant: Option<ShareGrantMode>,
    /// The AH user id this participant maps to, when known.
    #[serde(default)]
    pub ah_user_id: Option<String>,
    /// Cross-Agent-Messaging M3: a resource/capability or responsibility this
    /// participant owns (e.g. `os=windows`, `staging-deploy`), used to resolve
    /// it as a cross-agent recipient.
    #[serde(default)]
    pub responsibility: Option<String>,
    /// Cross-Agent-Messaging M3: the org-context role this participant holds
    /// (governs authority and `role:` resolution).
    #[serde(default, rename = "orgRole")]
    pub org_role: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoConfig {
    pub init: Option<bool>,
    pub branch: Option<String>,
    pub dir: Option<String>,
    pub files: Option<Vec<FileSeed>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FileSeed {
    pub path: String,
    pub contents: serde_yaml::Value,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AhConfig {
    pub cmd: String,
    #[serde(default)]
    pub flags: Vec<String>,
    pub env: Option<HashMap<String, String>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerConfig {
    pub mode: Option<String>,
    pub llm_api_style: Option<String>,
    pub coalesce_thinking_with_tool_use: Option<bool>,
    /// Per-role LLM API Proxy configuration for multi-role scenarios.
    #[serde(default)]
    pub roles: Option<HashMap<String, RoleConfig>>,
    /// `true`: a request whose conversation is identical to one already
    /// answered (a client's retry after a timeout or a dropped connection) is
    /// answered with that same response again, without moving the scenario
    /// cursor (Scenario-Format.md, `server.replayRetries`).
    #[serde(default)]
    pub replay_retries: Option<bool>,
}

/// The placeholder that turns a `promptContains` literal into a PATTERN.
///
/// `${match:style}` stands for one bare token the live prompt supplies. It is
/// what lets ONE role definition serve a dynamic sibling SET — N structurally
/// identical nodes differing only by an id interpolated into the prompt — so a
/// scenario does not have to enumerate the fan-out and therefore does not
/// hardcode its width.
pub const PROMPT_MATCH_CAPTURE_PREFIX: &str = "${match:";

/// Why a `${match:…}` substitution could not be completed.
///
/// Deliberately data, not a message: the two callers report the same two
/// conditions with different context (the proxy names the ROLE whose captures
/// were consulted, the amp backend lists the captures it holds), and inlining
/// either phrasing here would force the other to be wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatchCaptureError {
    /// A `${match:` with no closing `}`.
    Unterminated,
    /// A well-formed placeholder naming a capture the lookup does not hold.
    UnknownCapture(String),
}

/// Substitute every `${match:name}` in `text` using `lookup`.
///
/// This is the SUBSTITUTER half of the `${match:…}` rule; [`parse_pattern`] and
/// [`match_segments_at`] are the MATCHER half. Both halves have to agree on
/// what a placeholder is, so they live in one crate. Two independent copies of
/// the substituter existed before — `llm-api-proxy`'s
/// `ScenarioSession::resolve_match_captures` and `amp-poc-backend`'s
/// `substitute_captures` — with the same ~25-line scan and the same semantics,
/// which is exactly the drift risk the shared matcher was created to remove.
///
/// An unknown name is an ERROR rather than a silent pass-through: a scenario
/// that names a capture its predicate does not declare is a typo, and quietly
/// writing `${match:styl}` into a file the loop then reads is a failure with no
/// explanation attached.
///
/// `lookup` is a closure rather than a map so callers can keep whatever
/// container they already have — the proxy holds a `BTreeMap`, the amp backend
/// an association list — without either allocating to call this.
pub fn substitute_match_captures(
    text: &str,
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<String, MatchCaptureError> {
    if !text.contains(PROMPT_MATCH_CAPTURE_PREFIX) {
        return Ok(text.to_string());
    }
    let mut resolved = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(PROMPT_MATCH_CAPTURE_PREFIX) {
        resolved.push_str(&rest[..start]);
        let body_start = start + PROMPT_MATCH_CAPTURE_PREFIX.len();
        let Some(end) = rest[body_start..].find('}') else {
            return Err(MatchCaptureError::Unterminated);
        };
        let name = &rest[body_start..body_start + end];
        let Some(value) = lookup(name) else {
            return Err(MatchCaptureError::UnknownCapture(name.to_string()));
        };
        resolved.push_str(&value);
        rest = &rest[body_start + end + 1..];
    }
    resolved.push_str(rest);
    Ok(resolved)
}

/// The separator between a role's declared name and the captures that pin one
/// INSTANCE of it (`explore#style=Minimalist`).
///
/// A role instance is a distinct playback cursor: two siblings matched by the
/// same pattern hold independent positions in the timeline, which is what makes
/// "per-match state" work without a role per sibling in the file.
pub const ROLE_INSTANCE_SEPARATOR: char = '#';

/// Whether `ch` may appear inside a `${match:…}` capture.
///
/// Deliberately a BARE TOKEN rather than "anything": the case this exists for is
/// an interpolated id (`M2`, `Minimalist`, `node-3`), and an unbounded capture
/// would happily swallow the rest of a prompt and make two siblings look like
/// one. It also keeps the instance name — which is a map key and a session key —
/// unambiguous to encode and to parse back.
fn is_capture_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-')
}

/// One piece of a parsed `promptContains` literal.
#[derive(Debug, Clone, PartialEq, Eq)]
enum PatternSegment {
    Literal(String),
    Capture(String),
}

/// Split a literal into its literal and `${match:…}` segments.
///
/// A `${match:` with no closing brace is NOT a capture — it stays literal text,
/// so a prompt that genuinely contains the sequence is still matchable.
fn parse_pattern(literal: &str) -> Vec<PatternSegment> {
    let mut segments = Vec::new();
    let mut rest = literal;
    while let Some(start) = rest.find(PROMPT_MATCH_CAPTURE_PREFIX) {
        let after = &rest[start + PROMPT_MATCH_CAPTURE_PREFIX.len()..];
        let Some(end) = after.find('}') else {
            break;
        };
        let name = &after[..end];
        if name.is_empty() || !name.chars().all(is_capture_char) {
            // Not a well-formed capture name: leave the text alone rather than
            // silently matching something the author did not write.
            let consumed = start + PROMPT_MATCH_CAPTURE_PREFIX.len();
            segments.push(PatternSegment::Literal(rest[..consumed].to_string()));
            rest = &rest[consumed..];
            continue;
        }
        if start > 0 {
            segments.push(PatternSegment::Literal(rest[..start].to_string()));
        }
        segments.push(PatternSegment::Capture(name.to_string()));
        rest = &after[end + 1..];
    }
    if !rest.is_empty() {
        segments.push(PatternSegment::Literal(rest.to_string()));
    }
    segments
}

/// Try to match `segments` against `haystack` starting exactly at `at`.
fn match_segments_at(
    segments: &[PatternSegment],
    haystack: &str,
    at: usize,
    captures: &mut BTreeMap<String, String>,
) -> bool {
    let Some((first, rest)) = segments.split_first() else {
        return true;
    };
    match first {
        PatternSegment::Literal(text) => {
            if !haystack[at..].starts_with(text.as_str()) {
                return false;
            }
            match_segments_at(rest, haystack, at + text.len(), captures)
        }
        PatternSegment::Capture(name) => {
            let run: String =
                haystack[at..].chars().take_while(|ch| is_capture_char(*ch)).collect();
            if run.is_empty() {
                return false;
            }
            // Longest first: with no trailing literal the capture is the whole
            // token, which is what `direction: ${match:style}\n` means.
            let mut end = run.len();
            while end > 0 {
                let candidate = &run[..end];
                let previous = captures.get(name).cloned();
                let consistent = previous.as_deref().is_none_or(|seen| seen == candidate);
                if consistent {
                    captures.insert(name.clone(), candidate.to_string());
                    if match_segments_at(rest, haystack, at + end, captures) {
                        return true;
                    }
                    match previous {
                        Some(previous) => captures.insert(name.clone(), previous),
                        None => captures.remove(name),
                    };
                }
                end -= 1;
                while end > 0 && !run.is_char_boundary(end) {
                    end -= 1;
                }
            }
            false
        }
    }
}

/// Find `segments` anywhere in `haystack`, recording any captures.
fn capture_pattern_in(
    segments: &[PatternSegment],
    haystack: &str,
    captures: &mut BTreeMap<String, String>,
) -> bool {
    // A pattern that is one plain literal is exactly `contains`, and is by far
    // the common case, so it does not pay for the scan.
    if let [PatternSegment::Literal(text)] = segments {
        return haystack.contains(text.as_str());
    }
    let anchors: Vec<usize> = match segments.first() {
        Some(PatternSegment::Literal(text)) => {
            haystack.match_indices(text.as_str()).map(|(index, _)| index).collect()
        }
        _ => (0..=haystack.len()).filter(|index| haystack.is_char_boundary(*index)).collect(),
    };
    for anchor in anchors {
        let mut attempt = captures.clone();
        if match_segments_at(segments, haystack, anchor, &mut attempt) {
            *captures = attempt;
            return true;
        }
    }
    false
}

/// One or more literals a prompt is matched against.
///
/// Accepts a bare string for the common single-marker case and a list when a
/// role can only be told apart by a combination of markers.
///
/// A literal may carry `${match:name}` placeholders, which capture one bare
/// token out of the live prompt. That is how one role definition serves a
/// dynamic sibling set: the captured values name the INSTANCE, and each
/// instance gets its own playback cursor.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum PromptMatch {
    One(String),
    All(Vec<String>),
}

impl PromptMatch {
    /// The literals, in declaration order.
    pub fn literals(&self) -> &[String] {
        match self {
            Self::One(_) => std::slice::from_ref(self.single()),
            Self::All(values) => values,
        }
    }

    fn single(&self) -> &String {
        match self {
            Self::One(value) => value,
            Self::All(_) => unreachable!("single() is only reached for the One variant"),
        }
    }

    /// The one literal this match names, or `None` when it names several.
    ///
    /// For a reader that wants to quote a role's marker back — "this role is
    /// named by exactly this text" — rather than test a prompt against it. A
    /// list has no single answer, and returning its first would let a role that
    /// had grown a second marker keep passing an assertion about its first.
    pub fn sole_literal(&self) -> Option<&str> {
        match self {
            Self::One(value) => Some(value.as_str()),
            Self::All(values) => match values.as_slice() {
                [only] => Some(only.as_str()),
                _ => None,
            },
        }
    }

    /// Whether every literal appears in `haystack`.
    pub fn all_present_in(&self, haystack: &str) -> bool {
        self.captures_in(haystack).is_some()
    }

    /// Whether any literal appears in `haystack`.
    ///
    /// Used for `promptExcludes`, which is deliberately LITERAL: a role is
    /// disqualified by text the prompt carries, and a pattern there would mean
    /// "disqualified by something shaped like this", which no scenario needs and
    /// which would make an exclusion hard to read.
    pub fn any_present_in(&self, haystack: &str) -> bool {
        self.literals().iter().any(|needle| haystack.contains(needle.as_str()))
    }

    /// The captures this match makes against `haystack`, or `None` when it does
    /// not match.
    ///
    /// Every literal must match the SAME text, and a capture name that occurs in
    /// more than one literal must capture the same value in each — otherwise two
    /// unrelated siblings whose prompts each satisfy half the markers would
    /// select one role instance between them.
    ///
    /// A match with no placeholders returns an empty map, which is how a plain
    /// `promptContains` keeps behaving exactly as it did.
    pub fn captures_in(&self, haystack: &str) -> Option<BTreeMap<String, String>> {
        let mut captures = BTreeMap::new();
        for literal in self.literals() {
            let segments = parse_pattern(literal);
            if !capture_pattern_in(&segments, haystack, &mut captures) {
                return None;
            }
        }
        Some(captures)
    }

    /// Whether any literal carries a `${match:…}` placeholder.
    pub fn is_pattern(&self) -> bool {
        self.literals().iter().any(|literal| {
            parse_pattern(literal).iter().any(|s| matches!(s, PatternSegment::Capture(_)))
        })
    }
}

/// The instance name for `role` under `captures`.
///
/// `explore` with `{style: Minimalist}` becomes `explore#style=Minimalist`. With
/// no captures the role's own name is returned unchanged, so a scenario that
/// uses no patterns sees no new names anywhere.
pub fn role_instance_name(role: &str, captures: &BTreeMap<String, String>) -> String {
    if captures.is_empty() {
        return role.to_string();
    }
    let encoded = captures
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join(";");
    format!("{role}{ROLE_INSTANCE_SEPARATOR}{encoded}")
}

/// The declared role name behind a possibly-instantiated one.
///
/// Everything that looks a role up in `server.roles`, or compares it against a
/// `parentRole`, reads this rather than the instance name.
pub fn role_base_name(role: &str) -> &str {
    role.split_once(ROLE_INSTANCE_SEPARATOR).map(|(base, _)| base).unwrap_or(role)
}

/// The captures encoded in a role instance name.
pub fn role_instance_captures(role: &str) -> BTreeMap<String, String> {
    let Some((_, encoded)) = role.split_once(ROLE_INSTANCE_SEPARATOR) else {
        return BTreeMap::new();
    };
    encoded
        .split(';')
        .filter_map(|entry| entry.split_once('='))
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
}

/// Per-role LLM API configuration for multi-role scenarios.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoleConfig {
    pub llm_api_style: Option<String>,
    pub match_header: Option<MatchHeaderConfig>,
    /// Text that must appear in the system prompt or first user message for a
    /// request to be identified as belonging to this role.
    /// Used for sub-agent detection: sub-agents have different system prompts.
    ///
    /// A LIST requires every entry to appear, which is what separates two roles
    /// whose prompts share a header — an orchestration loop dispatches the same
    /// reviewer template twice with only the lens differing, and a single
    /// marker cannot tell those apart.
    pub prompt_contains: Option<PromptMatch>,
    /// Text that must NOT appear.
    ///
    /// The counterpart to a shared header: where one role's prompt is a strict
    /// superset of another's markers, the narrower role is named by what it
    /// lacks rather than by inventing a marker the prompt does not carry.
    pub prompt_excludes: Option<PromptMatch>,
    /// Stable tool-call ID whose result, when submitted by another role, must
    /// wait until this role has reached a terminal model response.
    ///
    /// This is a scenario-level causal barrier for concurrent parent/child
    /// rollouts. Matching the provider-neutral tool-call ID avoids scheduling
    /// delays: the child continues through all of its scripted turns, while the
    /// parent request carrying (for example) a spawn result is released only
    /// after the child terminal response is ready.
    pub parent_waits_for_terminal_after_tool: Option<String>,
    /// Role that owns the parent tool call named by
    /// [`Self::parent_waits_for_terminal_after_tool`].
    ///
    /// Requiring an explicit parent prevents a sibling role whose cumulative
    /// request history happens to contain the same result from selecting or
    /// releasing this role's terminal barrier.
    pub parent_role: Option<String>,
    /// When true, the LlmMockServer holds this role's terminal, tool-free
    /// response after scenario playback until an `interrupt_agent` turn has
    /// executed. The scenario fails explicitly if that boundary does not arrive
    /// before the transport safety deadline. Tool-bearing responses flow
    /// immediately so the role can initialize and complete its scripted tools.
    pub hold_until_interrupt: Option<bool>,
    /// This role is routed by the test harness's `test-key-<role>` API key (or
    /// an `X-AH-E2E-Role` header) rather than by what its prompt SAYS.
    ///
    /// It exists so that "no content predicate" cannot happen by OMISSION.
    /// Scenario load refuses a role that declares neither `promptContains` nor
    /// `promptExcludes` nor one of the explicit routing keys, because a role
    /// with no predicate at all is the door through which ordinal matching —
    /// "answer the third request" — comes back, and under fan-out that passes
    /// locally and flakes in CI.
    pub match_api_key: Option<bool>,
    /// Wall-clock delay, in milliseconds, the LlmMockServer waits before it
    /// returns each response it plays for this role.
    ///
    /// The mock otherwise answers as fast as it can, so two conversations an
    /// agent runs concurrently (a persistent agent and a fork of it, for
    /// example) finish before either can be observed waiting on the other. A
    /// delay held per role makes their requests overlap for a known interval,
    /// which is what lets a test assert that neither blocked the other. The
    /// delay is applied outside the scenario player's lock, so a delayed role
    /// never holds up another role's playback.
    pub response_delay_ms: Option<u64>,
    /// This role answers the agent's **context compactions** (Enabled
    /// Practices EP16, `specs/Persistent-Agents.md` § "Bounding an
    /// Accumulating Agent: Compaction").
    ///
    /// A compaction is a request the agent makes on its own conversation, not
    /// a turn of it, so a compaction role differs from an ordinary one in four
    /// ways:
    ///
    /// - It also matches a **remote** compaction request — Codex's
    ///   `POST /responses/compact`, or a Responses request whose input carries a
    ///   `compaction_trigger` item — routed to it ahead of every other
    ///   predicate, including the API key. `compaction: true` alone is
    ///   therefore a routing predicate: it matches remote compactions only.
    ///   A LOCAL compaction is an ordinary summarisation request and is matched
    ///   by `promptContains` as usual (naming the instructions the substrate
    ///   carried, or the agent's own summarisation prompt).
    /// - A request it answers is never classified as a utility request (the
    ///   mock otherwise answers summarisation-looking requests itself).
    /// - It is never remembered as the conversation's role: the agent's next
    ///   turn after a compaction belongs to the conversation's own role again.
    /// - Its reply to a remote compaction is shaped as one `compaction` output
    ///   item whose `encrypted_content` is the scripted assistant text, which
    ///   the agent echoes back on its next request as the compacted context.
    pub compaction: Option<bool>,
}

impl RoleConfig {
    /// Whether this role answers the agent's context compactions.
    pub fn is_compaction_role(&self) -> bool {
        self.compaction == Some(true)
    }

    /// Whether this role says how a request is recognised as belonging to it.
    ///
    /// Content first (`promptContains` / `promptExcludes`), and otherwise an
    /// EXPLICIT declaration that the harness routes it by key or header.
    pub fn declares_routing_predicate(&self) -> bool {
        self.prompt_contains.is_some()
            || self.prompt_excludes.is_some()
            || self.match_header.is_some()
            || self.match_api_key == Some(true)
            || self.is_compaction_role()
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct MatchHeaderConfig {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpConfig {
    pub capabilities: Option<AcpCapabilities>,
    pub cwd: Option<String>,
    pub mcp_servers: Option<Vec<McpServerConfig>>,
    pub unstable: Option<bool>,
    #[serde(default)]
    pub models: Option<Vec<AcpModelInfo>>,
    /// Replay the timeline in real time over ACP (`acp.realTime: true`).
    ///
    /// Off by default: a `session/prompt` streams the turn's updates at once
    /// and answers, whatever `relativeTime` / `baseTimeDelta` the timeline
    /// declares, which keeps scenario tests fast. On, the mock agent sends
    /// each update when the timeline schedules it and holds the turn until
    /// the last one, so a client sees a turn that runs for its declared time;
    /// a `session/cancel` during it ends the turn promptly, answered with
    /// `stopReason: cancelled`.
    #[serde(default)]
    pub real_time: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpCapabilities {
    pub load_session: Option<bool>,
    pub prompt_capabilities: Option<AcpPromptCapabilities>,
    pub mcp_capabilities: Option<AcpMcpCapabilities>,
}

impl AcpCapabilities {
    /// Get the effective prompt capabilities, ensuring baseline support
    pub fn effective_prompt_capabilities(&self) -> AcpPromptCapabilities {
        self.prompt_capabilities.clone().unwrap_or(AcpPromptCapabilities {
            // Baseline: all agents MUST support text and resource_link
            image: Some(false),
            audio: Some(false),
            embedded_context: Some(false),
        })
    }
}

#[allow(clippy::disallowed_methods)]
fn warn_sse_deprecated() {
    eprintln!("Warning: SSE transport for MCP is deprecated in ACP");
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpPromptCapabilities {
    pub image: Option<bool>,
    pub audio: Option<bool>,
    pub embedded_context: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpMcpCapabilities {
    pub http: Option<bool>,
    pub sse: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerConfig {
    pub name: String,
    pub command: Option<String>,
    pub args: Option<Vec<String>>,
    pub env: Option<HashMap<String, String>>,
}

/// Optional model catalog advertised by the mock ACP agent.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpModelInfo {
    pub model_id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

/// Channel inbound event — simulates a user message arriving on a channel.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelInboundData {
    pub channel: String,
    pub content: String,
    #[serde(default)]
    pub sender: Option<String>,
    #[serde(default)]
    pub thread_id: Option<String>,
}

/// Presence change event — simulates user switching active channel.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PresenceChangeData {
    pub active_channel: String,
}

/// Fleet configuration for multi-executor scenarios.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FleetConfig {
    pub shape: HashMap<String, FleetShapeEntry>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub workspace_fixture: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FleetShapeEntry {
    pub min: u32,
    pub max: u32,
}

/// Channel outbound assertion data.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelOutboundAssertion {
    pub channel: String,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub content_contains: Option<String>,
}

/// A timeline event optionally tagged with a role for multi-role scenarios.
#[derive(Debug, Clone, Deserialize)]
pub struct TaggedTimelineEvent {
    /// Optional role identifier for multi-role scenarios.
    /// When present, this event is consumed only by the agent session
    /// assigned to this role. When absent, the event is processed by
    /// the test harness (assertions, channel events, etc.).
    #[serde(default)]
    pub role: Option<String>,

    /// The actual timeline event.
    #[serde(flatten)]
    pub event: TimelineEvent,
}

impl From<TimelineEvent> for TaggedTimelineEvent {
    fn from(event: TimelineEvent) -> Self {
        Self { role: None, event }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum TimelineEvent {
    /// Unified llmResponse section
    LlmResponse {
        #[serde(rename = "llmResponse")]
        llm_response: Vec<ResponseElement>,
        #[serde(rename = "_meta")]
        meta: Option<serde_yaml::Value>,
    },
    /// Object-based userInputs event
    UserInputs {
        #[serde(rename = "userInputs")]
        user_inputs: Vec<UserInputEntry>,
    },
    AgentToolUse {
        #[serde(rename = "agentToolUse")]
        agent_tool_use: ToolUseData,
        #[serde(rename = "_meta")]
        meta: Option<serde_yaml::Value>,
    },
    AgentEdits {
        #[serde(rename = "agentEdits")]
        agent_edits: AgentEditsData,
        #[serde(rename = "_meta")]
        meta: Option<serde_yaml::Value>,
    },
    /// ACP initialize capability negotiation
    Initialize {
        #[serde(rename = "initialize")]
        initialize: InitializeData,
    },
    /// ACP session boundary marker for loadSession functionality
    SessionStart {
        #[serde(rename = "sessionStart")]
        session_start: SessionStartData,
        #[serde(rename = "_meta")]
        meta: Option<serde_yaml::Value>,
    },
    /// Agent plan creation/updates
    AgentPlan {
        #[serde(rename = "agentPlan")]
        agent_plan: AgentPlanData,
        #[serde(rename = "_meta")]
        meta: Option<serde_yaml::Value>,
    },
    /// Mode switching
    SetMode {
        #[serde(rename = "setMode")]
        set_mode: SetModeData,
        #[serde(rename = "_meta")]
        meta: Option<serde_yaml::Value>,
    },
    /// Drive the agent into its Plan mode via that agent's NATIVE mechanism
    /// (Agent-Capability-Model CM0). Sugar for `enterMode { modeId: plan,
    /// requiresMode: plan }`: carries the same agent-restriction metadata and,
    /// unless overridden, targets and predicates on the `plan` mode.
    EnterPlanMode {
        #[serde(rename = "enterPlanMode")]
        enter_plan_mode: EnterModeData,
        #[serde(rename = "_meta")]
        meta: Option<serde_yaml::Value>,
    },
    /// Drive the agent into a named mode via that agent's NATIVE mechanism
    /// (Agent-Capability-Model CM0). Carries agent-restriction metadata so ONE
    /// scenario serves multiple agents: agents that do not match the restriction,
    /// or genuinely lack the mode, SKIP it as a benign no-op (not an error).
    EnterMode {
        #[serde(rename = "enterMode")]
        enter_mode: EnterModeData,
        #[serde(rename = "_meta")]
        meta: Option<serde_yaml::Value>,
    },
    /// Model switching (unstable)
    SetModel {
        #[serde(rename = "setModel")]
        set_model: SetModelData,
        #[serde(rename = "_meta")]
        meta: Option<serde_yaml::Value>,
    },
    /// User cancel session
    UserCancelSession {
        #[serde(rename = "userCancelSession")]
        user_cancel_session: bool,
    },
    /// Agent file reads simulation (translates to one or more file read operations)
    AgentFileReads {
        #[serde(rename = "agentFileReads")]
        agent_file_reads: AgentFileReadsData,
        #[serde(rename = "_meta")]
        meta: Option<serde_yaml::Value>,
    },
    AgentPermissionRequest {
        #[serde(rename = "agentPermissionRequest")]
        agent_permission_request: AgentPermissionRequestData,
        #[serde(rename = "_meta")]
        meta: Option<serde_yaml::Value>,
    },
    /// Agent asks the user one or more questions (agent-agnostic surface over
    /// each agent's concrete question mechanism). See
    /// specs/Agent-Question-Automation.md.
    AgentQuestion {
        #[serde(rename = "agentQuestion")]
        agent_question: AgentQuestionData,
        #[serde(rename = "_meta")]
        meta: Option<serde_yaml::Value>,
    },
    Assert {
        assert: AssertionData,
    },
    Status {
        status: String,
    },
    Log {
        log: String,
        #[serde(rename = "_meta")]
        meta: Option<serde_yaml::Value>,
    },
    AdvanceMs {
        #[serde(rename = "baseTimeDelta", alias = "advanceMs")]
        base_time_delta: u64,
    },
    Screenshot {
        screenshot: String,
    },
    Merge {
        merge: bool,
    },
    /// Simulated channel inbound message (unified E2E test)
    ChannelInbound {
        #[serde(rename = "channelInbound")]
        channel_inbound: ChannelInboundData,
    },
    /// Simulated presence change (unified E2E test)
    PresenceChange {
        #[serde(rename = "presenceChange")]
        presence_change: PresenceChangeData,
    },
    /// Cross-Agent and Human Messaging (M3): an agent sends a message to a
    /// recipient (the outbound `ah agent command message` path). When `as` names
    /// a peer/resource agent and `to` is the session under test, this simulates
    /// an inbound cross-agent message delivered the agent message tag (`[agent message from … via Agent Harbor, not typed by the operator]`).
    AgentMessageSend {
        #[serde(rename = "agentMessageSend")]
        agent_message_send: AgentMessageSendData,
    },
    /// Cross-Agent and Human Messaging (M3): a human recipient replies to an
    /// agent's message; the reply returns attributed as a `ChannelParticipant`.
    HumanReply {
        #[serde(rename = "humanReply")]
        human_reply: HumanReplyData,
    },
    /// Read-Only Viewer (Session-Sharing M4): a viewer opens a shared read-only
    /// view of the session — either `live` (SSE replay-from-cursor then tail) or
    /// `completed` (AHR replay). Drives a real viewer connection in the harness;
    /// used to assert presence, replay-from-cursor, and redaction.
    ViewerAttach {
        #[serde(rename = "viewerAttach")]
        viewer_attach: ViewerAttachData,
    },
    /// Read-Only Viewer (Session-Sharing M4): a viewer closes its shared view.
    ViewerDetach {
        #[serde(rename = "viewerDetach")]
        viewer_detach: ViewerDetachData,
    },
    /// Share Control (Session-Sharing M7): the owner mints a capability grant
    /// (`POST /api/v1/sessions/{id}/shares`). Drives a real grant so later
    /// `participantJoin` / `viewerAttach` events can reference it and
    /// `assert.audit` can validate the mint record.
    ShareCreate {
        #[serde(rename = "shareCreate")]
        share_create: ShareCreateData,
    },
    /// Share Control (Session-Sharing M7): the owner revokes a grant
    /// (`DELETE /api/v1/sessions/{id}/shares/{grant_id}`), invalidating its
    /// token without touching the session.
    ShareRevoke {
        #[serde(rename = "shareRevoke")]
        share_revoke: ShareRevokeData,
    },
    /// Share Control (Session-Sharing M7): a grantee opens a link and joins the
    /// session roster (emits the join announcement). The roster change is real
    /// so `assert.roster` reflects it.
    ParticipantJoin {
        #[serde(rename = "participantJoin")]
        participant_join: ParticipantJoinData,
    },
    /// Share Control (Session-Sharing M7): the owner acts on the roster —
    /// removing a participant or downgrading their authority (the participant
    /// DELETE/PATCH endpoint). Drives a real roster change validated by
    /// `assert.roster`.
    ParticipantControl {
        #[serde(rename = "participantControl")]
        participant_control: ParticipantControlData,
    },
    /// Moderated Driving (Session-Sharing M9): a suggester proposes a message
    /// for approval. The proposal enters the approval queue and is **not**
    /// delivered to the agent. Maps to `POST /api/v1/sessions/{id}/suggestions`.
    SuggestPropose {
        #[serde(rename = "suggestPropose")]
        suggest_propose: SuggestProposeData,
    },
    /// Moderated Driving (Session-Sharing M9): an approver resolves a pending
    /// proposal — approve / edit-and-approve (deliver with nested attribution)
    /// or dismiss (never delivered). Maps to
    /// `POST /api/v1/sessions/{id}/suggestions/{sid}/{approve|dismiss}`.
    SuggestResolve {
        #[serde(rename = "suggestResolve")]
        suggest_resolve: SuggestResolveData,
    },
    Complete {
        complete: bool,
    },
}

/// `suggestPropose` event data (Session-Sharing M9, Scenario-Format
/// §"Moderated driving — propose / edit / submit").
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SuggestProposeData {
    /// The suggester participant id.
    #[serde(default, rename = "as")]
    pub as_actor: Option<String>,
    /// The proposed message content.
    pub input: String,
    /// Optional stable handle a later `suggestResolve.proposal` references.
    #[serde(default)]
    pub id: Option<String>,
    /// When `true`, the scenario expects the approval policy to auto-approve
    /// this proposal on submit (delivered immediately without a
    /// `suggestResolve`).
    #[serde(default)]
    pub expect_auto_approve: bool,
}

/// The decision an approver renders on a pending proposal (Session-Sharing M9).
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum SuggestDecisionKind {
    /// Deliver the proposal verbatim.
    #[default]
    Approve,
    /// Deliver an edited version (`editedInput`).
    EditAndApprove,
    /// Reject the proposal; never delivered.
    Dismiss,
}

/// `suggestResolve` event data (Session-Sharing M9). An approver resolves a
/// pending proposal referenced by its `suggestPropose` handle.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SuggestResolveData {
    /// The approver participant id.
    #[serde(default, rename = "as")]
    pub as_actor: Option<String>,
    /// The `suggestPropose` handle whose proposal is resolved.
    pub proposal: String,
    /// Approve / edit-and-approve / dismiss.
    #[serde(default)]
    pub decision: SuggestDecisionKind,
    /// The edited message to deliver (required for `edit_and_approve`).
    #[serde(default)]
    pub edited_input: Option<String>,
    /// Optional dismiss reason returned to the suggester.
    #[serde(default)]
    pub reason: Option<String>,
}

/// The capability mode a `shareCreate` grant confers (Session-Sharing M7).
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum ShareGrantMode {
    /// Read-only projection of the session stream.
    #[default]
    View,
    /// May propose messages into an approval queue (moderated driving).
    Suggest,
    /// May steer the agent directly (collaborative driving).
    Drive,
}

/// The audience scope a `shareCreate` grant is gated to (Session-Sharing M7).
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ShareGrantScope {
    /// People in the owning organization (never redacted).
    #[default]
    OrgMembers,
    /// Any signed-in user with the link (external, redacted).
    SignedIn,
    /// Anyone with the link, including anonymous viewers (external, redacted).
    AnyoneWithLink,
}

/// `shareCreate` event data (Session-Sharing M7, Scenario-Format §"Sharing and
/// roster events"). Maps to `POST /api/v1/sessions/{id}/shares`.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ShareCreateData {
    /// The minter participant id. Defaults to the owner.
    #[serde(default, rename = "as")]
    pub as_actor: Option<String>,
    /// The capability mode to grant (`view` | `suggest` | `drive`).
    #[serde(default)]
    pub mode: ShareGrantMode,
    /// The audience scope to grant.
    #[serde(default)]
    pub scope: ShareGrantScope,
    /// Optional time-to-live (e.g. `24h`, `7d`, `1h`); omitted = no expiry.
    #[serde(default)]
    pub ttl: Option<String>,
    /// Optional stable handle later events (`shareRevoke.grant`,
    /// `participantJoin.via`) reference.
    #[serde(default)]
    pub id: Option<String>,
}

/// `shareRevoke` event data (Session-Sharing M7). Maps to
/// `DELETE /api/v1/sessions/{id}/shares/{grant_id}`.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ShareRevokeData {
    /// The revoking participant id. Defaults to the owner.
    #[serde(default, rename = "as")]
    pub as_actor: Option<String>,
    /// The `shareCreate` handle whose grant is revoked.
    pub grant: String,
}

/// `participantJoin` event data (Session-Sharing M7). A grantee opens a link
/// and joins the roster; the runner emits the join announcement.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ParticipantJoinData {
    /// The joining participant id.
    #[serde(default, rename = "as")]
    pub as_actor: Option<String>,
    /// The `shareCreate` handle the join opens through.
    #[serde(default)]
    pub via: Option<String>,
    /// An explicit grant id, when the join does not reference a `shareCreate`
    /// handle (`via`).
    #[serde(default)]
    pub grant: Option<String>,
}

/// The action an owner takes on a roster participant (Session-Sharing M7).
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum ParticipantControlAction {
    /// Remove the participant from the session (roster transition → `left`).
    #[default]
    Remove,
    /// Downgrade the participant's authority (e.g. drive → suggest/view).
    Downgrade,
}

/// `participantControl` event data (Session-Sharing M7). An owner removes or
/// downgrades a participant via the participant DELETE/PATCH endpoint.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ParticipantControlData {
    /// The acting owner participant id. Defaults to the owner.
    #[serde(default, rename = "as")]
    pub as_actor: Option<String>,
    /// The target participant id being controlled.
    pub participant: String,
    /// Remove or downgrade.
    #[serde(default)]
    pub action: ParticipantControlAction,
    /// For `downgrade`: the mode the participant is downgraded to
    /// (`suggest` | `view`).
    #[serde(default)]
    pub to_mode: Option<ShareGrantMode>,
}

/// `agentMessageSend` event data (Cross-Agent-Messaging M3, Scenario-Format
/// §"Cross-agent and human messaging").
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AgentMessageSendData {
    /// The sending agent participant id. Defaults to the session's agent.
    #[serde(default, rename = "as")]
    pub as_actor: Option<String>,
    /// The recipient descriptor (`os=windows` / `staging-deploy` / `role:sre` /
    /// `id:...`), or a declared participant id.
    pub to: String,
    /// The message body.
    pub input: String,
    /// `await`: park for a reply.
    #[serde(default, rename = "await")]
    pub await_reply: bool,
    /// The org-context request category, if named.
    #[serde(default)]
    pub category: Option<String>,
    /// `--advisory`: force the recipient-side approval gate.
    #[serde(default)]
    pub advisory: bool,
    /// Optional stable handle other events (`humanReply.replyTo`) reference.
    #[serde(default)]
    pub id: Option<String>,
}

/// `humanReply` event data (Cross-Agent-Messaging M3).
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HumanReplyData {
    /// The replying human participant id.
    #[serde(default, rename = "as")]
    pub as_actor: Option<String>,
    /// The `agentMessageSend` handle this reply answers.
    pub reply_to: String,
    /// The reply body.
    pub input: String,
}

/// The mode a viewer attaches in (Read-Only Viewer, Session-Sharing M4).
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum ViewerMode {
    /// Live SSE view: replay from the durable cursor, then tail live.
    #[default]
    Live,
    /// Completed replay: the AHR recording plus conversation/diff/snapshots.
    Completed,
}

/// `viewerAttach` event data (Read-Only Viewer, Session-Sharing M4,
/// Scenario-Format §"Sharing and roster events").
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ViewerAttachData {
    /// The viewer participant id opening the shared view.
    #[serde(default, rename = "as")]
    pub as_actor: Option<String>,
    /// Whether the viewer joins a `live` session or replays a `completed` one.
    #[serde(default)]
    pub mode: ViewerMode,
    /// The `shareCreate` handle (or an anonymous token) the view is opened
    /// through. Optional until the M6 permalink/token model lands.
    #[serde(default)]
    pub via: Option<String>,
    /// Optional stable handle a later `viewerDetach` references.
    #[serde(default)]
    pub id: Option<String>,
}

/// `viewerDetach` event data (Read-Only Viewer, Session-Sharing M4).
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ViewerDetachData {
    /// The viewer participant id whose shared view is closing.
    #[serde(default, rename = "as")]
    pub as_actor: Option<String>,
    /// The `viewerAttach` handle this detach closes, when the attach named one.
    #[serde(default)]
    pub viewer: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum ResponseElement {
    #[serde(rename = "think")]
    Think { think: Vec<ThinkingStep> },
    #[serde(rename = "assistant")]
    Assistant { assistant: Vec<AssistantStep> },
    #[serde(rename = "agentToolUse")]
    AgentToolUse { agent_tool_use: ToolUseData },
    #[serde(rename = "agentEdits")]
    AgentEdits { agent_edits: AgentEditsData },
    #[serde(rename = "toolResult")]
    ToolResult { tool_result: ToolResultData },
    #[serde(rename = "error")]
    Error { error: ErrorData },
    #[serde(rename = "agentPlan")]
    AgentPlan { agent_plan: AgentPlanData },
    /// Hold this response before it is delivered (Scenario-Format.md,
    /// `hold`). Declared before `usage` so `usage` stays the last variant.
    #[serde(rename = "hold")]
    Hold { hold: HoldData },
    /// What this turn COST, as a directive to the mocked provider.
    ///
    /// `TokenUsage` elsewhere in this file describes what the agent is expected
    /// to REPORT. Here it is the other direction: the mock emits exactly these
    /// numbers in the `usage` block of the response it serves, in whichever
    /// dialect the client speaks. Without it the `usage` the proxy sends is a
    /// hardcoded literal, and no scenario can say "this turn burned 40k tokens"
    /// — which is what every budget test needs before it can be written at all.
    ///
    /// Declared last so an element carrying any other key cannot land here.
    #[serde(rename = "usage")]
    Usage { usage: TokenUsage },
}

/// `(milliseconds, text)`
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ThinkingStep {
    #[serde(rename = "relativeTime", alias = "timestamp")]
    pub relative_time: u64,
    #[serde(alias = "text")]
    pub content: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct AssistantStep {
    #[serde(rename = "relativeTime", alias = "timestamp")]
    pub relative_time: u64,
    #[serde(rename = "content", alias = "text")]
    pub content: ContentBlock,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(untagged)]
pub enum ContentBlock {
    /// Simple text content
    Text(String),
    /// Rich content block with type and fields
    Rich(RichContentBlock),
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", tag = "type")]
pub enum RichContentBlock {
    Text {
        text: String,
        annotations: Option<Vec<ContentAnnotation>>,
    },
    Image {
        #[serde(rename = "mimeType")]
        mime_type: String,
        path: Option<String>,
        data: Option<String>, // base64 encoded
    },
    Audio {
        #[serde(rename = "mimeType")]
        mime_type: String,
        path: Option<String>,
        data: Option<String>, // base64 encoded
    },
    Resource {
        resource: EmbeddedResource,
    },
    ResourceLink {
        uri: String,
        name: String,
        #[serde(rename = "mimeType")]
        mime_type: Option<String>,
        title: Option<String>,
        description: Option<String>,
        size: Option<u64>,
        annotations: Option<Vec<ContentAnnotation>>,
    },
    Diff {
        path: String,
        #[serde(rename = "oldText")]
        old_text: Option<String>,
        #[serde(rename = "newText")]
        new_text: String, // Required per ACP spec
    },
    Plan {
        entries: Vec<PlanEntry>,
    },
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentAnnotation {
    pub priority: Option<f64>,
    pub audience: Option<Vec<String>>,
    pub metadata: Option<HashMap<String, serde_yaml::Value>>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbeddedResource {
    pub uri: String,
    pub mime_type: String,
    pub text: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgressStep {
    #[serde(rename = "relativeTime", alias = "timestamp")]
    pub relative_time: u64,
    #[serde(alias = "text", alias = "content")]
    pub message: String,
    /// Optional expected content to validate against streamed tool updates.
    #[serde(default)]
    pub expect_output: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolUseData {
    #[serde(rename = "toolName")]
    pub tool_name: String,
    #[serde(default)]
    pub args: HashMap<String, serde_yaml::Value>,
    /// Optional stable tool call id if provided by scenario author.
    #[serde(rename = "toolCallId", default)]
    pub tool_call_id: Option<String>,
    pub progress: Option<Vec<ProgressStep>>,
    pub result: Option<serde_yaml::Value>,
    pub status: Option<String>,
    pub tool_execution: Option<ToolExecution>,
    #[serde(default)]
    pub meta: Option<serde_yaml::Value>,
    /// `true` sends the call under exactly `tool_name` with exactly `args`,
    /// with no agent tool-profile mapping and no reconciliation against the
    /// tools the agent declared (Scenario-Format.md, `agentToolUse`). A
    /// scenario scripts a model that attempts a tool it was not offered, or a
    /// third-party tool no profile knows, this way.
    #[serde(default)]
    pub verbatim: bool,
    /// `NAME: REGEX` values a later scripted string reads as
    /// `${capture:NAME}`: REGEX's first group (or whole match) in the result
    /// the agent sent back for this call. Requires `tool_call_id`; checked by
    /// the loader when the scenario is read.
    #[serde(default)]
    /// Boxed: `ResponseElement::AgentToolUse` carries this struct inline, and
    /// the map would otherwise grow every variant of that enum.
    pub capture: Option<Box<std::collections::BTreeMap<String, String>>>,
}

/// The capture names a scenario may declare: they are written inside
/// `${capture:NAME}` placeholders, so they stay plain identifiers.
pub fn is_capture_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c == '_' || c.is_ascii_alphabetic())
        && chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
}

/// Hold one scripted response for `ms` milliseconds of wall-clock time before
/// it is delivered (Scenario-Format.md, `llmResponse` element `hold`).
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HoldData {
    pub ms: u64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolExecution {
    pub start_time_ms: Option<u64>,
    pub events: Vec<ToolExecutionEvent>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolExecutionEvent {
    #[serde(rename = "type")]
    pub kind: String,
    pub time_ms: Option<u64>,
    pub content: Option<String>,
    pub exit_code: Option<i32>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolResultData {
    #[serde(rename = "toolCallId")]
    pub tool_call_id: String,
    pub content: serde_yaml::Value,
    #[serde(default)]
    pub is_error: bool,
}

/// Agent file edit data - supports two formats:
///
/// 1. Simple format (single file, metadata only):
///    ```yaml
///    agentEdits:
///      path: '.marker'
///      linesAdded: 1
///      linesRemoved: 0
///    ```
///
/// 2. Extended format (multiple files with content):
///    ```yaml
///    agentEdits:
///      files:
///        - path: '.marker'
///          content: 'marker content'
///          mode: create
///      progress:
///        - [50, 'Creating file...']
///      verifyWrite: true
///    ```
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum AgentEditsData {
    /// Extended format with files array and optional content
    Extended(ExtendedAgentEditsData),
    /// Simple format for backward compatibility
    Simple(SimpleFileEditData),
}

/// Extended agent edits format with files array
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtendedAgentEditsData {
    /// Files to edit
    pub files: Vec<FileEditSpec>,
    /// Progress updates: (percentage, message)
    #[serde(default)]
    pub progress: Vec<(u64, String)>,
    /// If true, test harness should verify file was written
    #[serde(default)]
    pub verify_write: bool,
}

/// Individual file edit specification
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileEditSpec {
    /// File path (relative to workspace)
    pub path: String,
    /// Optional content to write
    pub content: Option<String>,
    /// Edit mode: "create", "update", "delete"
    pub mode: Option<String>,
    /// Lines added (for metadata reporting)
    #[serde(default)]
    pub lines_added: u32,
    /// Lines removed (for metadata reporting)
    #[serde(default)]
    pub lines_removed: u32,
}

/// Simple file edit format (backward compatible)
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SimpleFileEditData {
    pub path: String,
    #[serde(default)]
    pub lines_added: u32,
    #[serde(default)]
    pub lines_removed: u32,
}

/// Legacy alias for backward compatibility
pub type FileEditData = SimpleFileEditData;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpectConfig {
    pub exit_code: Option<i32>,
    pub artifacts: Option<Vec<ArtifactExpectation>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactExpectation {
    #[serde(rename = "type")]
    pub artifact_type: String,
    pub pattern: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssertionData {
    pub fs: Option<FilesystemAssertions>,
    pub text: Option<TextAssertions>,
    pub json: Option<JsonAssertions>,
    pub git: Option<GitAssertions>,
    pub acp: Option<AcpAssertions>,
    pub channel_outbound: Option<ChannelOutboundAssertion>,
    /// Multi-Participant-Sessions M0: assert that a message was delivered to the
    /// agent under a specific participant attribution.
    pub delivered: Option<DeliveredAssertion>,
    /// Read-Only Viewer (Session-Sharing M4): assert that a grantee/viewer's
    /// stream omits secrets/fields it must not contain.
    pub redacted: Option<RedactedAssertion>,
    /// Share Control (Session-Sharing M7): assert the live participant roster
    /// (the Manage panel surface) after share/roster events.
    pub roster: Option<Vec<RosterAssertion>>,
    /// Share Control (Session-Sharing M7): assert the audit trail contains the
    /// expected share lifecycle records (mint / revoke / open).
    pub audit: Option<Vec<AuditAssertion>>,
    /// Moderated Driving (Session-Sharing M9): assert the approval-queue state —
    /// each expected proposal's suggester and status.
    pub suggestions: Option<Vec<SuggestionAssertion>>,
}

/// One expected proposal in the approval queue (Session-Sharing M9). Drives the
/// `assert.suggestions` check against `GET /api/v1/sessions/{id}/suggestions`.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SuggestionAssertion {
    /// The suggester participant id the proposal is attributed to.
    #[serde(default)]
    pub from: Option<String>,
    /// The `suggestPropose` handle this assertion refers to, when checked.
    #[serde(default)]
    pub proposal: Option<String>,
    /// The expected status (`pending` | `approved` | `dismissed` | `expired`).
    #[serde(default)]
    pub status: Option<String>,
    /// A substring the proposal body must contain, when checked.
    #[serde(default)]
    pub contains: Option<String>,
}

/// One expected roster entry (Session-Sharing M7). Drives the `assert.roster`
/// check against `GET /api/v1/sessions/{id}/participants` (the Manage panel).
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RosterAssertion {
    /// The participant id expected on the roster.
    pub id: String,
    /// The expected participant kind (`owner` | `collaborator` | ...), when checked.
    #[serde(default)]
    pub kind: Option<String>,
    /// The expected roster state (`active` | `idle` | `left`), when checked.
    #[serde(default)]
    pub state: Option<String>,
    /// The expected granted mode (`view` | `suggest` | `drive`), when checked.
    #[serde(default)]
    pub grant: Option<ShareGrantMode>,
}

/// One expected audit record (Session-Sharing M7). Drives the `assert.audit`
/// check against the recorded share lifecycle audit trail.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AuditAssertion {
    /// The expected audit action (`mint` | `revoke` | `open` | `view`).
    pub action: String,
    /// The expected actor, when checked.
    #[serde(default)]
    pub actor: Option<String>,
    /// The `shareCreate` handle the audited record refers to, when checked.
    #[serde(default)]
    pub grant: Option<String>,
}

/// Assertion that a message was delivered into the session attributed to a
/// specific participant (Multi-Participant-Sessions M0). Drives the
/// `assert.delivered` scenario check.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DeliveredAssertion {
    /// The participant id the delivery must be attributed to.
    pub from: String,
    /// A substring the delivered message must contain (optional).
    #[serde(default)]
    pub contains: Option<String>,
}

/// Assertion that a viewer/grantee's stream is content-filtered
/// (Read-Only Viewer, Session-Sharing M4). Drives the `assert.redacted` check:
/// the named viewer's shared stream MUST NOT contain any of the listed
/// substrings (secret values) or field paths.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RedactedAssertion {
    /// The viewer participant whose stream is checked (a `viewerAttach` actor).
    #[serde(default, rename = "as")]
    pub as_actor: Option<String>,
    /// Substrings (secret values) the viewer's stream MUST NOT contain.
    #[serde(default)]
    pub not_contains: Vec<String>,
    /// Field names/paths that MUST be absent or scrubbed from the viewer's view.
    #[serde(default)]
    pub fields: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilesystemAssertions {
    pub exists: Option<Vec<String>>,
    pub not_exists: Option<Vec<String>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextAssertions {
    pub contains: Option<Vec<String>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JsonAssertions {
    pub file: Option<Vec<JsonFileAssertion>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JsonFileAssertion {
    pub path: String,
    pub pointer: String,
    pub equals: serde_yaml::Value,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitAssertions {
    pub commit: Option<Vec<GitCommitAssertion>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitCommitAssertion {
    pub message_contains: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpAssertions {
    pub session: Option<Vec<AcpSessionAssertion>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpSessionAssertion {
    pub stop_reason: Option<String>,
    pub usage: Option<TokenUsage>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ErrorData {
    #[serde(rename = "errorType")]
    pub error_type: String,
    pub status_code: Option<u16>,
    pub message: String,
    pub details: Option<serde_yaml::Value>,
    pub retry_after_seconds: Option<u32>,
    /// The provider's machine-readable error code (`error.code` on the
    /// OpenAI wire, e.g. `server_is_overloaded`, `context_length_exceeded`).
    /// Omitted from the payload when absent.
    #[serde(default)]
    pub code: Option<String>,
    /// Deliver the error inside a `200` stream instead of as an HTTP error
    /// status. For an OpenAI Responses streaming client this is a
    /// `response.failed` event that follows whatever output the same
    /// `llmResponse` scripts before the `error` element (none: the failure
    /// arrives before any output). Other formats ignore it.
    #[serde(default)]
    pub in_stream: bool,
    /// Keep answering with this error for this many milliseconds after the
    /// step first matched a request, instead of advancing past it at once:
    /// every request in that window gets the error, and the first request
    /// after it gets the following step. Models a provider that stays
    /// overloaded until a set time, however often the client (or a proxy in
    /// front of it) retries. Omitted or `0`: the error answers one request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat_for_ms: Option<u64>,
}

/// Object-based user input entry with relative time offset.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserInputEntry {
    #[serde(rename = "relativeTime", alias = "timestamp")]
    pub relative_time: u64,
    pub input: InputContent,
    #[serde(default)]
    pub target: Option<String>,
    /// Multi-Participant-Sessions M0: the participant id this input is delivered
    /// `as:`. Must match a `participants` roster entry. When omitted the input
    /// is attributed to the session owner (back-compatible).
    #[serde(default, rename = "as")]
    pub as_actor: Option<String>,
    #[serde(rename = "_meta")]
    pub meta: Option<serde_yaml::Value>,
    #[serde(rename = "expectedResponse")]
    pub expected_response: Option<ExpectedPromptResponse>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(untagged)]
pub enum InputContent {
    /// Simple text input
    Text(String),
    /// Rich content blocks (array of content blocks)
    Rich(Vec<RichContentBlock>),
}

pub fn extract_prompt_from_input_content(content: &InputContent) -> Option<String> {
    match content {
        InputContent::Text(text) => Some(text.clone()),
        InputContent::Rich(blocks) => {
            for block in blocks {
                if let Some(text) = extract_text_from_rich_content_block(block) {
                    return Some(text);
                }
            }
            None
        }
    }
}

fn iteration_role_base(role: &str) -> Option<&str> {
    let (base, iteration) = role.rsplit_once("_iter")?;
    if base.is_empty() || iteration.is_empty() {
        return None;
    }
    iteration.chars().all(|ch| ch.is_ascii_digit()).then_some(base)
}

/// Build a fallback chain of candidate role names by progressively stripping
/// synthetic suffixes from the supplied loop-driver role. The chain is
/// ordered from most-specific to least-specific:
///
/// 1. The role with a trailing `_iter<digits>` segment removed (if present).
/// 2. The role with each trailing `_<segment>` removed, down to and including
///    the bare first segment.
///
/// For example, `implementation_m1_iter0` produces:
/// `["implementation_m1", "implementation"]`. Likewise
/// `reviewer_code_quality_m1_iter0` produces
/// `["reviewer_code_quality_m1", "reviewer_code_quality", "reviewer_code",
///   "reviewer"]`.
///
/// Scenario authors can therefore tag timeline events with either the fully
/// qualified role (`reviewer_code_quality_m1`), a partially qualified
/// variant (`reviewer_code_quality`), or the bare role (`reviewer`), and the
/// loop driver's synthetic per-iteration role will still match. The
/// progressive walk lets short, single-word scenario tags ("implementation",
/// "reviewer") work without forcing scenario authors to encode milestone
/// numbers or reviewer subtypes that the test driver does not care about.
fn role_fallback_chain(role: &str) -> Vec<&str> {
    let mut chain = Vec::new();
    let mut current = role;
    if let Some(without_iter) = iteration_role_base(current) {
        chain.push(without_iter);
        current = without_iter;
    }
    while let Some((parent, _suffix)) = current.rsplit_once('_') {
        if parent.is_empty() {
            break;
        }
        chain.push(parent);
        current = parent;
    }
    chain
}

pub fn extract_text_from_rich_content_block(block: &RichContentBlock) -> Option<String> {
    match block {
        RichContentBlock::Text { text, .. } => Some(text.clone()),
        RichContentBlock::Resource { resource } => resource.text.clone(),
        _ => None,
    }
}

pub fn extract_prompt_from_user_inputs(value: &Value) -> Option<String> {
    match value {
        Value::Sequence(seq) => {
            for entry in seq {
                if let Some(prompt) = extract_prompt_from_user_input_entry(entry) {
                    return Some(prompt);
                }
            }
            None
        }
        other => extract_prompt_from_user_input_entry(other),
    }
}

pub fn extract_prompt_from_user_input_entry(value: &Value) -> Option<String> {
    match value {
        // Legacy tuple form: [delay_ms, "prompt text"]
        Value::Sequence(items) if items.len() >= 2 => {
            items.get(1).and_then(|v| v.as_str()).map(|s| s.to_string())
        }
        Value::String(text) => Some(text.clone()),
        Value::Mapping(map) => {
            let input_key = Value::String("input".to_string());
            if let Some(input) = map.get(&input_key) {
                return extract_prompt_from_input_value(input);
            }

            // Some formats may store text directly
            map.get(Value::String("text".to_string()))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
        }
        _ => None,
    }
}

pub fn extract_prompt_from_input_value(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Sequence(seq) => {
            // Rich content blocks; pick the first textual element
            for block in seq {
                if let Some(text) = extract_text_from_content_block_value(block) {
                    return Some(text);
                }
            }
            None
        }
        other => extract_text_from_content_block_value(other),
    }
}

pub fn extract_text_from_content_block(content: &ContentBlock) -> Option<String> {
    match content {
        ContentBlock::Text(text) => Some(text.clone()),
        ContentBlock::Rich(block) => extract_text_from_rich_content_block(block),
    }
}

pub fn extract_text_from_content_block_value(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Mapping(map) => {
            if let Some(text) = map.get(Value::String("text".to_string())).and_then(|v| v.as_str())
            {
                return Some(text.to_string());
            }

            if let Some(content) =
                map.get(Value::String("content".to_string())).and_then(|v| v.as_str())
            {
                return Some(content.to_string());
            }

            // As a fallback, serialize the block to YAML and trim whitespace
            serde_yaml::to_string(value).ok().map(|s| s.trim().to_string())
        }
        _ => None,
    }
}

/// Validation functions for ACP content blocks
pub mod validation {
    use super::*;

    /// Check if a path string is absolute in a cross-platform way.
    ///
    /// On Windows, `std::path::Path::is_absolute()` returns `false` for Unix-style
    /// paths like `/workspace/config.json` because it requires a drive letter or UNC
    /// prefix. Scenario files use Unix-style absolute paths, so we accept a leading
    /// `/` as absolute on all platforms.
    fn is_absolute_path_cross_platform(path: &str) -> bool {
        path.starts_with('/') || Path::new(path).is_absolute()
    }

    /// Validate a rich content block against ACP specification
    pub fn validate_rich_content_block(
        block: &RichContentBlock,
        base_dir: Option<&Path>,
    ) -> Result<(), String> {
        match block {
            RichContentBlock::Text { text, annotations } => {
                if text.is_empty() {
                    return Err("Text content cannot be empty".to_string());
                }
                if let Some(annotations) = annotations {
                    for annotation in annotations {
                        validate_single_annotation(annotation)?;
                    }
                }
                Ok(())
            }
            RichContentBlock::Image {
                mime_type,
                path,
                data,
            } => {
                validate_image_mime_type(mime_type)?;
                if path.is_none() && data.is_none() {
                    return Err("Image content must include either 'path' or 'data'".to_string());
                }
                if let Some(path) = path {
                    validate_resource_path(path, base_dir)?;
                }
                if let Some(data) = data {
                    validate_base64_data(data)?;
                }
                Ok(())
            }
            RichContentBlock::Audio {
                mime_type,
                path,
                data,
            } => {
                validate_audio_mime_type(mime_type)?;
                if path.is_none() && data.is_none() {
                    return Err("Audio content must include either 'path' or 'data'".to_string());
                }
                if let Some(path) = path {
                    validate_resource_path(path, base_dir)?;
                }
                if let Some(data) = data {
                    validate_base64_data(data)?;
                }
                Ok(())
            }
            RichContentBlock::Resource { resource } => validate_embedded_resource(resource),
            RichContentBlock::ResourceLink {
                uri,
                name,
                mime_type,
                title: _,
                description: _,
                size: _,
                annotations,
            } => {
                if uri.is_empty() {
                    return Err("Resource link URI cannot be empty".to_string());
                }
                if name.is_empty() {
                    return Err("Resource link name cannot be empty".to_string());
                }
                if let Some(mime_type) = mime_type {
                    validate_mime_type(mime_type)?;
                }
                // size is u64, so it's always >= 0
                if let Some(annotations) = annotations {
                    for annotation in annotations {
                        validate_single_annotation(annotation)?;
                    }
                }
                Ok(())
            }
            RichContentBlock::Diff {
                path,
                old_text: _,
                new_text,
            } => {
                if path.is_empty() {
                    return Err("Diff path cannot be empty".to_string());
                }
                if !is_absolute_path_cross_platform(path) {
                    return Err("Diff path must be absolute to avoid ambiguity".to_string());
                }
                if new_text.is_empty() {
                    return Err("Diff newText cannot be empty".to_string());
                }
                // old_text is optional for diff content
                Ok(())
            }
            RichContentBlock::Plan { entries } => {
                if entries.is_empty() {
                    return Err("Plan must have at least one entry".to_string());
                }
                for entry in entries {
                    if entry.content.is_empty() {
                        return Err("Plan entry content cannot be empty".to_string());
                    }
                    if !matches!(entry.priority.as_str(), "high" | "medium" | "low") {
                        return Err(format!(
                            "Invalid plan entry priority '{}'; expected high|medium|low",
                            entry.priority
                        ));
                    }
                    if !matches!(
                        entry.status.as_str(),
                        "pending" | "in_progress" | "completed"
                    ) {
                        return Err(format!(
                            "Invalid plan entry status '{}'; expected pending|in_progress|completed",
                            entry.status
                        ));
                    }
                }
                Ok(())
            }
        }
    }

    /// Validate MIME type for images
    fn validate_image_mime_type(mime_type: &str) -> Result<(), String> {
        let valid_types = [
            "image/png",
            "image/jpeg",
            "image/jpg",
            "image/gif",
            "image/webp",
            "image/svg+xml",
            "image/bmp",
            "image/tiff",
        ];
        if valid_types.contains(&mime_type) {
            Ok(())
        } else {
            Err(format!(
                "Invalid image MIME type: {}. Supported types: {:?}",
                mime_type, valid_types
            ))
        }
    }

    /// Validate MIME type for audio
    fn validate_audio_mime_type(mime_type: &str) -> Result<(), String> {
        let valid_types = [
            "audio/wav",
            "audio/mp3",
            "audio/mpeg",
            "audio/mp4",
            "audio/ogg",
            "audio/flac",
            "audio/aac",
            "audio/webm",
        ];
        if valid_types.contains(&mime_type) {
            Ok(())
        } else {
            Err(format!(
                "Invalid audio MIME type: {}. Supported types: {:?}",
                mime_type, valid_types
            ))
        }
    }

    /// Validate any MIME type format
    fn validate_mime_type(mime_type: &str) -> Result<(), String> {
        if mime_type.contains('/') && !mime_type.contains(char::is_whitespace) {
            Ok(())
        } else {
            Err(format!("Invalid MIME type format: {}", mime_type))
        }
    }

    /// Validate base64 encoded data
    fn validate_base64_data(data: &str) -> Result<(), String> {
        // Basic validation - check if it looks like base64
        if data.is_empty() {
            return Err("Base64 data cannot be empty".to_string());
        }
        // Check for valid base64 characters
        for c in data.chars() {
            if !c.is_alphanumeric() && c != '+' && c != '/' && c != '=' {
                return Err(format!("Invalid base64 character: {}", c));
            }
        }
        Ok(())
    }

    /// Validate a referenced resource path (image/audio) against the scenario directory.
    fn validate_resource_path(path_str: &str, base_dir: Option<&Path>) -> Result<(), String> {
        if path_str.trim().is_empty() {
            return Err("Resource path cannot be empty".to_string());
        }
        let path = PathBuf::from(path_str);
        let resolved = if path.is_absolute() {
            path
        } else if let Some(root) = base_dir {
            root.join(path)
        } else {
            // Without a base directory we can't resolve; skip existence check.
            return Ok(());
        };

        if !resolved.exists() {
            return Err(format!(
                "Resource path {:?} does not exist (resolved from {:?})",
                resolved, base_dir
            ));
        }
        if !resolved.is_file() {
            return Err(format!("Resource path {:?} is not a file", resolved));
        }
        Ok(())
    }

    /// Validate embedded resource
    fn validate_embedded_resource(resource: &EmbeddedResource) -> Result<(), String> {
        if resource.uri.is_empty() {
            return Err("Embedded resource URI cannot be empty".to_string());
        }
        if resource.text.is_none() {
            return Err("Embedded resource must have text content".to_string());
        }
        validate_mime_type(&resource.mime_type)?;
        Ok(())
    }

    /// Validate a single annotation
    fn validate_single_annotation(annotation: &ContentAnnotation) -> Result<(), String> {
        if let Some(priority) = annotation.priority {
            if !(0.0..=1.0).contains(&priority) {
                return Err(format!(
                    "Priority must be between 0.0 and 1.0, got: {}",
                    priority
                ));
            }
        }
        // audience and metadata validation could be added here if needed
        Ok(())
    }

    /// Validate ACP capability requirements for content blocks
    pub fn validate_content_capabilities(
        blocks: &[RichContentBlock],
        capabilities: &Option<AcpPromptCapabilities>,
    ) -> Result<(), String> {
        let caps = capabilities.as_ref().unwrap_or(&AcpPromptCapabilities {
            // Baseline: all agents MUST support text and resource_link
            image: Some(false),
            audio: Some(false),
            embedded_context: Some(false),
        });

        for block in blocks {
            match block {
                RichContentBlock::Image { .. } => {
                    if !caps.image.unwrap_or(false) {
                        return Err("Image content requires 'image' prompt capability".to_string());
                    }
                }
                RichContentBlock::Audio { .. } => {
                    if !caps.audio.unwrap_or(false) {
                        return Err("Audio content requires 'audio' prompt capability".to_string());
                    }
                }
                RichContentBlock::Resource { .. } => {
                    if !caps.embedded_context.unwrap_or(false) {
                        return Err("Embedded resource content requires 'embeddedContext' prompt capability".to_string());
                    }
                }
                RichContentBlock::Text { .. }
                | RichContentBlock::ResourceLink { .. }
                | RichContentBlock::Diff { .. }
                | RichContentBlock::Plan { .. } => {
                    // These are baseline capabilities - all agents MUST support them
                }
            }
        }
        Ok(())
    }
}

/// Helper for deserialising `{ "userInputs": [[100, "text"]], "target": "tui" }`
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserInputsEvent {
    #[serde(rename = "userInputs")]
    pub inputs: Vec<(u64, String)>,
    pub target: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserEditsEvent {
    #[serde(rename = "userEdits")]
    pub user_edits: HashMap<String, serde_yaml::Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserCommandEvent {
    #[serde(rename = "userCommand")]
    pub user_command: HashMap<String, serde_yaml::Value>,
}

/// ACP initialize capability negotiation event
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeData {
    pub protocol_version: u32,
    pub client_capabilities: ClientCapabilities,
    pub client_info: Option<ClientInfo>,
    #[serde(rename = "_meta")]
    pub meta: Option<serde_yaml::Value>,
    pub expected_response: Option<ExpectedInitializeResponse>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientCapabilities {
    pub fs: Option<FilesystemCapabilities>,
    pub terminal: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilesystemCapabilities {
    pub read_text_file: Option<bool>,
    pub write_text_file: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientInfo {
    pub name: String,
    pub version: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpectedInitializeResponse {
    pub protocol_version: u32,
    pub agent_capabilities: AcpCapabilities,
    #[serde(rename = "_meta")]
    pub meta: Option<serde_yaml::Value>,
}

/// ACP session boundary marker for loadSession functionality
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionStartData {
    pub session_id: Option<String>,
    pub expected_prompt_response: Option<ExpectedPromptResponse>,
}

/// Expected response for the first prompt after session start
/// Expected response for the first prompt after a session boundary.
/// Extends ACP PromptResponse with additional fields for testing purposes.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpectedPromptResponse {
    /// Expected session ID in the response (for validation)
    pub session_id: Option<String>,
    /// Expected stop reason (matches ACP PromptResponse.stopReason)
    pub stop_reason: Option<String>,
    /// Expected token usage (extension for testing, not part of ACP spec)
    pub usage: Option<TokenUsage>,
    #[serde(rename = "_meta")]
    pub meta: Option<serde_yaml::Value>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenUsage {
    /// UNCACHED input tokens. Cache reads and writes are stated separately
    /// below, and the mock folds them into each dialect's own input count
    /// (Anthropic reports them beside `input_tokens`; OpenAI and Gemini
    /// include them in it).
    pub input_tokens: Option<u32>,
    pub output_tokens: Option<u32>,
    pub total_tokens: Option<u32>,
    /// Input tokens read from the prompt cache (EP14). Anthropic
    /// `cache_read_input_tokens`, OpenAI `cached_tokens`, Gemini
    /// `cachedContentTokenCount`.
    #[serde(default)]
    pub cache_read_tokens: Option<u32>,
    /// Input tokens written to the prompt cache, every lifetime. Anthropic
    /// `cache_creation_input_tokens`, OpenAI `cache_write_tokens`; Gemini
    /// reports no writes. Defaults to the sum of the two tier fields.
    #[serde(default)]
    pub cache_write_tokens: Option<u32>,
    /// Of the writes, those with a 5-minute lifetime (Anthropic
    /// `cache_creation.ephemeral_5m_input_tokens`).
    #[serde(default, rename = "cacheWrite5mTokens")]
    pub cache_write_5m_tokens: Option<u32>,
    /// Of the writes, those with a 1-hour lifetime (Anthropic
    /// `cache_creation.ephemeral_1h_input_tokens`).
    #[serde(default, rename = "cacheWrite1hTokens")]
    pub cache_write_1h_tokens: Option<u32>,
}

/// The prompt-cache part of a scripted [`TokenUsage`], with omitted fields
/// resolved. `None` from [`TokenUsage::cache`] means the scenario stated no
/// cache field at all, and the mock must then emit exactly the usage it always
/// did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScriptedCacheUsage {
    pub read: u32,
    pub write: u32,
    pub write_5m: u32,
    pub write_1h: u32,
    /// Whether the scenario split the writes by lifetime tier.
    pub tiered: bool,
}

impl TokenUsage {
    /// The scripted cache counts, when the scenario stated any.
    pub fn cache(&self) -> Option<ScriptedCacheUsage> {
        if self.cache_read_tokens.is_none()
            && self.cache_write_tokens.is_none()
            && self.cache_write_5m_tokens.is_none()
            && self.cache_write_1h_tokens.is_none()
        {
            return None;
        }
        let write_5m = self.cache_write_5m_tokens.unwrap_or(0);
        let write_1h = self.cache_write_1h_tokens.unwrap_or(0);
        Some(ScriptedCacheUsage {
            read: self.cache_read_tokens.unwrap_or(0),
            write: self.cache_write_tokens.unwrap_or(write_5m.saturating_add(write_1h)),
            write_5m,
            write_1h,
            tiered: self.cache_write_5m_tokens.is_some() || self.cache_write_1h_tokens.is_some(),
        })
    }

    /// The three counts a provider actually puts on the wire, with every
    /// omitted field filled from `defaults`.
    ///
    /// `totalTokens` defaults to input + output rather than to the default's
    /// total: a scenario that scripts 40000 in and 900 out and says nothing
    /// about the total means 40900, and a fixed default there would report a
    /// spend that contradicts its own two halves.
    pub fn resolved(&self, defaults: (u32, u32)) -> (u32, u32, u32) {
        let input = self.input_tokens.unwrap_or(defaults.0);
        let output = self.output_tokens.unwrap_or(defaults.1);
        let total = self.total_tokens.unwrap_or(input.saturating_add(output));
        (input, output, total)
    }
}

/// Agent plan creation/updates
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentPlanData {
    pub entries: Vec<PlanEntry>,
    pub plan_update: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanEntry {
    pub content: String,
    pub priority: String, // "high", "medium", "low"
    pub status: String,   // "pending", "in_progress", "completed"
}

/// Mode switching
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetModeData {
    pub mode_id: String,
}

/// The payload of an `enterMode` / `enterPlanMode` timeline event
/// (Agent-Capability-Model CM0).
///
/// The event drives the agent into a mode via that agent's OWN native mechanism
/// during playback; the fields here restrict WHICH agents execute it so one
/// scenario serves multiple agents without per-agent duplication. An agent that
/// does not match the restriction, or genuinely lacks the mode, SKIPS the event
/// as a benign recorded no-op (never an error). See [`EnterModeData::dispatch`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnterModeData {
    /// The target mode id (e.g. `plan`). For `enterPlanMode` this defaults to
    /// `plan` when omitted.
    #[serde(default)]
    pub mode_id: Option<String>,
    /// Explicit allow-list restriction: only these agents (by name / binary /
    /// software id) execute the event. Mutually exclusive with `except_agents`.
    #[serde(default)]
    pub agents: Option<Vec<String>>,
    /// Explicit deny-list restriction: every agent EXCEPT these executes the
    /// event. Mutually exclusive with `agents`.
    #[serde(default)]
    pub except_agents: Option<Vec<String>>,
    /// Capability-predicate restriction: only agents whose `(agent, version)`
    /// resolves — against the capability model — to genuinely offering this mode
    /// execute the event. For `enterPlanMode` this defaults to `plan`.
    #[serde(default)]
    pub requires_mode: Option<String>,
}

/// The playback decision for an `enterMode` / `enterPlanMode` event against one
/// concrete agent (Agent-Capability-Model CM0).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnterModeDispatch {
    /// The agent matches the restriction AND offers the mode: drive its native
    /// `mechanism` to enter `mode_id`.
    Drive {
        /// The resolved (lower-cased) target mode id.
        mode_id: String,
        /// The native entry mechanism to execute.
        mechanism: crate::agent_question::ModeEntryMechanism,
    },
    /// Skip as a benign recorded no-op: either the restriction excludes this
    /// agent, or the agent genuinely lacks the mode. `reason` is human-readable.
    Skip {
        /// Why the event was skipped for this agent.
        reason: String,
    },
    /// Hard failure: the agent matched the restriction and should have the mode,
    /// but no native entry mechanism is known. `reason` carries the capability
    /// cause (never a silent skip).
    Fail {
        /// The capability reason for the failure.
        reason: String,
    },
}

impl EnterModeDispatch {
    /// Whether this dispatch drives the agent into the mode.
    pub fn is_drive(&self) -> bool {
        matches!(self, EnterModeDispatch::Drive { .. })
    }
    /// Whether this dispatch is a benign skip.
    pub fn is_skip(&self) -> bool {
        matches!(self, EnterModeDispatch::Skip { .. })
    }
    /// Whether this dispatch is a hard failure.
    pub fn is_fail(&self) -> bool {
        matches!(self, EnterModeDispatch::Fail { .. })
    }
}

impl EnterModeData {
    /// Validate the restriction metadata: `agents` and `exceptAgents` are
    /// mutually exclusive.
    pub fn validate(&self) -> Result<(), String> {
        if self.agents.is_some() && self.except_agents.is_some() {
            return Err(
                "enterMode/enterPlanMode: `agents` and `exceptAgents` are mutually exclusive"
                    .to_string(),
            );
        }
        Ok(())
    }

    /// The effective target mode id, applying the `enterPlanMode` sugar default.
    fn effective_mode_id(&self, is_plan_sugar: bool) -> Option<String> {
        self.mode_id
            .as_ref()
            .map(|m| m.trim().to_ascii_lowercase())
            .or_else(|| is_plan_sugar.then(|| "plan".to_string()))
    }

    /// The effective capability predicate, applying the `enterPlanMode` sugar
    /// default (`requiresMode: plan`).
    fn effective_requires_mode(&self, is_plan_sugar: bool) -> Option<String> {
        self.requires_mode
            .as_ref()
            .map(|m| m.trim().to_ascii_lowercase())
            .or_else(|| is_plan_sugar.then(|| "plan".to_string()))
    }

    /// Resolve the playback decision for this event against a concrete
    /// `(agent, version)` (Agent-Capability-Model CM0).
    ///
    /// `is_plan_sugar` is `true` for an `enterPlanMode` event (applying the
    /// `modeId: plan` / `requiresMode: plan` defaults) and `false` for a general
    /// `enterMode`. The resolution order:
    /// 1. Explicit `agents` / `exceptAgents` list restriction.
    /// 2. The `requiresMode` capability predicate (resolved against the model).
    /// 3. The target mode's native entry resolution (drive / skip / fail).
    pub fn dispatch(
        &self,
        is_plan_sugar: bool,
        agent: crate::agent_question::QuestionAgent,
        version: Option<&str>,
    ) -> EnterModeDispatch {
        use crate::agent_question::{ModeResolution, resolve_mode_entry};

        // (1) Explicit allow/deny list restriction.
        if let Some(allow) = &self.agents {
            let included = allow
                .iter()
                .filter_map(|n| crate::agent_question::QuestionAgent::from_name(n))
                .any(|a| a == agent);
            if !included {
                return EnterModeDispatch::Skip {
                    reason: format!(
                        "{} is not in the event's `agents` restriction",
                        agent.label()
                    ),
                };
            }
        }
        if let Some(deny) = &self.except_agents {
            let excluded = deny
                .iter()
                .filter_map(|n| crate::agent_question::QuestionAgent::from_name(n))
                .any(|a| a == agent);
            if excluded {
                return EnterModeDispatch::Skip {
                    reason: format!(
                        "{} is excluded by the event's `exceptAgents` restriction",
                        agent.label()
                    ),
                };
            }
        }

        // (2) Capability predicate: only agents that genuinely offer `requiresMode`.
        if let Some(required) = self.effective_requires_mode(is_plan_sugar) {
            match resolve_mode_entry(agent, version, &required) {
                ModeResolution::Enter { .. } => {} // predicate satisfied
                ModeResolution::NoSuchMode { agent, mode_id } => {
                    return EnterModeDispatch::Skip {
                        reason: format!(
                            "{agent} does not offer the `{mode_id}` mode (requiresMode predicate)"
                        ),
                    };
                }
                ModeResolution::EntryUnknown { agent, mode_id } => {
                    return EnterModeDispatch::Fail {
                        reason: format!(
                            "{agent} should offer the `{mode_id}` mode but no native entry \
                             mechanism is known (requiresMode predicate)"
                        ),
                    };
                }
            }
        }

        // (3) Resolve the native entry for the target mode.
        let Some(mode_id) = self.effective_mode_id(is_plan_sugar) else {
            return EnterModeDispatch::Fail {
                reason: "enterMode event has no `modeId` and is not `enterPlanMode`".to_string(),
            };
        };
        match resolve_mode_entry(agent, version, &mode_id) {
            ModeResolution::Enter { mode_id, mechanism } => {
                EnterModeDispatch::Drive { mode_id, mechanism }
            }
            ModeResolution::NoSuchMode { agent, mode_id } => EnterModeDispatch::Skip {
                reason: format!("{agent} genuinely lacks the `{mode_id}` mode"),
            },
            ModeResolution::EntryUnknown { agent, mode_id } => EnterModeDispatch::Fail {
                reason: format!(
                    "{agent} should have the `{mode_id}` mode but no native entry mechanism is known"
                ),
            },
        }
    }
}

/// Model switching (unstable)
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetModelData {
    pub model_id: String,
}

/// Rules and conditional configuration
#[derive(Debug, Clone, Deserialize)]
#[serde(transparent)]
pub struct Rules {
    pub rules: Vec<Rule>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Rule {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub when: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<bool>,
    pub config: serde_yaml::Value,
}

/// Symbol table for rule evaluation
#[derive(Debug, Clone, Default)]
pub struct SymbolTable {
    symbols: std::collections::HashMap<String, SymbolValue>,
}

#[derive(Debug, Clone)]
pub enum SymbolValue {
    String(String),
    Number(i64),
    Boolean(bool),
}

impl SymbolTable {
    pub fn new() -> Self {
        Self {
            symbols: std::collections::HashMap::new(),
        }
    }

    /// Build from CLI-style KEY=VAL pairs
    pub fn from_kv_pairs(pairs: &[String]) -> Self {
        let mut table = SymbolTable::new();
        for pair in pairs {
            if pair.trim().is_empty() {
                continue;
            }
            let mut parts = pair.splitn(2, '=');
            let key = parts.next().unwrap().trim();
            if key.is_empty() {
                continue;
            }
            let value_str = parts.next().unwrap_or("").trim();
            let value = if value_str.eq_ignore_ascii_case("true") {
                SymbolValue::Boolean(true)
            } else if value_str.eq_ignore_ascii_case("false") {
                SymbolValue::Boolean(false)
            } else if let Ok(num) = value_str.parse::<i64>() {
                SymbolValue::Number(num)
            } else {
                SymbolValue::String(value_str.to_string())
            };
            table.define(key.to_string(), value);
        }
        table
    }

    /// Build a symbol table from a comma-separated env var like `KEY=val,FLAG=true,N=3`.
    /// Unknown or empty env vars yield an empty table.
    pub fn from_env_var(var: &str) -> Self {
        let mut table = SymbolTable::new();
        if let Ok(raw) = std::env::var(var) {
            for pair in raw.split(',') {
                if pair.trim().is_empty() {
                    continue;
                }
                let mut parts = pair.splitn(2, '=');
                let key = parts.next().unwrap().trim();
                if key.is_empty() {
                    continue;
                }
                let value_str = parts.next().unwrap_or("").trim();
                let value = if value_str.eq_ignore_ascii_case("true") {
                    SymbolValue::Boolean(true)
                } else if value_str.eq_ignore_ascii_case("false") {
                    SymbolValue::Boolean(false)
                } else if let Ok(num) = value_str.parse::<i64>() {
                    SymbolValue::Number(num)
                } else {
                    SymbolValue::String(value_str.to_string())
                };
                table.define(key.to_string(), value);
            }
        }
        table
    }

    pub fn define(&mut self, key: String, value: SymbolValue) {
        self.symbols.insert(key, value);
    }

    pub fn get(&self, key: &str) -> Option<&SymbolValue> {
        self.symbols.get(key)
    }

    pub fn is_defined(&self, key: &str) -> bool {
        self.symbols.contains_key(key)
    }

    /// Evaluate a rule condition
    pub fn evaluate_condition(&self, condition: &str) -> Result<bool, String> {
        // Simple condition evaluation supporting:
        // - $symbol (existence check)
        // - $symbol == value, $symbol != value
        // - $symbol < value, $symbol <= value, $symbol > value, $symbol >= value

        let condition = condition.trim();
        if let Some(stripped) = condition.strip_prefix('$') {
            let symbol_name = stripped.trim();

            // Check for comparisons
            if let Some((op_pos, op)) = Self::find_comparison_operator(symbol_name) {
                let (symbol_part, value_part) = symbol_name.split_at(op_pos);
                let symbol_name = symbol_part.trim();
                let value_str = &value_part[op.len()..].trim();

                if let Some(symbol_value) = self.get(symbol_name) {
                    return self.evaluate_comparison(symbol_value, op, value_str);
                } else {
                    // Undefined symbol = condition does not match
                    return Ok(false);
                }
            } else {
                // Simple existence check
                return Ok(self.is_defined(symbol_name));
            }
        }

        Err(format!("Invalid condition format: {}", condition))
    }

    fn find_comparison_operator(s: &str) -> Option<(usize, &'static str)> {
        let operators = ["==", "!=", "<=", ">=", "<", ">"];
        for &op in &operators {
            if let Some(pos) = s.find(op) {
                return Some((pos, op));
            }
        }
        None
    }

    fn evaluate_comparison(
        &self,
        symbol_value: &SymbolValue,
        op: &str,
        value_str: &str,
    ) -> Result<bool, String> {
        match symbol_value {
            SymbolValue::Number(n) => {
                let value: i64 =
                    value_str.parse().map_err(|_| format!("Invalid number: {}", value_str))?;

                match op {
                    "==" => Ok(*n == value),
                    "!=" => Ok(*n != value),
                    "<" => Ok(*n < value),
                    "<=" => Ok(*n <= value),
                    ">" => Ok(*n > value),
                    ">=" => Ok(*n >= value),
                    _ => Err(format!("Unsupported operator: {}", op)),
                }
            }
            SymbolValue::String(s) => {
                if !value_str.starts_with('"') || !value_str.ends_with('"') {
                    return Err(format!("String values must be quoted: {}", value_str));
                }
                let value = &value_str[1..value_str.len() - 1];

                match op {
                    "==" => Ok(s == value),
                    "!=" => Ok(s != value),
                    _ => Err(format!("Unsupported string operator: {}", op)),
                }
            }
            SymbolValue::Boolean(b) => {
                let value: bool =
                    value_str.parse().map_err(|_| format!("Invalid boolean: {}", value_str))?;

                match op {
                    "==" => Ok(*b == value),
                    "!=" => Ok(*b != value),
                    _ => Err(format!("Unsupported boolean operator: {}", op)),
                }
            }
        }
    }
}

/// Rule evaluation and merging functions
pub fn evaluate_rules(rules: &Rules, symbols: &SymbolTable) -> Result<serde_yaml::Value, String> {
    let mut merged_config = serde_yaml::Value::Null;
    let mut has_matches = false;

    for rule in &rules.rules {
        let matches = if let Some(condition) = &rule.when {
            symbols.evaluate_condition(condition)?
        } else if rule.default.unwrap_or(false) && !has_matches {
            // Default rule applies only if no previous rules matched
            true
        } else {
            false
        };

        if matches {
            has_matches = true;
            merged_config = merge_yaml_values(merged_config, rule.config.clone())?;
        }
    }

    Ok(merged_config)
}

fn merge_yaml_values(
    base: serde_yaml::Value,
    overlay: serde_yaml::Value,
) -> Result<serde_yaml::Value, String> {
    match (base, overlay) {
        (serde_yaml::Value::Null, overlay) => Ok(overlay),
        (base, serde_yaml::Value::Null) => Ok(base),
        (serde_yaml::Value::Mapping(mut base_map), serde_yaml::Value::Mapping(overlay_map)) => {
            for (key, value) in overlay_map {
                base_map.insert(key, value);
            }
            Ok(serde_yaml::Value::Mapping(base_map))
        }
        (_, overlay) => Ok(overlay), // Overlay takes precedence for non-mapping values
    }
}

/// Agent file reads simulation (translates to one or more file read operations)
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentFileReadsData {
    pub files: Vec<FileReadSpec>,
}

/// Specification for reading a single file
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileReadSpec {
    pub path: String,
    pub expected_content: Option<serde_yaml::Value>,
}

/// Agent permission request simulation
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentPermissionRequestData {
    pub session_id: Option<String>,
    pub tool_call: Option<serde_yaml::Value>,
    pub options: Option<Vec<PermissionOption>>,
    pub decision: Option<UserDecision>,
    pub granted: Option<bool>, // shorthand for decision
}

impl AgentPermissionRequestData {
    /// Validate the permission request data
    pub fn validate(&self) -> Result<(), String> {
        // Validate permission options
        if let Some(options) = &self.options {
            for option in options {
                match option.kind.as_str() {
                    "allow_once" | "allow_always" | "reject_once" | "reject_always" => {
                        // Valid kinds
                    }
                    invalid => {
                        return Err(format!(
                            "Invalid permission option kind: {}. Must be one of: allow_once, allow_always, reject_once, reject_always",
                            invalid
                        ));
                    }
                }
            }
        }

        // Validate decision vs granted shorthand
        match (&self.decision, self.granted) {
            (Some(_), Some(_)) => {
                return Err("Cannot specify both 'decision' and 'granted' fields".to_string());
            }
            (None, None) => {
                return Err("Must specify either 'decision' or 'granted' field".to_string());
            }
            (Some(decision), None) => {
                // Validate decision
                if decision.outcome == "selected" {
                    if decision.option_id.is_none() {
                        return Err("'optionId' is required when outcome is 'selected'".to_string());
                    }
                    // Validate that the option_id exists in options
                    if let Some(options) = &self.options {
                        let option_exists =
                            options.iter().any(|opt| Some(&opt.id) == decision.option_id.as_ref());
                        if !option_exists {
                            return Err(format!(
                                "Selected optionId '{}' not found in provided options",
                                decision.option_id.as_ref().unwrap()
                            ));
                        }
                    }
                } else if decision.outcome != "cancelled" {
                    return Err(format!(
                        "Invalid outcome: {}. Must be 'selected' or 'cancelled'",
                        decision.outcome
                    ));
                }
            }
            (None, Some(_granted)) => {
                // Validate shorthand - ensure we have options to map to
                if self.options.is_none() {
                    return Err(
                        "'options' must be specified when using 'granted' shorthand".to_string()
                    );
                }
                // The actual mapping will be done during scenario execution
            }
        }

        Ok(())
    }

    /// Get the effective decision, resolving shorthand if needed
    pub fn effective_decision(&self) -> Result<UserDecision, String> {
        match (&self.decision, self.granted) {
            (Some(decision), None) => Ok(decision.clone()),
            (None, Some(granted)) => {
                // Resolve shorthand
                if let Some(options) = &self.options {
                    let target_kind = if granted { "allow_once" } else { "reject_once" };
                    if let Some(option) = options.iter().find(|opt| opt.kind == target_kind) {
                        Ok(UserDecision {
                            outcome: "selected".to_string(),
                            option_id: Some(option.id.clone()),
                        })
                    } else {
                        Err(format!(
                            "No '{}' option found in permission options",
                            target_kind
                        ))
                    }
                } else {
                    Err("Cannot resolve granted shorthand without options".to_string())
                }
            }
            _ => Err("Invalid permission request configuration".to_string()),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionOption {
    pub id: String,
    pub label: String,
    pub kind: String, // "allow_once", "allow_always", "reject_once", "reject_always"
}

/// The kind of a single question asked by the agent.
///
/// Grounded in the real per-agent question tools tracked by Agent-Request-Fixtures
/// M2 (`crates/llm-api-proxy/src/scenario/question_tools.rs`) — see
/// specs/Agent-Question-Automation.md §Question Taxonomy:
///
/// - `free_form` — a bare text prompt (Gemini `text`, Aider `prompt_ask`, and the
///   auto-"Other" fallback of Claude/Codex).
/// - `single_choice` — pick exactly one option (all four structured tools).
/// - `multi_choice` — pick one or more options (only Claude `AskUserQuestion`
///   `multiSelect` and Gemini `ask_user` `choice` support this).
/// - `confirmation` — a yes/no approval (Gemini `yesno`, Aider `confirm_ask`,
///   ACP `request_permission`, boolean policy gates).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionKind {
    FreeForm,
    SingleChoice,
    MultiChoice,
    Confirmation,
}

impl QuestionKind {
    /// Whether this kind presents a fixed list of `options` to choose from.
    pub fn is_choice(self) -> bool {
        matches!(self, QuestionKind::SingleChoice | QuestionKind::MultiChoice)
    }
}

/// Who is expected to answer the question the agent asks.
///
/// `human` is the Input-Required flow; `manager` is the Manager Agent replying
/// on the user's behalf (see specs/Manager-Agent.md). Both flow through
/// the same delivery path (`Session::deliver`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnsweredBy {
    #[default]
    Human,
    Manager,
}

/// A single selectable option for a choice-kind question.
///
/// Field backing (Agent-Request-Fixtures M2): `id` (Codex `request_user_input`,
/// ACP `request_permission` `optionId`), `label` (all four tools), `description`
/// (Claude/Codex/Gemini), `preview` (Claude `AskUserQuestion` single-select only),
/// `recommended` (rendered per-agent as a label convention — no agent has a
/// dedicated field, see spec §Question Taxonomy).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuestionOption {
    /// Optional stable id (used by Codex/ACP; else keyed by label).
    #[serde(default)]
    pub id: Option<String>,
    /// Human-readable label (required).
    pub label: String,
    /// Optional longer description (Claude/Codex/Gemini).
    #[serde(default)]
    pub description: Option<String>,
    /// Optional example/artifact preview (Claude single-select only).
    #[serde(default)]
    pub preview: Option<String>,
    /// Optional recommendation hint; rendered per-agent as a label convention.
    #[serde(default)]
    pub recommended: Option<bool>,
}

/// The answer the harness automates and asserts for a single question.
///
/// The shape must match the question `kind`:
/// - `free_form` → `{ text: "…" }`
/// - `single_choice` / `multi_choice` → `{ optionIds: [...] }` or
///   `{ optionLabels: [...] }` (a list even for single-select)
/// - `confirmation` → `{ confirm: true|false }`
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpectedAnswer {
    /// Free-form text answer.
    #[serde(default)]
    pub text: Option<String>,
    /// Selected option ids (choice kinds).
    #[serde(default)]
    pub option_ids: Option<Vec<String>>,
    /// Selected option labels (choice kinds).
    #[serde(default)]
    pub option_labels: Option<Vec<String>>,
    /// Confirmation outcome (confirmation kind).
    #[serde(default)]
    pub confirm: Option<bool>,
}

/// A single question within an `agentQuestion` event.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuestionSpec {
    /// Optional stable id (Codex/ACP use ids; else keyed by prompt).
    #[serde(default)]
    pub id: Option<String>,
    /// The question text shown to the user (required).
    pub prompt: String,
    /// Optional short chip label (rendered by agents that show a header).
    #[serde(default)]
    pub header: Option<String>,
    /// The kind of question (required).
    pub kind: QuestionKind,
    /// Optional free-form input hint (Gemini `placeholder`).
    #[serde(default)]
    pub placeholder: Option<String>,
    /// Selectable options; required for choice kinds, forbidden otherwise.
    #[serde(default)]
    pub options: Option<Vec<QuestionOption>>,
    /// The answer the harness automates + asserts (required).
    pub expected_answer: ExpectedAnswer,
}

impl QuestionSpec {
    /// Validate one question's structure against its `kind`.
    fn validate(&self) -> Result<(), String> {
        if self.prompt.trim().is_empty() {
            return Err("agentQuestion question 'prompt' cannot be empty".to_string());
        }

        // options are required for choice kinds and rejected for others.
        match (&self.options, self.kind.is_choice()) {
            (Some(options), true) => {
                if options.is_empty() {
                    return Err(format!(
                        "agentQuestion question '{}' is a choice kind but 'options' is empty",
                        self.prompt
                    ));
                }
                for option in options {
                    if option.label.trim().is_empty() {
                        return Err(format!(
                            "agentQuestion question '{}' has an option with an empty 'label'",
                            self.prompt
                        ));
                    }
                }
            }
            (None, true) => {
                return Err(format!(
                    "agentQuestion question '{}' is a choice kind and requires 'options'",
                    self.prompt
                ));
            }
            (Some(_), false) => {
                return Err(format!(
                    "agentQuestion question '{}' has 'options' but kind {:?} does not take options",
                    self.prompt, self.kind
                ));
            }
            (None, false) => {}
        }

        // expectedAnswer shape must match the kind.
        self.validate_expected_answer()
    }

    /// Validate the `expectedAnswer` shape matches this question's `kind` and,
    /// for choice kinds, references real options.
    fn validate_expected_answer(&self) -> Result<(), String> {
        let answer = &self.expected_answer;
        let has_text = answer.text.is_some();
        let has_ids = answer.option_ids.is_some();
        let has_labels = answer.option_labels.is_some();
        let has_confirm = answer.confirm.is_some();

        match self.kind {
            QuestionKind::FreeForm => {
                if !has_text || has_ids || has_labels || has_confirm {
                    return Err(format!(
                        "agentQuestion question '{}' is free_form; expectedAnswer must be {{ text }} only",
                        self.prompt
                    ));
                }
                if answer.text.as_deref().is_some_and(|t| t.trim().is_empty()) {
                    return Err(format!(
                        "agentQuestion question '{}' expectedAnswer.text cannot be empty",
                        self.prompt
                    ));
                }
            }
            QuestionKind::SingleChoice | QuestionKind::MultiChoice => {
                if has_text || has_confirm {
                    return Err(format!(
                        "agentQuestion question '{}' is a choice kind; expectedAnswer must use optionIds/optionLabels",
                        self.prompt
                    ));
                }
                if has_ids == has_labels {
                    // Both set or both unset are equally invalid: exactly one selector required.
                    return Err(format!(
                        "agentQuestion question '{}' choice expectedAnswer must set exactly one of optionIds or optionLabels",
                        self.prompt
                    ));
                }
                let selected_len = answer
                    .option_ids
                    .as_ref()
                    .map(Vec::len)
                    .or_else(|| answer.option_labels.as_ref().map(Vec::len))
                    .unwrap_or(0);
                if selected_len == 0 {
                    return Err(format!(
                        "agentQuestion question '{}' choice expectedAnswer selects no options",
                        self.prompt
                    ));
                }
                if self.kind == QuestionKind::SingleChoice && selected_len != 1 {
                    return Err(format!(
                        "agentQuestion question '{}' is single_choice but expectedAnswer selects {} options",
                        self.prompt, selected_len
                    ));
                }
                self.validate_selected_options_exist()?;
            }
            QuestionKind::Confirmation => {
                if !has_confirm || has_text || has_ids || has_labels {
                    return Err(format!(
                        "agentQuestion question '{}' is confirmation; expectedAnswer must be {{ confirm }} only",
                        self.prompt
                    ));
                }
            }
        }
        Ok(())
    }

    /// For choice kinds, ensure every selected id/label maps to a real option.
    fn validate_selected_options_exist(&self) -> Result<(), String> {
        let Some(options) = &self.options else {
            return Ok(());
        };
        if let Some(ids) = &self.expected_answer.option_ids {
            for id in ids {
                let exists = options.iter().any(|opt| opt.id.as_deref() == Some(id.as_str()));
                if !exists {
                    return Err(format!(
                        "agentQuestion question '{}' expectedAnswer optionId '{}' is not among the provided options",
                        self.prompt, id
                    ));
                }
            }
        }
        if let Some(labels) = &self.expected_answer.option_labels {
            for label in labels {
                let exists = options.iter().any(|opt| &opt.label == label);
                if !exists {
                    return Err(format!(
                        "agentQuestion question '{}' expectedAnswer optionLabel '{}' is not among the provided options",
                        self.prompt, label
                    ));
                }
            }
        }
        Ok(())
    }
}

/// The `agentQuestion` timeline event: the agent asks the user one or more
/// questions and the harness automates the expected answer(s).
///
/// See specs/Agent-Question-Automation.md for the full design and the
/// per-agent question-tool taxonomy this event abstracts over.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentQuestionData {
    /// Who answers the question (`human` | `manager`; default `human`).
    #[serde(default)]
    pub answered_by: AnsweredBy,
    /// Optional wait budget (ms) for the question to appear.
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// The questions asked at this point (1..=4; richest agents ask several).
    pub questions: Vec<QuestionSpec>,
}

impl AgentQuestionData {
    /// Validate the `agentQuestion` event.
    ///
    /// Rules (Agent-Question-Automation M0):
    /// - at least one question, at most four (matches the richest real tools);
    /// - `options` required for choice kinds, rejected otherwise;
    /// - `expectedAnswer` shape matches `kind` and references real options;
    /// - `answeredBy ∈ {human, manager}` (enforced by the enum during parsing).
    pub fn validate(&self) -> Result<(), String> {
        if self.questions.is_empty() {
            return Err("agentQuestion must contain at least one question".to_string());
        }
        if self.questions.len() > 4 {
            return Err(format!(
                "agentQuestion supports at most 4 questions, got {}",
                self.questions.len()
            ));
        }
        for question in &self.questions {
            question.validate()?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserDecision {
    pub outcome: String, // "selected", "cancelled"
    pub option_id: Option<String>,
}
