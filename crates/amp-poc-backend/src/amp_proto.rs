// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Amp thread-actor protocol server core (reusable).
//!
//! Speaks just enough of the amp RivetKit / thread-actor protocol to drive a
//! REAL amp-cli to its native "Approval Required" surface with only the LLM
//! mocked. See `SPEC.md` for the reconstructed wire protocol (captured
//! first-hand from the amp SEA binary JS).
//!
//! This module is transport-agnostic about *who* mounts it: both the standalone
//! `amp-poc-backend` binary and `llm-api-proxy` build an [`AmpState`] and call
//! [`amp_routes`] (fresh router) or [`merge_amp_routes`] (merge onto an existing
//! `axum::Router`).

use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::Write as _;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use tokio::sync::mpsc;

use crate::bare_engine as bare;

/// One scripted tool call the mock LLM turn should drive real amp to execute,
/// expressed in amp's *native* executor tool vocabulary (e.g. `create_file`,
/// `edit_file`, `Bash`) — see [`AmpProtoConfig::scenario_tools`].
#[derive(Clone, Debug)]
pub struct AmpScenarioTool {
    /// Amp-native tool name amp's local executor recognizes and RUNS
    /// (`create_file`, `edit_file`, `Read`, `Bash`, …). Reverse-engineered
    /// first-hand from the real amp binary's `executor_tools_register` frame.
    pub tool_name: String,
    /// The scenario's canonical `toolCallId` (used only for the AHR broadcast
    /// correlation — amp requires its own `TU-<22 alnum>` lease id, so the served
    /// lease id is generated separately).
    pub tool_call_id: String,
    /// Native args object for the amp tool (already mapped from the scenario's
    /// canonical args, e.g. `{path, content}` for `create_file`).
    pub args: Value,
}

/// One scripted TURN: the tools amp is driven to run, then the assistant text
/// it reports.
///
/// Amp is the one supported agent that does no client-side inference at all —
/// it asks its own service to run the turn — so there is no LLM request for a
/// provider mock to answer. The equivalent seam is here: the turn's tools become
/// `tool_lease`s amp's real executor runs, and the turn's text becomes the
/// assistant message `--execute` prints. Without the text, every amp answer was
/// the fixed string `Done.`, which is a mocked AGENT rather than a mocked
/// provider — the exact thing this milestone removed everywhere else.
#[derive(Clone, Debug, Default)]
pub struct AmpScenarioTurn {
    pub tools: Vec<AmpScenarioTool>,
    /// The assistant's final text for this turn. Empty means "say nothing in
    /// particular", which falls back to `Done.`.
    pub text: String,
}

/// A scenario ROLE as amp sees it: which prompts it answers, and its successive
/// turns.
///
/// The same two matchers `RoleConfig` carries for an LLM-dialect agent, applied
/// to the user message amp sends over its thread socket, and for the same
/// reason: a loop dispatches several phases against one server, and a role that
/// could only be named by one marker made the answer to a review prompt a coin
/// toss. Cursors are per ROLE and live in [`AmpState`], not in a connection, so
/// two `amp --execute` runs against the same server answer from their own
/// positions instead of consuming each other's turn.
#[derive(Clone, Debug, Default)]
pub struct AmpScenarioRole {
    pub name: String,
    /// Every entry must appear in the prompt.
    pub prompt_contains: Vec<String>,
    /// No entry may appear in the prompt.
    pub prompt_excludes: Vec<String>,
    pub turns: Vec<AmpScenarioTurn>,
}

impl AmpScenarioRole {
    /// Whether this role is disqualified by what the prompt carries.
    fn excluded_by(&self, prompt: &str) -> bool {
        self.prompt_excludes.iter().any(|needle| prompt.contains(needle.as_str()))
    }
}

/// The instance key for a set of captures.
///
/// One role definition can answer a dynamic sibling SET — N structurally
/// identical nodes differing only by an interpolated id — and each sibling gets
/// its own playback cursor. With no captures the key is empty, so a scenario
/// that uses no patterns keeps exactly one cursor per role, as before.
fn instance_key(captures: &[(String, String)]) -> String {
    captures.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(";")
}

/// Substitute `${match:name}` in `text` from `captures`.
///
/// An unknown name is an `Err`, for the same reason an unsatisfiable
/// `${prompt_between:…}` is: the alternative is a file written where the loop is
/// not looking, with no explanation attached.
/// The scan and the `${match:` prefix both come from `ah_scenario_format`,
/// which also owns the MATCHER that produced `captures`. This function used to
/// carry its own copy of both — same algorithm, same semantics, its own
/// hardcoded prefix constant — so a change to the placeholder syntax had to be
/// made twice or the two halves of one rule would disagree. Only the wording of
/// the two diagnostics is local.
fn substitute_captures(text: &str, captures: &[(String, String)]) -> Result<String, String> {
    ah_scenario_format::substitute_match_captures(text, |name| {
        captures.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone())
    })
    .map_err(|error| match error {
        ah_scenario_format::MatchCaptureError::Unterminated => {
            format!("unterminated `${{match:…}}` placeholder in {text}")
        }
        ah_scenario_format::MatchCaptureError::UnknownCapture(name) => format!(
            "the role has no `${{match:{name}}}` capture; its `promptContains` must \
             declare it. Captured: {captures:?}"
        ),
    })
}

/// Hook invoked once per scenario tool the moment it is *served* to amp as a
/// `tool_lease`, so the host (`llm-api-proxy`) can broadcast the corresponding
/// expected tool-use event onto its notification socket (the proxy → AHR
/// tool-event bridge). Kept as an opaque callback so the `amp-poc-backend`
/// crate does not need to depend on `llm-api-proxy` / `ah-core` (which would be
/// a dependency cycle — `llm-api-proxy` depends on `amp-poc-backend`).
///
/// Arguments: `(event_index, served_tool)`.
pub type ToolEventHook = Arc<dyn Fn(usize, &AmpScenarioTool) + Send + Sync>;

/// Hook fired once with amp's `executor_tools_register` tool array so the host
/// (`llm-api-proxy`) can funnel it through its single request-capture mechanism
/// (`RequestRecorder`). amp declares its tools client-side (server-side
/// inference means it never sends an OpenAI/Anthropic `tools` request the proxy
/// could log), so this hook is the ONLY source of amp's tool schema for the
/// agent-archive corpus. The argument is the tools JSON array.
pub type ToolsRegisterHook = Arc<dyn Fn(&Value) + Send + Sync>;

/// Resolve a scenario placeholder in `text` against the live `prompt`.
///
/// Supplied by the host (`llm-api-proxy`) rather than implemented here, so the
/// scenario LANGUAGE has exactly one definition. A scenario cannot spell out a
/// path the caller chose at run time — an orchestration loop tells the agent to
/// write its report at a per-round path inside a temporary workspace — and
/// `${prompt_between:AFTER|BEFORE}` lifts it out of the prompt instead. An
/// unsatisfiable capture must be an `Err`, never a silent empty substitution: a
/// file written where the loop is not looking is a failure with no explanation
/// attached.
pub type PromptResolver = Arc<dyn Fn(&str, &str) -> Result<String, String> + Send + Sync>;

/// Decide whether a role's `promptContains` literals claim a prompt, and with
/// what captures.
///
/// Supplied by the host (`llm-api-proxy`) for the same reason as
/// [`PromptResolver`]: the scenario LANGUAGE has exactly one definition, and a
/// second implementation of `${match:…}` here would disagree with it in the
/// direction that answers a prompt rather than declining it. `None` means the
/// role does not claim the prompt; `Some(captures)` claims it, with the bare
/// tokens the pattern lifted out (empty when the role uses no pattern).
pub type PromptMatcher =
    Arc<dyn Fn(&[String], &str) -> Option<Vec<(String, String)>> + Send + Sync>;

/// Fired once per user message amp sends, with the prompt text.
///
/// The host records it into the SAME request log every other agent's upstream
/// traffic lands in. That log is what a test asserts a prompt against — "the
/// loop's prompt reached the model" — and amp is the one agent that never sends
/// an LLM request, so without this hook every amp case would have an empty
/// prompt trace and every assertion about what the loop SAID would be vacuous.
pub type PromptHook = Arc<dyn Fn(&str) + Send + Sync>;

/// Configuration for the amp protocol server core.
#[derive(Clone, Debug, Default)]
pub struct AmpProtoConfig {
    /// Marker file the mocked "shell" tool touches when approved.
    pub marker: Option<PathBuf>,
    /// Optional file to append every WS frame to (jsonl).
    pub framelog: Option<PathBuf>,
    /// Scripted tool calls to serve, in order, as amp `tool_lease`s driving the
    /// real amp executor to RUN each tool. When empty the server falls back to
    /// the standalone-POC single Bash-`touch <marker>` lease (preserving the
    /// `amp-poc-backend` binary's existing approval-dialog behavior).
    pub scenario_tools: Vec<AmpScenarioTool>,
    /// Scenario ROLES, when the host parsed a scenario that has them.
    ///
    /// Takes precedence over [`Self::scenario_tools`]: a role knows which
    /// prompt it answers and what to SAY, which a flat tool list does not.
    /// Empty leaves the two older paths exactly as they were — the standalone
    /// `amp-poc-backend` binary's approval-dialog flow, and the flat tool list.
    pub scenario_roles: Vec<AmpScenarioRole>,
    /// The workspace a relative tool path is resolved against.
    ///
    /// amp's `create_file` / `edit_file` / `Read` reject a relative path, so a
    /// scenario that names a file the way every other agent's scenario does —
    /// workspace-relative — has to be made absolute for amp somewhere. It
    /// cannot be done when the tool list is BUILT, because a path can be a
    /// `${prompt_between:…}` capture whose value is only known once the prompt
    /// arrives; joining the placeholder itself under the workspace produced
    /// `<workspace>/C:/Users/…/review-1.json`, which amp then failed to
    /// `mkdir`. So the join happens here, after resolution, on the value amp
    /// will actually be handed.
    pub workspace_root: Option<PathBuf>,
}

/// The turn state of ONE `amp` executor client, INDEPENDENT of the websocket
/// that happens to be carrying it.
///
/// amp treats the thread actor as SERVER-side state, and its executor transport
/// re-handshakes over the life of a single `amp --execute` run: the captured
/// wire trace of the very first session shows `executor_connect` with
/// `handshakeSeq: 1`, then `client_append_user_msg`, then a second
/// `executor_connect` with `handshakeSeq: 2` and the SAME `clientId`, and only
/// after that the `executor_tools_register` / `executor_tools_bootstrap_complete`
/// pair. (amp's own `connectAsExecutor` passes `executorClientID:
/// this.options.clientID` on every attempt, so the id is stable by construction
/// and `handshakeSeq` is what advances.)
///
/// When this state lived on the per-connection [`Driver`], those two halves
/// landed on two different objects: connection 1 held `user_msg_pending`,
/// connection 2 held `tools_seen`, neither ever satisfied both preconditions of
/// [`Driver::maybe_begin_scenario_turn`], no `tool_lease` was ever served, and
/// amp — which has no client-side turn timeout — sat pinging the socket until
/// the test's own 480s budget expired.
///
/// Keying on `clientId` (rather than on the thread id, which this server mints
/// ONCE per process and therefore shares across every `amp` run in a test) is
/// what makes this per-SESSION rather than per-server: each `amp --execute`
/// process brings its own `amp-x-<uuid>`, so successive phases of a loop get
/// independent state and the reviewer fan-out's two concurrent `amp`s do not
/// collide on the one thread id they share.
#[derive(Default)]
struct AmpSession {
    /// Index into the session's script of the tool currently leased to amp.
    served: usize,
    /// Whether the lease at [`Self::served`] is still awaiting its
    /// `executor_tool_result`. Set when a lease is written to a socket, cleared
    /// when its result arrives — so a reconnect can tell "amp still owes me a
    /// result" from "the turn is between tools".
    lease_outstanding: bool,
    /// Set once the scripted turn has been finished so a duplicate
    /// `executor_tool_result` (amp may emit bootstrap + real results) does not
    /// re-drive the turn.
    turn_finished: bool,
    /// Guards begin_turn so a single user message drives exactly one turn.
    turn_started: bool,
    /// Set once amp's `client_append_user_msg` has arrived.
    user_msg_pending: bool,
    /// Set once amp's executor has finished registering its tools
    /// (`executor_tools_register` / `executor_tools_bootstrap_complete`). The
    /// scripted turn is deferred until this is true so amp's real tool schema is
    /// mirrored to the archive request log BEFORE the (fast) turn completes and
    /// amp exits — otherwise `--execute` amp can exit before bootstrapping.
    tools_seen: bool,
    /// Stable assistant messageId for the current turn. amp registers this id in
    /// `currentTurnAssistantIds` when it sees a *busy* `agent_state` carrying it,
    /// and the final `message_added` MUST reuse it or amp's execute-mode
    /// completion check (`nXT`) rejects the frame and never exits. Reconstructed
    /// first-hand from the amp binary.
    turn_msg_id: Option<String>,
    /// The scenario turn this session is playing, chosen from the user message
    /// by [`AmpState::take_turn_for`]. `None` on the flat-tool and
    /// standalone-POC paths, which have no roles.
    ///
    /// It lives here and not on the connection because taking it CONSUMED a
    /// role cursor: a reconnect that had to re-take it would be handed the
    /// NEXT turn, or none at all once the role ran out.
    selected_turn: Option<AmpScenarioTurn>,
    /// [`Driver::connection_id`] of the gateway socket that last drove this
    /// turn, so a re-drive happens once per NEW connection rather than on every
    /// bootstrap frame (amp re-sends `executor_tools_register` within a single
    /// connection).
    driving_connection: u64,
}

impl AmpSession {
    /// Fold whatever a pre-handshake connection accumulated into the session it
    /// turns out to belong to.
    ///
    /// `executor_connect` is the first frame amp sends in every trace captured
    /// so far, so in practice there is nothing to fold. It is done anyway
    /// because the alternative — silently dropping a `client_append_user_msg`
    /// that arrived before the handshake — is the exact class of bug this whole
    /// type exists to remove, and it would present as the same silent hang.
    fn absorb(&mut self, other: AmpSession) {
        self.user_msg_pending |= other.user_msg_pending;
        self.tools_seen |= other.tools_seen;
        self.turn_started |= other.turn_started;
        self.turn_finished |= other.turn_finished;
        self.lease_outstanding |= other.lease_outstanding;
        self.served = self.served.max(other.served);
        if self.selected_turn.is_none() {
            self.selected_turn = other.selected_turn;
        }
        if self.turn_msg_id.is_none() {
            self.turn_msg_id = other.turn_msg_id;
        }
    }

    /// Arm this session to play `turn`, discarding every trace of the previous
    /// one.
    ///
    /// Reset as a UNIT rather than field by field: a turn that inherited a
    /// stale `served`, a stale `turn_finished`, or the previous turn's
    /// assistant `messageId` would either be skipped outright or closed with an
    /// id amp does not have in `currentTurnAssistantIds`, and both present as
    /// the same silent hang.
    fn begin_new_turn(&mut self, turn: AmpScenarioTurn) {
        self.selected_turn = Some(turn);
        self.served = 0;
        self.lease_outstanding = false;
        self.turn_started = false;
        self.turn_finished = false;
        self.turn_msg_id = None;
        self.driving_connection = 0;
        self.user_msg_pending = true;
    }
}

/// Shared server state for the amp protocol endpoints.
///
/// Cheaply cloneable (all interior state is `Arc`-shared) so it can be mounted
/// on an `axum::Router` and captured by handlers.
#[derive(Clone)]
pub struct AmpState {
    config: Arc<AmpProtoConfig>,
    /// AMP_URL origin as amp sees it (scheme://host:port), for metadata clientEndpoint.
    self_origin: Arc<Mutex<Option<String>>>,
    framelog: Arc<Mutex<Option<std::fs::File>>>,
    /// Stable thread id shared across credentials + ws + getThread.
    thread_id: Arc<String>,
    /// Scripted tool calls to serve (mirror of [`AmpProtoConfig::scenario_tools`]).
    scenario_tools: Arc<Vec<AmpScenarioTool>>,
    /// Scenario roles (mirror of [`AmpProtoConfig::scenario_roles`]).
    scenario_roles: Arc<Vec<AmpScenarioRole>>,
    /// One playback cursor per role INSTANCE, INDEPENDENT of the others and of
    /// any connection — see [`AmpScenarioRole`].
    ///
    /// Keyed by `(role index, instance key)` rather than by role index alone: a
    /// role whose `promptContains` carries a `${match:…}` pattern answers a SET
    /// of siblings, and two siblings sharing a cursor would hand the second one
    /// the first's exhausted position.
    role_cursors: Arc<Mutex<HashMap<(usize, String), usize>>>,
    /// One [`AmpSession`] per executor `clientId`, so a turn survives the
    /// executor re-handshake amp performs mid-run. See [`AmpSession`].
    sessions: Arc<Mutex<HashMap<String, Arc<Mutex<AmpSession>>>>>,
    /// Optional broadcast hook fired when each scenario tool is served.
    tool_event_hook: Option<ToolEventHook>,
    /// Optional hook fired once with amp's registered tool schema so the host
    /// records it through the single [`ToolsRegisterHook`] mechanism.
    tools_register_hook: Option<ToolsRegisterHook>,
    /// Guards the one-shot fire of [`Self::tools_register_hook`].
    tools_logged: Arc<AtomicBool>,
    /// Resolves scenario placeholders against the live prompt (see
    /// [`PromptResolver`]).
    prompt_resolver: Option<PromptResolver>,
    /// Decides which role claims a prompt, and with what captures (see
    /// [`PromptMatcher`]).
    prompt_matcher: Option<PromptMatcher>,
    /// Mirrors each prompt amp sends into the host's request log (see
    /// [`PromptHook`]).
    prompt_hook: Option<PromptHook>,
}

impl AmpState {
    /// Build a new state from [`AmpProtoConfig`], opening the framelog if configured.
    pub fn new(config: AmpProtoConfig) -> Self {
        let framelog = config.framelog.as_ref().map(|p| {
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(p)
                .expect("open framelog")
        });
        let scenario_tools = Arc::new(config.scenario_tools.clone());
        let scenario_roles = Arc::new(config.scenario_roles.clone());
        let role_cursors = Arc::new(Mutex::new(HashMap::new()));
        AmpState {
            config: Arc::new(config),
            self_origin: Arc::new(Mutex::new(None)),
            framelog: Arc::new(Mutex::new(framelog)),
            thread_id: Arc::new(format!("T-{}", uuid::Uuid::new_v4())),
            scenario_tools,
            scenario_roles,
            role_cursors,
            sessions: Arc::new(Mutex::new(HashMap::new())),
            tool_event_hook: None,
            tools_register_hook: None,
            tools_logged: Arc::new(AtomicBool::new(false)),
            prompt_resolver: None,
            prompt_matcher: None,
            prompt_hook: None,
        }
    }

    /// Attach the host's scenario-placeholder resolver (see [`PromptResolver`]).
    pub fn with_prompt_resolver(mut self, resolver: PromptResolver) -> Self {
        self.prompt_resolver = Some(resolver);
        self
    }

    /// Attach the host's role matcher (see [`PromptMatcher`]).
    pub fn with_prompt_matcher(mut self, matcher: PromptMatcher) -> Self {
        self.prompt_matcher = Some(matcher);
        self
    }

    /// Attach the host's prompt recorder (see [`PromptHook`]).
    pub fn with_prompt_hook(mut self, hook: PromptHook) -> Self {
        self.prompt_hook = Some(hook);
        self
    }

    /// Resolve every placeholder in `turn` against `prompt`.
    ///
    /// An unsatisfiable capture replaces the turn with an explicit failure
    /// message rather than leaving the placeholder in a path amp would then
    /// create literally — a directory called `${prompt_between:…}` in the
    /// workspace is a far worse diagnostic than a sentence saying which anchor
    /// the prompt did not contain.
    fn resolve_turn(
        &self,
        mut turn: AmpScenarioTurn,
        prompt: &str,
        captures: &[(String, String)],
    ) -> AmpScenarioTurn {
        let Some(resolver) = &self.prompt_resolver else {
            return turn;
        };
        let mut failure: Option<String> = None;
        let mut resolve = |text: &str| -> String {
            // `${match:…}` first: it names the SIBLING this turn is answering
            // for, and a `${prompt_between:…}` anchor may well be written in
            // terms of it.
            let substituted = match substitute_captures(text, captures) {
                Ok(substituted) => substituted,
                Err(message) => {
                    failure.get_or_insert(message);
                    return text.to_string();
                }
            };
            match resolver(&substituted, prompt) {
                Ok(resolved) => resolved,
                Err(message) => {
                    failure.get_or_insert(message);
                    substituted
                }
            }
        };
        // Not a redundant closure call: `resolve` is handed to `resolve_strings`
        // for every tool below, so it genuinely outlives this first use. Clippy
        // sees only that the first call follows the declaration.
        #[allow(clippy::redundant_closure_call)]
        {
            turn.text = resolve(&turn.text);
        }
        for tool in turn.tools.iter_mut() {
            tool.args = resolve_strings(&tool.args, &mut resolve);
            // …and only NOW decide whether the path amp is handed is absolute.
            // Before resolution every captured path looks relative, because it
            // is still the literal text `${prompt_between:…}`.
            absolutize_tool_path(&mut tool.args, self.config.workspace_root.as_deref());
        }
        if let Some(message) = failure {
            return AmpScenarioTurn {
                tools: Vec::new(),
                text: format!("SCENARIO CAPTURE FAILED: {message}"),
            };
        }
        turn
    }

    /// Take the next turn for whichever role answers `prompt`, advancing that
    /// role's own cursor.
    ///
    /// The most SPECIFIC match wins — the role with the most `promptContains`
    /// entries — because a scenario names a narrow phase by adding markers to a
    /// prompt a broader phase also matches, and roles are stored in whatever
    /// order the file listed them. `None` means either no role claims this
    /// prompt or the one that does has no turns left; the caller reports that
    /// rather than inventing an answer, so a scenario that has drifted from the
    /// loop fails loudly instead of silently returning "Done."
    fn take_turn_for(&self, prompt: &str) -> Option<(AmpScenarioTurn, Vec<(String, String)>)> {
        let (index, _, captures) = self
            .scenario_roles
            .iter()
            .enumerate()
            .filter(|(_, role)| !role.excluded_by(prompt))
            .filter_map(|(index, role)| {
                let captures = self.match_role(role, prompt)?;
                Some((index, role, captures))
            })
            .max_by_key(|(_, role, _)| role.prompt_contains.len())?;
        let key = (index, instance_key(&captures));
        let cursor = {
            let mut cursors =
                self.role_cursors.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let slot = cursors.entry(key).or_insert(0);
            let cursor = *slot;
            *slot += 1;
            cursor
        };
        self.scenario_roles[index]
            .turns
            .get(cursor)
            .cloned()
            .map(|turn| (turn, captures))
    }

    /// The [`AmpSession`] belonging to `client_id`, creating it on first sight.
    ///
    /// One entry per `amp` process for the life of the server. That is bounded
    /// by how many agent sessions a test drives (a handful), and it is
    /// deliberately NOT evicted on disconnect: a disconnect is precisely when
    /// the state has to survive.
    fn session_for(&self, client_id: &str) -> Arc<Mutex<AmpSession>> {
        let mut sessions = self.sessions.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(sessions.entry(client_id.to_string()).or_default())
    }

    /// Whether `role` claims `prompt`, and with what captures.
    ///
    /// Delegates to the host's [`PromptMatcher`] when one is attached, so the
    /// `${match:…}` language has one definition. Without a matcher — the
    /// standalone `amp-poc-backend` binary — this is the plain all-of substring
    /// test it always was.
    fn match_role(&self, role: &AmpScenarioRole, prompt: &str) -> Option<Vec<(String, String)>> {
        match &self.prompt_matcher {
            Some(matcher) => matcher(&role.prompt_contains, prompt),
            None => role
                .prompt_contains
                .iter()
                .all(|needle| prompt.contains(needle.as_str()))
                .then(Vec::new),
        }
    }

    /// Attach a broadcast hook fired when each scripted scenario tool is served
    /// to amp (see [`ToolEventHook`]). Used by `llm-api-proxy` to bridge amp's
    /// tool activity into the AHR expected-event stream.
    pub fn with_tool_event_hook(mut self, hook: ToolEventHook) -> Self {
        self.tool_event_hook = Some(hook);
        self
    }

    /// Attach a hook fired once with amp's `executor_tools_register` tool array
    /// so the host records amp's tool schema through its single
    /// request-capture mechanism (see [`ToolsRegisterHook`]).
    pub fn with_tools_register_hook(mut self, hook: ToolsRegisterHook) -> Self {
        self.tools_register_hook = Some(hook);
        self
    }

    /// The stable thread id this state hands out.
    pub fn thread_id(&self) -> &str {
        self.thread_id.as_str()
    }
}

/// Generate a 22-character alphanumeric suffix for amp's `TU-`/`M-` ids.
///
/// amp's thread-actor Zod schema requires tool-call ids of the form
/// `TU-<22 alnum>` and message ids `M-<22 alnum>`; a mismatched shape makes amp
/// silently drop the frame. A hyphen-free uuid simple form yields 32 hex chars;
/// take the first 22.
fn amp_alnum_22() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..22].to_string()
}

/// Make a tool call's `path` argument absolute, if it is not already.
///
/// amp rejects a relative path outright, and a scenario names its files
/// workspace-relative because that is the form every other agent's dialect is
/// generated from. Applied AFTER placeholder resolution: a `${prompt_between:…}`
/// capture is a relative-looking string that resolves to an absolute path, so
/// joining it earlier nests the absolute path under the workspace and amp fails
/// to create the directory.
///
/// A path that is already absolute is left exactly as it is — which is the whole
/// point of doing this here.
fn absolutize_tool_path(args: &mut Value, workspace_root: Option<&std::path::Path>) {
    let Some(root) = workspace_root else {
        return;
    };
    let Some(map) = args.as_object_mut() else {
        return;
    };
    let Some(path) = map.get("path").and_then(Value::as_str) else {
        return;
    };
    if path.is_empty() || std::path::Path::new(path).is_absolute() {
        return;
    }
    let joined = root.join(path).to_string_lossy().to_string();
    map.insert("path".to_string(), Value::String(joined));
}

/// Rewrite every string in `value` through `resolve`.
fn resolve_strings(value: &Value, resolve: &mut impl FnMut(&str) -> String) -> Value {
    match value {
        Value::String(text) => Value::String(resolve(text)),
        Value::Array(items) => {
            Value::Array(items.iter().map(|item| resolve_strings(item, resolve)).collect())
        }
        Value::Object(map) => Value::Object(
            map.iter().map(|(k, v)| (k.clone(), resolve_strings(v, resolve))).collect(),
        ),
        other => other.clone(),
    }
}

/// Every string amp put in a `client_append_user_msg`, concatenated.
///
/// Written as a WALK rather than against one field path on purpose. The frame's
/// shape is amp's own business and has moved between releases (`params.message
/// .content[].text`, `params.text`, a bare string), and a role matcher that
/// silently sees an empty prompt matches the wrong role rather than failing —
/// so every string under the frame is collected and the matchers are applied to
/// the lot. `type`/`method`/`jsonrpc` are skipped: they are frame plumbing, and
/// a marker that happened to appear in them would not be the prompt.
fn collect_user_text(frame: &Value) -> String {
    fn walk(value: &Value, out: &mut Vec<String>) {
        match value {
            Value::String(text) => out.push(text.clone()),
            Value::Array(items) => items.iter().for_each(|item| walk(item, out)),
            Value::Object(map) => {
                for (key, nested) in map {
                    if matches!(
                        key.as_str(),
                        "type" | "method" | "jsonrpc" | "id" | "role" | "messageId" | "threadId"
                    ) {
                        continue;
                    }
                    walk(nested, out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(frame, &mut out);
    out.join("\n")
}

fn logframe(state: &AmpState, dir: &str, kind: &str, v: &Value) {
    // Structured stderr line + optional jsonl.
    tracing::info!(target: "amp_proto", dir, kind, "%{}", v);
    if let Ok(mut g) = state.framelog.lock() {
        if let Some(f) = g.as_mut() {
            let _ = writeln!(f, "{}", json!({"dir": dir, "kind": kind, "frame": v}));
            let _ = f.flush();
        }
    }
}

fn logtext(state: &AmpState, dir: &str, kind: &str, s: &str) {
    tracing::info!(target: "amp_proto", dir, kind, text = %s, "text-frame");
    if let Ok(mut g) = state.framelog.lock() {
        if let Some(f) = g.as_mut() {
            let _ = writeln!(f, "{}", json!({"dir": dir, "kind": kind, "text": s}));
            let _ = f.flush();
        }
    }
}

/// Build a fresh `axum::Router` serving only the amp protocol endpoints, with
/// the state already applied (so it is a `Router<()>` ready to serve or merge).
///
/// Used by the standalone `amp-poc-backend` binary.
pub fn amp_routes(state: AmpState) -> Router {
    Router::new()
        .route("/api/internal", post(api_internal))
        .route("/api/thread-actors", post(thread_actors))
        .route("/api/user-actor-credentials", post(user_actor_credentials))
        // RivetKit engine base at /actors
        .route("/actors/metadata", get(actors_metadata))
        .route("/actors/gateway/threadActor/websocket/", get(gateway_ws))
        // tolerate trailing-less path just in case
        .route("/actors/gateway/threadActor/websocket", get(gateway_ws))
        // userActor uses RivetKit engine .connect() (BARE-framed)
        .route("/actors/gateway/userActor/connect", get(user_connect_ws))
        .route("/actors/gateway/userActor/connect/", get(user_connect_ws))
        .with_state(state)
}

/// Merge the amp protocol routes onto an existing `axum::Router`.
///
/// Used by `llm-api-proxy` to add the amp backend alongside its other routes.
/// The routes are namespaced under `/api/*` and `/actors/*`, which do not
/// collide with the proxy's `/v1/*`, `/responses`, cursor, or gemini routes.
/// The amp routes carry their own state (applied in [`amp_routes`]), so this is
/// a plain `Router::merge` and does not disturb the host router's state type.
pub fn merge_amp_routes(app: Router, state: AmpState) -> Router {
    app.merge(amp_routes(state))
}

fn capture_origin(state: &AmpState, headers: &HeaderMap) {
    let host = headers.get("host").and_then(|h| h.to_str().ok()).map(|s| s.to_string());
    if let Some(host) = host {
        let mut g = state.self_origin.lock().unwrap();
        if g.is_none() {
            *g = Some(format!("http://{host}"));
        }
    }
}

/// POST /api/internal?<method>
async fn api_internal(
    State(state): State<AmpState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    body: String,
) -> impl IntoResponse {
    capture_origin(&state, &headers);
    // The method is the (only) query key with an empty value, e.g. ?getUserInfo
    let method = q.keys().next().cloned().unwrap_or_else(|| "<none>".into());
    tracing::info!(%method, %body, "api_internal");

    let tid = state.thread_id.as_str();
    let result: Value = match method.as_str() {
        "getUserInfo" => json!({
            "email": "auth-bypass-user@example.com",
            // `features` MUST be an array of {name, enabled}; amp does
            // features?.some((f)=>f.name===X && f.enabled).
            "features": [],
            "team": null,
            "displayName": "Auth Bypass User",
            "handle": "auth-bypass-user"
        }),
        "loadPlugins" => json!([]),
        "notices" => json!([]),
        "getThread" => {
            // amp asks for thread state; report not-found so it creates fresh.
            return Json(json!({
                "ok": false,
                "result": null,
                "error": {"code": "thread-not-found", "message": "not found"}
            }));
        }
        _ => Value::Null,
    };
    let _ = tid;
    Json(json!({"ok": true, "result": result, "error": null}))
}

/// POST /api/thread-actors
async fn thread_actors(
    State(state): State<AmpState>,
    headers: HeaderMap,
    body: String,
) -> impl IntoResponse {
    capture_origin(&state, &headers);
    tracing::info!(%body, "thread_actors create");
    let thread_id = state.thread_id.as_str().to_string();
    Json(json!({
        "threadId": thread_id,
        "wsToken": "poc-ws-token",
        "ownerUserId": "auth-bypass-user",
        "threadVersion": 1,
        "usesDtw": true,
        "usesThreadActors": true,
        "executorType": "local-client",
        "agentMode": "smart"
    }))
}

/// POST /api/user-actor-credentials
/// amp requires { userId, wsToken, poolName } in the response.
async fn user_actor_credentials(
    State(state): State<AmpState>,
    headers: HeaderMap,
    body: String,
) -> impl IntoResponse {
    capture_origin(&state, &headers);
    // This request is credential-bearing. Keep enough metadata to diagnose
    // malformed/oversized requests without copying tokens into persistent logs.
    log_user_actor_credentials_request(body.len());
    Json(json!({
        "userId": "auth-bypass-user",
        "wsToken": "poc-ws-token",
        "poolName": "default",
        "threadId": state.thread_id.as_str(),
        "threadVersion": 1
    }))
}

fn log_user_actor_credentials_request(body_bytes: usize) {
    tracing::info!(body_bytes, "user_actor_credentials");
}

/// GET /actors/metadata?namespace=default
async fn actors_metadata(
    State(state): State<AmpState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> impl IntoResponse {
    capture_origin(&state, &headers);
    let origin = state
        .self_origin
        .lock()
        .unwrap()
        .clone()
        .unwrap_or_else(|| "http://127.0.0.1:8790".into());
    let client_endpoint = format!("{origin}/actors");
    tracing::info!(?q, %client_endpoint, "actors_metadata");
    Json(json!({
        "clientEndpoint": client_endpoint,
        "clientNamespace": "default"
    }))
}

/// Select the WS subprotocol amp offered that we accept (`rivet`).
fn select_rivet_subprotocol(headers: &HeaderMap) -> Option<String> {
    headers
        .get("sec-websocket-protocol")
        .and_then(|h| h.to_str().ok())
        .unwrap_or("")
        .split(',')
        .map(|s| s.trim())
        .find(|s| *s == "rivet")
        .map(|s| s.to_string())
}

fn echo_subprotocol(
    mut resp: axum::response::Response,
    selected: Option<String>,
) -> axum::response::Response {
    if let Some(sel) = selected {
        if let Ok(val) = axum::http::HeaderValue::from_str(&sel) {
            resp.headers_mut().insert("sec-websocket-protocol", val);
        }
    }
    resp
}

/// GET /actors/gateway/threadActor/websocket/  (RivetKit raw ws tunnel)
async fn gateway_ws(
    State(state): State<AmpState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    tracing::info!(?q, "gateway_ws upgrade");
    // amp requests subprotocols: rivet, rivet_encoding.bare,
    // rivet_skip_ready_wait, rivet_conn_params.<...>. We must select one it
    // offered; echo `rivet` back so the handshake completes.
    let selected = select_rivet_subprotocol(&headers);
    let thread_id = q.get("rvt-key").cloned().unwrap_or_default();
    let st = state.clone();
    let resp = ws
        .on_upgrade(move |socket| handle_gateway_socket(st, socket, thread_id))
        .into_response();
    echo_subprotocol(resp, selected)
}

/// GET /actors/gateway/userActor/connect  (RivetKit engine .connect(), BARE-framed)
async fn user_connect_ws(
    State(state): State<AmpState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    tracing::info!(?q, "user_connect_ws upgrade");
    let selected = select_rivet_subprotocol(&headers);
    let user_key = q.get("rvt-key").cloned().unwrap_or_default();
    let st = state.clone();
    let resp = ws
        .on_upgrade(move |socket| handle_user_connect_socket(st, socket, user_key))
        .into_response();
    echo_subprotocol(resp, selected)
}

async fn handle_user_connect_socket(state: AmpState, socket: WebSocket, user_key: String) {
    use futures_util::sink::SinkExt;
    use futures_util::stream::StreamExt;
    tracing::info!(%user_key, "userActor engine connected");

    let (mut sink, mut stream) = socket.split();

    // Send the engine Init frame immediately (BARE, binary).
    let actor_id = format!("UA-{user_key}");
    let conn_id = format!("C-{}", uuid::Uuid::new_v4());
    let init = bare::encode_init(&actor_id, &conn_id, "poc-conn-token");
    logframe(
        &state,
        "s2c",
        "engine-init",
        &json!({"actorId": actor_id, "connectionId": conn_id, "bytes": init.len()}),
    );
    if sink.send(Message::Binary(init.into())).await.is_err() {
        return;
    }

    while let Some(Ok(msg)) = stream.next().await {
        let bytes = match msg {
            Message::Binary(b) => b.to_vec(),
            Message::Text(t) => t.as_bytes().to_vec(),
            Message::Close(_) => break,
            Message::Ping(p) => {
                let _ = sink.send(Message::Pong(p)).await;
                continue;
            }
            _ => continue,
        };
        match bare::decode_to_server(&bytes) {
            Some(bare::ToServer::ActionRequest { id, name, .. }) => {
                logframe(
                    &state,
                    "c2s",
                    "engine-action",
                    &json!({"id": id, "name": name}),
                );
                // Reply with an empty result so amp proceeds.
                let output = match name.as_str() {
                    // returns array of recent threads -> empty array
                    "getRecentThreads" => bare::cbor_empty_array(),
                    // registration/heartbeat -> null-ish; empty array is safe for iteration
                    _ => bare::cbor_null(),
                };
                let frame = bare::encode_action_response(id, &output);
                logframe(
                    &state,
                    "s2c",
                    "engine-action-response",
                    &json!({"id": id, "outputBytes": output.len()}),
                );
                if sink.send(Message::Binary(frame.into())).await.is_err() {
                    break;
                }
            }
            Some(bare::ToServer::SubscriptionRequest {
                event_name,
                subscribe,
            }) => {
                logframe(
                    &state,
                    "c2s",
                    "engine-subscription",
                    &json!({"eventName": event_name, "subscribe": subscribe}),
                );
                // Subscriptions need no immediate reply.
            }
            Some(bare::ToServer::Unknown(tag)) => {
                logframe(
                    &state,
                    "c2s",
                    "engine-unknown",
                    &json!({"tag": tag, "len": bytes.len()}),
                );
            }
            None => {
                logframe(
                    &state,
                    "c2s",
                    "engine-undecodable",
                    &json!({"len": bytes.len()}),
                );
            }
        }
    }
    tracing::info!(%user_key, "userActor closed");
}

async fn handle_gateway_socket(state: AmpState, socket: WebSocket, thread_id: String) {
    tracing::info!(%thread_id, "gateway ws connected");

    let (mut sink, mut stream) = {
        use futures_util::stream::StreamExt;
        socket.split()
    };

    // Channel so the driver logic can push frames to the client.
    let (tx, mut rx) = mpsc::unbounded_channel::<Message>();

    // Sender task.
    let send_task = tokio::spawn(async move {
        use futures_util::sink::SinkExt;
        while let Some(msg) = rx.recv().await {
            if sink.send(msg).await.is_err() {
                break;
            }
        }
    });

    let driver = Driver::new(state.clone(), tx.clone(), thread_id.clone());

    use futures_util::stream::StreamExt;
    while let Some(Ok(msg)) = stream.next().await {
        match msg {
            Message::Text(t) => {
                let t = t.to_string();
                // app-level keepalive
                if t == "ping" {
                    logtext(&state, "c2s", "ping", &t);
                    let _ = tx.send(Message::Text("pong".into()));
                    continue;
                }
                match serde_json::from_str::<Value>(&t) {
                    Ok(v) => {
                        logframe(&state, "c2s", "json", &v);
                        driver.on_client_message(&v);
                    }
                    Err(_) => logtext(&state, "c2s", "raw", &t),
                }
            }
            Message::Binary(b) => {
                let s = String::from_utf8_lossy(&b).to_string();
                match serde_json::from_str::<Value>(&s) {
                    Ok(v) => {
                        logframe(&state, "c2s", "json-bin", &v);
                        driver.on_client_message(&v);
                    }
                    Err(_) => logtext(&state, "c2s", "raw-bin", &s),
                }
            }
            Message::Close(c) => {
                tracing::info!(?c, "gateway ws close");
                break;
            }
            Message::Ping(p) => {
                let _ = tx.send(Message::Pong(p));
            }
            _ => {}
        }
    }
    drop(tx);
    let _ = send_task.await;
    tracing::info!(%thread_id, "gateway ws closed");
}

/// Monotonic id per gateway websocket, so [`AmpSession`] can tell a re-drive
/// after a reconnect from a repeated bootstrap frame on the SAME socket (amp
/// sends `executor_tools_register` more than once per connection).
static NEXT_CONNECTION_ID: AtomicU64 = AtomicU64::new(1);

/// Drives the amp thread-actor conversation state machine.
///
/// The Driver owns only what is genuinely per-CONNECTION — the socket's send
/// channel and its identity. Everything about the TURN lives in the
/// [`AmpSession`] this driver binds to at `executor_connect`, because amp
/// re-handshakes its executor mid-run and a turn stranded on the previous
/// connection is a turn that never completes.
pub struct Driver {
    state: AmpState,
    tx: mpsc::UnboundedSender<Message>,
    thread_id: String,
    /// This websocket's identity (see [`NEXT_CONNECTION_ID`]).
    connection_id: u64,
    /// The executor session this connection is serving.
    ///
    /// Starts as a private, unshared session because `clientId` is only known
    /// once `executor_connect` arrives; [`Driver::bind_session`] then swaps in
    /// the shared one and folds anything the private one accumulated.
    session: Mutex<Arc<Mutex<AmpSession>>>,
}

impl Driver {
    pub fn new(state: AmpState, tx: mpsc::UnboundedSender<Message>, thread_id: String) -> Self {
        Self {
            state,
            tx,
            thread_id,
            connection_id: NEXT_CONNECTION_ID.fetch_add(1, Ordering::SeqCst),
            session: Mutex::new(Arc::new(Mutex::new(AmpSession::default()))),
        }
    }

    /// The session handle this connection is currently serving.
    fn session(&self) -> Arc<Mutex<AmpSession>> {
        Arc::clone(&self.session.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
    }

    /// Run `f` against this connection's session state.
    fn with_session<R>(&self, f: impl FnOnce(&mut AmpSession) -> R) -> R {
        let session = self.session();
        let mut guard = session.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&mut guard)
    }

    /// Adopt the shared session for `client_id`, carrying over anything this
    /// connection recorded before the handshake named it.
    fn bind_session(&self, client_id: &str) {
        let shared = self.state.session_for(client_id);
        let mut slot = self.session.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if Arc::ptr_eq(&slot, &shared) {
            return;
        }
        let previous = std::mem::replace(&mut *slot, Arc::clone(&shared));
        drop(slot);
        // Only fold a session this connection had entirely to itself. Anything
        // else is another connection's state and must not be merged in.
        if let Ok(previous) = Arc::try_unwrap(previous) {
            let previous = previous.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
            shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .absorb(previous);
        }
    }

    /// The tools this connection must drive amp through, in order.
    fn scripted_tools(&self) -> Vec<AmpScenarioTool> {
        if let Some(turn) = self.with_session(|session| session.selected_turn.clone()) {
            return turn.tools;
        }
        self.state.scenario_tools.as_ref().clone()
    }

    /// The assistant text this connection's turn ends with.
    fn scripted_text(&self) -> String {
        self.with_session(|session| session.selected_turn.as_ref().map(|turn| turn.text.clone()))
            .filter(|text| !text.trim().is_empty())
            .unwrap_or_else(|| "Done.".to_string())
    }

    /// Whether this connection has a scripted turn at all.
    fn has_script(&self) -> bool {
        self.with_session(|session| session.selected_turn.is_some())
            || !self.state.scenario_tools.is_empty()
    }

    /// The stable assistant messageId for this turn (created on first use).
    ///
    /// Returns an owned `String` rather than a borrow because the id belongs to
    /// the SESSION, which outlives this connection: a turn re-driven after a
    /// reconnect must reuse the id amp already registered in
    /// `currentTurnAssistantIds`, or the closing `message_added` is rejected.
    fn turn_message_id(&self) -> String {
        self.with_session(|session| {
            session
                .turn_msg_id
                .get_or_insert_with(|| format!("M-{}", amp_alnum_22()))
                .clone()
        })
    }

    /// Send a server→client EVENT as a JSON-RPC *notification*.
    ///
    /// amp's inbound parser (`onRawMessage`) routes frames three ways:
    ///   * `cc$`: no `method` field  -> treated as a JSON-RPC *response*
    ///     (`handleJSONRPCResponse` looks up `H.id`; a raw `{type}` event has
    ///     no id -> SILENTLY DROPPED).
    ///   * `Sc$`: `method` present && no `id` -> JSON-RPC *notification*;
    ///     validated as `Nl.safeParse({type: method, ...params})` and delivered
    ///     to `handleServerMessage` (this is the path we need).
    ///   * `BS$`: bare `{type}` arrays (fallback).
    ///
    /// A raw `{type:"tool_approval_queue",...}` object hits `cc$` first and is
    /// dropped, so events MUST be sent as notifications.
    fn send(&self, v: Value) {
        let notif = match &v {
            Value::Object(map) if map.contains_key("type") => {
                let mut params = map.clone();
                let ty = params.remove("type").unwrap();
                json!({
                    "jsonrpc": "2.0",
                    "method": ty,
                    "params": Value::Object(params),
                })
            }
            // already a JSON-RPC response (rpc_ok) or other -> passthrough.
            _ => v,
        };
        tracing::trace!(thread_id = %self.thread_id, "s2c frame");
        logframe(&self.state, "s2c", "json", &notif);
        let _ = self.tx.send(Message::Text(notif.to_string().into()));
    }

    pub fn on_client_message(&self, v: &Value) {
        let ty = v
            .get("type")
            .and_then(|t| t.as_str())
            .or_else(|| v.get("method").and_then(|m| m.as_str()))
            .unwrap_or("");
        // If it's a JSON-RPC request (has id + method), we may need to answer.
        let rpc_id = v.get("id").cloned();

        match ty {
            "executor_connect" => {
                // amp's executor clientId (echo it so identity.role becomes "executor")
                let client_id = v
                    .get("params")
                    .and_then(|p| p.get("clientId"))
                    .and_then(|s| s.as_str())
                    .unwrap_or("poc-exec")
                    .to_string();
                // Adopt this executor's session BEFORE anything else on this
                // connection touches turn state. amp re-handshakes with the
                // same `clientId` and an incremented `handshakeSeq`, and the
                // halves of a turn's preconditions can land on either side of
                // that boundary — see [`AmpSession`].
                self.bind_session(&client_id);
                // The RESPONSE to executor_connect IS the executor_connected
                // payload — amp reads C.guidanceInventory / C.resumeBootstrap off
                // the RPC result and resolves identity.role from it. Sending it as
                // a separate event leaves role=null and the TUI stuck "Connecting".
                let connected = json!({
                    "type": "executor_connected",
                    "executorId": client_id,
                    "registeredToolCount": 0,
                    "guidanceInventory": [],
                    // Answering `false` makes amp run the FULL bootstrap on
                    // every handshake, including the re-handshakes its own ping
                    // watchdog causes (see the `_amp` override in
                    // `.config/nextest.toml` for the measurement). amp computes
                    //   k = allowResumeBootstrap === true && resumeBootstrap === true
                    // and skips buildEnvironmentSnapshot + sendGuidanceSnapshot +
                    // sendSkillSnapshot when `k`, passing
                    // `allowResumeBootstrap: hasCompletedBootstrap` — true on the
                    // second handshake. Answering `true` once this `clientId` has
                    // completed a bootstrap on this session would therefore delete
                    // the duplicated block (~64s in the one timestamped e2e
                    // capture). It would NOT remove the stall that trips the
                    // watchdog in the first place, which is inside amp's own
                    // guidance-snapshot filesystem scan.
                    //
                    // Left at `false` until someone can produce the e2e
                    // before/after the change deserves: this host's run-to-run
                    // spread on the quantity being optimised is larger than the
                    // effect, so a measurement taken here would not be one.
                    "resumeBootstrap": false,
                    "rejectedTools": []
                });
                if let Some(id) = &rpc_id {
                    self.rpc_ok(id, connected.clone());
                }
                // Also emit it as a broadcast event (observers rely on this).
                self.send(connected);
                // Minimal thread state so the TUI leaves "Connecting" and accepts input.
                self.send(json!({"type":"thread_settings","settings":{}}));
                self.send(json!({"type":"queued_messages","messages":[]}));
                self.send(json!({"type":"agent_state","state":"idle"}));
            }
            "client_tool_approval_response" | "executor_tool_approval_response" => {
                let accepted = v
                    .get("params")
                    .and_then(|p| p.get("accepted"))
                    .or_else(|| v.get("accepted"))
                    .and_then(|a| a.as_bool())
                    .unwrap_or(false);
                let tool_call_id = v
                    .get("params")
                    .and_then(|p| p.get("toolCallId"))
                    .or_else(|| v.get("toolCallId"))
                    .and_then(|s| s.as_str())
                    .unwrap_or("tc-1")
                    .to_string();
                tracing::info!(accepted, %tool_call_id, "approval response");
                if let Some(id) = &rpc_id {
                    self.rpc_ok(id, json!({}));
                }
                if accepted {
                    self.run_tool_and_finish(&tool_call_id);
                } else {
                    self.send(json!({"type":"cancelled","reason":"rejected"}));
                }
            }
            "client_append_user_msg" => {
                if let Some(id) = &rpc_id {
                    self.rpc_ok(id, json!({}));
                }
                // Role-driven scenario: choose the turn from the PROMPT amp
                // just sent, the same way an LLM-dialect agent's request is
                // matched to a role by its text.
                if !self.state.scenario_roles.is_empty() {
                    let prompt = collect_user_text(v);
                    // A user message arriving while this SESSION still has an
                    // unfinished turn is amp replaying the message it already
                    // sent — its transport re-delivers client-originated thread
                    // messages across a reconnect. Taking a turn again would
                    // advance the role's cursor and answer the replay with the
                    // NEXT turn, or with "SCENARIO EXHAUSTED" once the role ran
                    // out. Keep the script, re-arm the precondition, and let
                    // `maybe_begin_scenario_turn` decide whether this
                    // connection still owes amp a lease.
                    if self.with_session(|session| {
                        let replay = session.selected_turn.is_some() && !session.turn_finished;
                        session.user_msg_pending = true;
                        replay
                    }) {
                        tracing::info!(
                            "amp: user message re-delivered for a turn already in flight; \
                             keeping this session's script"
                        );
                        self.maybe_begin_scenario_turn();
                        return;
                    }
                    // Mirror it into the host's request log BEFORE answering, so
                    // a turn that then fails to match still leaves the prompt
                    // that failed to match in the evidence.
                    if let Some(hook) = &self.state.prompt_hook {
                        hook(&prompt);
                    }
                    let turn = match self.state.take_turn_for(&prompt) {
                        Some((turn, captures)) => {
                            let turn = self.state.resolve_turn(turn, &prompt, &captures);
                            tracing::info!(
                                tools = turn.tools.len(),
                                text_len = turn.text.len(),
                                "amp: matched a scenario role for this prompt"
                            );
                            turn
                        }
                        None => {
                            // Say so rather than answering anyway. An amp run
                            // that got a plausible-looking "Done." for a prompt
                            // no role claims is a test that passed against
                            // nothing, and the prompt is the only clue to which
                            // role drifted.
                            tracing::warn!(
                                prompt_prefix = %prompt.chars().take(200).collect::<String>(),
                                "amp: no scenario role answers this prompt (or its turns are exhausted)"
                            );
                            AmpScenarioTurn {
                                tools: Vec::new(),
                                text: "SCENARIO EXHAUSTED: no amp role answers this prompt."
                                    .to_string(),
                            }
                        }
                    };
                    self.with_session(|session| session.begin_new_turn(turn));
                    self.maybe_begin_scenario_turn();
                    return;
                }
                if self.state.scenario_tools.is_empty() {
                    // Fallback (standalone POC): emit the marker lease immediately
                    // — the interactive approval flow does not depend on the
                    // executor tool-registration bootstrap.
                    if !self
                        .with_session(|session| std::mem::replace(&mut session.turn_started, true))
                    {
                        self.begin_turn_fallback_marker();
                    }
                } else {
                    // Scenario mode: defer until amp's tools are registered so the
                    // archive mirror runs before the (fast) turn ends amp.
                    self.with_session(|session| session.user_msg_pending = true);
                    self.maybe_begin_scenario_turn();
                }
            }
            "executor_tools_register" => {
                if let Some(id) = &rpc_id {
                    self.rpc_ok(id, json!({}));
                }
                // Hand amp's real executor tool schema to the host ONCE (via the
                // tools-register hook) so the host's single request-capture
                // mechanism canonicalizes it into
                // agent-requests/amp/<version>/tools.json. amp declares its tools
                // client-side (server-side inference means amp never sends an
                // OpenAI/Anthropic `tools` request the proxy could log), so this
                // frame is the only place amp's tool schema appears.
                self.record_registered_tools(v);
                self.with_session(|session| session.tools_seen = true);
                self.maybe_begin_scenario_turn();
            }
            "executor_tools_bootstrap_complete" => {
                if let Some(id) = &rpc_id {
                    self.rpc_ok(id, json!({}));
                }
                // Secondary trigger: the executor is fully ready even if the
                // tools_register frame carried no tools.
                self.with_session(|session| session.tools_seen = true);
                self.maybe_begin_scenario_turn();
            }
            "executor_tool_result" => {
                if let Some(id) = &rpc_id {
                    self.rpc_ok(id, json!({}));
                }
                // Scenario mode: advance to the next scripted tool, or finish the
                // turn so amp (in --execute mode) completes and exits.
                //
                // Asked of THIS CONNECTION's script, not of the flat
                // `scenario_tools` list. A scenario with ROLES leaves that list
                // empty — its tools live on the role's turn — so the flat-list
                // test was false for every role-driven run, the turn was never
                // finished, and amp sat pinging the thread until the case timed
                // out at 300s. Only a turn that actually ran a tool reaches
                // here, which is why it was exactly the editing modes that hung
                // while every ask mode passed.
                if self.has_script() {
                    self.advance_scenario_after_result();
                }
            }
            _ => {
                // Generic ack for any request so amp doesn't stall.
                if let Some(id) = &rpc_id {
                    self.rpc_ok(id, json!({}));
                }
            }
        }
    }

    fn rpc_ok(&self, id: &Value, result: Value) {
        // amp validates responses against a JSON-RPC schema: the `jsonrpc:"2.0"`
        // field is REQUIRED, else the frame is dropped ("Failed to decode
        // received server message") and the executor bootstrap stalls.
        self.send(json!({"jsonrpc": "2.0", "id": id, "result": result}));
    }

    /// Start the scripted turn once BOTH the user message and amp's tool
    /// registration have arrived (idempotent via `turn_started`). Serving the
    /// first tool as an amp `tool_lease` drives amp's real executor to RUN it
    /// (create_file/edit_file/Bash/…); each served tool is broadcast via the
    /// tool-event hook so the proxy → AHR bridge records amp's tool activity.
    fn maybe_begin_scenario_turn(&self) {
        if !self.has_script() {
            return;
        }
        // Decide under ONE lock what this connection owes amp, so two bootstrap
        // frames racing on the same session cannot both claim the turn.
        enum Action {
            /// Preconditions unmet, or the turn already belongs to this
            /// connection and is running.
            Nothing,
            /// Start the turn at tool 0.
            Begin,
            /// The executor reconnected mid-turn: the lease we wrote went to a
            /// socket that no longer exists, so re-drive it here.
            Redrive(usize),
        }
        let action = self.with_session(|session| {
            if !session.user_msg_pending || !session.tools_seen || session.turn_finished {
                return Action::Nothing;
            }
            if !session.turn_started {
                session.turn_started = true;
                session.driving_connection = self.connection_id;
                return Action::Begin;
            }
            // Already driving on THIS socket (amp repeats
            // `executor_tools_register` within one connection) — nothing to do.
            if session.driving_connection == self.connection_id {
                return Action::Nothing;
            }
            // A different socket started this turn. Only a lease that is still
            // unanswered needs re-sending; a turn caught between tools will be
            // advanced by the result that is already on its way.
            if !session.lease_outstanding {
                return Action::Nothing;
            }
            session.driving_connection = self.connection_id;
            Action::Redrive(session.served)
        });
        let index = match action {
            Action::Nothing => return,
            Action::Begin => 0,
            Action::Redrive(index) => {
                tracing::info!(
                    index,
                    connection = self.connection_id,
                    "amp executor reconnected mid-turn; re-serving its outstanding tool lease"
                );
                index
            }
        };
        // Announce a BUSY assistant turn carrying the stable turn messageId: amp
        // adds it to `currentTurnAssistantIds` (state ∈
        // {working,streaming,tool_use,running_tools}) so the closing
        // `message_added` is accepted. Then serve the scripted tool.
        //
        // Re-sent on a re-drive as well: the reconnect handshake put this
        // connection back at `agent_state: idle`, and amp's post-reconnect
        // state no longer carries the id either.
        self.send(json!({
            "type": "agent_state",
            "state": "streaming",
            "messageId": self.turn_message_id()
        }));
        self.serve_scenario_tool(index);
    }

    /// Serve scenario tool `index` to amp as a `tool_lease` and fire the
    /// broadcast hook. amp requires a `TU-<22 alnum>` lease id (Zod-validated;
    /// wrong shapes are silently dropped); the scenario's own `toolCallId` is
    /// carried only in the broadcast for AHR correlation. The lease shares the
    /// turn's assistant `messageId`.
    fn serve_scenario_tool(&self, index: usize) {
        let tools = self.scripted_tools();
        let Some(tool) = tools.get(index) else {
            self.finish_turn();
            return;
        };
        self.with_session(|session| {
            session.served = index;
            // amp now owes us a result for this lease. A reconnect before it
            // arrives is what `maybe_begin_scenario_turn` re-drives.
            session.lease_outstanding = true;
            session.driving_connection = self.connection_id;
        });

        // Fire the broadcast hook (proxy → AHR tool-event bridge) as the tool is
        // served, mirroring cursor's broadcast_cursor_expected_event.
        if let Some(hook) = &self.state.tool_event_hook {
            hook(index, tool);
        }

        let tool_call_id = format!("TU-{}", amp_alnum_22());
        tracing::info!(
            index,
            tool = %tool.tool_name,
            "serving scenario tool_lease to amp"
        );
        self.send(json!({
            "type": "tool_lease",
            "toolCallId": tool_call_id,
            "toolName": tool.tool_name,
            "args": tool.args,
            "messageId": self.turn_message_id()
        }));
    }

    /// On an `executor_tool_result`, advance to the next scripted tool or, when
    /// the scenario is exhausted, finish the turn so amp exits (`--execute`).
    fn advance_scenario_after_result(&self) {
        let Some(next) = self.with_session(|session| {
            if session.turn_finished {
                return None;
            }
            // The lease is answered; only a lease still in flight is re-driven
            // after a reconnect.
            session.lease_outstanding = false;
            // Whichever connection delivered the result now drives the turn, so
            // the next lease goes to a socket amp is actually listening on.
            session.driving_connection = self.connection_id;
            Some(session.served + 1)
        }) else {
            return;
        };
        if next < self.scripted_tools().len() {
            self.serve_scenario_tool(next);
        } else {
            self.finish_turn();
        }
    }

    /// Complete the assistant turn so amp's `--execute` run terminates instead
    /// of hanging. amp exits when `yXT` is satisfied — `inputDone` (stdin closed)
    /// && `assistantDone` && `idleSinceLastSend` && `agentIdle` — where
    /// `assistantDone` is set by a `message_added` whose assistant message has
    /// `state.type==="complete"`, NO `tool_use` content (→ computed
    /// `stop_reason==="end_turn"`), and a `messageId` already in
    /// `currentTurnAssistantIds`; `agentIdle` is set by a following non-busy
    /// `agent_state`. All shapes reconstructed first-hand from the amp binary.
    fn finish_turn(&self) {
        if self.with_session(|session| {
            session.lease_outstanding = false;
            std::mem::replace(&mut session.turn_finished, true)
        }) {
            return;
        }
        self.send(json!({
            "type": "message_added",
            "seq": 2,
            "message": {
                "threadId": self.thread_id,
                "messageId": self.turn_message_id(),
                "role": "assistant",
                // The SCENARIO's text, not a fixed string: this is the answer a
                // caller reads back, and amp has no other channel for it.
                "content": [{"type": "text", "text": self.scripted_text()}],
                "state": {"type": "complete", "stopReason": null}
            }
        }));
        self.send(json!({"type": "agent_state", "state": "idle"}));
    }

    /// Fire the [`ToolsRegisterHook`] once with amp's `executor_tools_register`
    /// tool array so the host records amp's real tools through its single
    /// request-capture mechanism (`RequestRecorder`), which canonicalizes them
    /// into `agent-requests/amp/<ver>/tools.json`. amp does no writing itself —
    /// the host owns the one consolidated sink.
    fn record_registered_tools(&self, frame: &Value) {
        let Some(hook) = self.state.tools_register_hook.as_ref() else {
            return;
        };
        if self.state.tools_logged.swap(true, Ordering::SeqCst) {
            return;
        }
        // The tools live under `params.tools` (JSON-RPC notification) or `tools`.
        let tools = frame.pointer("/params/tools").or_else(|| frame.get("tools")).cloned();
        let Some(tools) = tools.filter(|t| t.as_array().is_some_and(|a| !a.is_empty())) else {
            self.state.tools_logged.store(false, Ordering::SeqCst);
            return;
        };
        hook(&tools);
    }

    fn begin_turn_fallback_marker(&self) {
        // Mock-LLM turn: drive amp's LOCAL executor to RUN a tool via a
        // `tool_lease` event. This is the real path to the native "Approval
        // Required" dialog:
        //   server `tool_lease` -> dispatchExecutorCallbacks -> handleToolLease
        //   -> invokeTool -> plugin `tool.call` hook (`B$L`) -> permission
        //   resolves to "ask" (default for shell) -> `ui.select({title:
        //   "Approval Required", options:["Allow Once", ...]})`.
        // On "Allow Once" AMP ITSELF executes the Bash command (the `touch`),
        // so the marker landing is proof amp ran the tool — not us.
        //
        // NOTE: the OLD approach (`tool_approval_queue` + YlH approval object)
        // targets the OBSERVER's read-only pending-approvals view, NOT the
        // native executor dialog; it never renders the modal.
        //
        // `tool_lease` schema (U1$): type, toolCallId(Ft="TU-"+22 alnum),
        // toolName(string), args(unknown), messageId(zD="M-"+22 alnum),
        // parentToolCallId?(Ft). Wrong shapes fail Zod -> frame silently dropped.
        let tool_call_id = "TU-pocMarker0000000000abc";
        let message_id = "M-pocMarker0000000000abc";
        let marker = self
            .state
            .config
            .marker
            .clone()
            .unwrap_or_else(|| PathBuf::from("/tmp/amp-poc-marker"));
        let cmd = format!("touch {}", marker.display());

        self.send(json!({
            "type": "tool_lease",
            "toolCallId": tool_call_id,
            "toolName": "Bash",
            "args": { "cmd": cmd },
            "messageId": message_id
        }));
    }

    fn run_tool_and_finish(&self, tool_call_id: &str) {
        // "Run" the tool: actually touch the marker so the effect is verifiable.
        // NOTE: on the real approval path amp ITSELF runs the gated Bash tool
        // (the marker lands as a side effect of amp's own execution) and then
        // sends `executor_tool_result{status:"done"}`. This server-side touch is
        // only a belt-and-suspenders fallback for driver-injected approvals.
        if let Some(marker) = &self.state.config.marker {
            if let Ok(mut f) = std::fs::File::create(marker) {
                let _ = writeln!(f, "approved");
            }
            tracing::info!(marker = %marker.display(), "touched marker (fallback)");
        }
        // Report result + a final assistant message so amp shows progress.
        self.send(json!({
            "type": "executor_tool_result",
            "toolCallId": tool_call_id,
            "run": {"status":"success","output":"ok"}
        }));
        self.send(json!({
            "type":"message_added",
            "seq": 2,
            "message": {
                "role":"assistant",
                "content":[{"type":"text","text":"Done. Marker created."}]
            }
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct SharedLog(Arc<Mutex<Vec<u8>>>);

    struct SharedLogGuard(SharedLog);

    impl std::io::Write for SharedLogGuard {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.0.lock().expect("log mutex poisoned").extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for SharedLog {
        type Writer = SharedLogGuard;

        fn make_writer(&'a self) -> Self::Writer {
            SharedLogGuard(self.clone())
        }
    }

    #[test]
    fn credential_request_log_redacts_request_body() {
        let secret = "amp-secret-access-token-do-not-log";
        let body = format!(r#"{{"accessToken":"{secret}"}}"#);
        let captured = SharedLog::default();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_writer(captured.clone())
            .finish();

        tracing::subscriber::with_default(subscriber, || {
            log_user_actor_credentials_request(body.len());
        });

        let rendered = String::from_utf8(captured.0.lock().expect("log mutex poisoned").clone())
            .expect("tracing output is UTF-8");
        let log_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/amp-poc-backend");
        std::fs::create_dir_all(&log_dir).expect("create credential-redaction test log directory");
        let log_path = log_dir.join(format!(
            "credential-request-redaction-{}.log",
            uuid::Uuid::new_v4()
        ));
        let mut log = std::fs::File::create(&log_path).expect("create credential-redaction log");
        log.write_all(rendered.as_bytes()).expect("write credential-redaction log");

        assert!(
            rendered.contains(&format!("body_bytes={}", body.len())),
            "safe request-size metadata should remain available; log={}",
            log_path.display()
        );
        assert!(
            !rendered.contains(secret) && !rendered.contains("accessToken"),
            "credential-bearing request body leaked into tracing output; log={}",
            log_path.display()
        );
    }

    fn tool(path: &str) -> AmpScenarioTool {
        AmpScenarioTool {
            tool_name: "create_file".to_string(),
            tool_call_id: "TU-test".to_string(),
            args: json!({ "path": path, "content": "x" }),
        }
    }

    fn path_of(tool: &AmpScenarioTool) -> String {
        tool.args.get("path").and_then(Value::as_str).unwrap_or_default().to_string()
    }

    /// A path the PROMPT supplied is already absolute, and must be handed to amp
    /// exactly as it is.
    ///
    /// Several loop phases tell the agent to write its report at a per-round
    /// path inside the run's temporary workspace, so the scenario names it with
    /// a `${prompt_between:…}` capture. Before that capture is resolved the path
    /// is the literal placeholder text, which every "is this relative?" test
    /// says is relative — so joining it under the workspace at build time
    /// produced `<workspace>\C:\Users\…\review-1.json` once the absolute value
    /// was substituted in, and amp answered `ENOENT: … mkdir`. The phase then
    /// read a report file that was never written.
    #[test]
    fn a_resolved_capture_that_is_absolute_is_not_nested_under_the_workspace() {
        let workspace = std::path::Path::new(if cfg!(windows) {
            r"C:\runs\workspace"
        } else {
            "/runs/workspace"
        });
        let absolute = if cfg!(windows) {
            r"C:\runs\workspace\.ah\implement\M0\iteration-1\review-1.json"
        } else {
            "/runs/workspace/.ah/implement/M0/iteration-1/review-1.json"
        };

        let mut tool = tool(absolute);
        absolutize_tool_path(&mut tool.args, Some(workspace));
        assert_eq!(
            path_of(&tool),
            absolute,
            "an absolute path must be handed to amp unchanged"
        );
    }

    /// …and a workspace-RELATIVE path still becomes absolute, because amp
    /// rejects a relative one outright.
    #[test]
    fn a_relative_path_is_resolved_against_the_workspace() {
        let workspace = std::path::Path::new(if cfg!(windows) {
            r"C:\runs\workspace"
        } else {
            "/runs/workspace"
        });
        let mut tool = tool("specs/demo/Architecture.md");
        absolutize_tool_path(&mut tool.args, Some(workspace));
        let resolved = path_of(&tool);
        assert!(
            std::path::Path::new(&resolved).is_absolute(),
            "amp rejects a relative path; got {resolved}"
        );
        assert!(
            resolved.replace('\\', "/").ends_with("workspace/specs/demo/Architecture.md"),
            "the relative path must land inside the workspace; got {resolved}"
        );
    }

    /// A turn whose tools came from a ROLE is a script, so a tool result must
    /// advance it.
    ///
    /// `scenario_tools` is the FLAT, role-less list, and a scenario with roles
    /// leaves it empty — its tools hang off the role's turn. Testing the flat
    /// list to decide whether a tool result should advance the turn was
    /// therefore false for every role-driven run: the turn was never finished,
    /// and amp sat pinging the thread until the case timed out. Only a turn that
    /// ran a tool reaches that decision, which is why exactly the editing modes
    /// hung while every ask mode passed.
    #[test]
    fn a_role_driven_turn_counts_as_a_script_even_with_an_empty_flat_tool_list() {
        let role = AmpScenarioRole {
            name: "implement".to_string(),
            prompt_contains: vec!["Implement milestone".to_string()],
            prompt_excludes: Vec::new(),
            turns: vec![AmpScenarioTurn {
                tools: vec![tool("report.json")],
                text: "Implemented.".to_string(),
            }],
        };
        let state = AmpState::new(AmpProtoConfig {
            scenario_roles: vec![role],
            ..Default::default()
        });
        assert!(
            state.scenario_tools.is_empty(),
            "a role-driven scenario leaves the flat tool list empty — that is the premise"
        );

        let (tx, _rx) = mpsc::unbounded_channel();
        let driver = Driver::new(state.clone(), tx, state.thread_id().to_string());
        driver.with_session(|session| {
            session.selected_turn = state
                .take_turn_for("Implement milestone M0 from the plan")
                .map(|(turn, _captures)| turn);
        });

        assert!(
            driver.has_script(),
            "a connection playing a role's turn is running a script, and a tool result must \
             advance it — otherwise the turn is never finished and amp never exits"
        );
        assert_eq!(
            driver.scripted_tools().len(),
            1,
            "the role's own tool is the one this connection drives"
        );
    }

    /// The scenario every reconnect test below drives: one role, one turn, one
    /// tool.
    fn implement_role_state() -> AmpState {
        AmpState::new(AmpProtoConfig {
            scenario_roles: vec![AmpScenarioRole {
                name: "implement".to_string(),
                prompt_contains: vec!["Implement milestone".to_string()],
                prompt_excludes: Vec::new(),
                turns: vec![AmpScenarioTurn {
                    tools: vec![tool("report.json")],
                    text: "Implemented.".to_string(),
                }],
            }],
            ..Default::default()
        })
    }

    /// A gateway connection under test, with the frames it wrote.
    struct Connection {
        driver: Driver,
        rx: mpsc::UnboundedReceiver<Message>,
    }

    impl Connection {
        fn open(state: &AmpState) -> Self {
            let (tx, rx) = mpsc::unbounded_channel();
            Self {
                driver: Driver::new(state.clone(), tx, state.thread_id().to_string()),
                rx,
            }
        }

        /// amp's executor handshake, verbatim in the fields this server reads.
        fn executor_connect(&self, client_id: &str, handshake_seq: u64) {
            self.driver.on_client_message(&json!({
                "method": "executor_connect",
                "params": {"clientId": client_id, "handshakeSeq": handshake_seq}
            }));
        }

        fn append_user_msg(&self, text: &str) {
            self.driver.on_client_message(&json!({
                "method": "client_append_user_msg",
                "params": {"message": {"role": "user", "content": [{"type": "text", "text": text}]}}
            }));
        }

        fn tools_register(&self) {
            self.driver.on_client_message(&json!({
                "method": "executor_tools_register",
                "params": {"tools": [{"name": "create_file", "description": "d"}]}
            }));
        }

        fn tool_result(&self) {
            self.driver.on_client_message(&json!({
                "method": "executor_tool_result",
                "params": {"toolCallId": "TU-whatever", "run": {"status": "success"}}
            }));
        }

        /// Every server→client frame of `frame_type` this connection was sent.
        fn frames(&mut self, frame_type: &str) -> Vec<Value> {
            let mut out = Vec::new();
            while let Ok(message) = self.rx.try_recv() {
                let Message::Text(text) = message else {
                    continue;
                };
                let Ok(frame) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                if frame.get("method").and_then(Value::as_str) == Some(frame_type) {
                    out.push(frame);
                }
            }
            out
        }
    }

    /// The captured hang, replayed: amp's executor RE-HANDSHAKES mid-run, and
    /// the two halves of a turn's preconditions arrive on opposite sides of it.
    ///
    /// Frame-for-frame from the wire trace of a real `loop_mode_implement_rigid_amp`
    /// run (`AMP_POC_FRAMELOG`), which showed, in order:
    ///
    ///   1. `executor_connect  clientId=amp-x-c706e47d-…  handshakeSeq=1`
    ///   2. `client_append_user_msg`                         ← socket #1
    ///   3. `executor_connect  clientId=amp-x-c706e47d-…  handshakeSeq=2`
    ///   4. `executor_tools_register` / `..._bootstrap_complete`  ← socket #2
    ///   5. `ping` … `ping` … (61 of them, then the 480s budget expired)
    ///
    /// With the turn state on the connection, socket #1 held `user_msg_pending`
    /// and socket #2 held `tools_seen`, `maybe_begin_scenario_turn` never saw
    /// both, and NO `tool_lease` was ever written. amp has no client-side turn
    /// timeout, so the run could only end by being killed.
    #[test]
    fn a_turn_survives_the_executor_re_handshake_that_splits_its_preconditions() {
        let state = implement_role_state();
        const CLIENT: &str = "amp-x-c706e47d-432c-42ea-ab2c-3b1bd6b524a0";

        let first = Connection::open(&state);
        first.executor_connect(CLIENT, 1);
        first.append_user_msg("Implement milestone M0 from the plan");

        let mut second = Connection::open(&state);
        second.executor_connect(CLIENT, 2);
        second.tools_register();

        let leases = second.frames("tool_lease");
        assert_eq!(
            leases.len(),
            1,
            "the reconnected executor must be handed the turn's tool; without it amp waits \
             forever and the case dies on its timeout"
        );
        assert_eq!(
            leases[0].pointer("/params/toolName").and_then(Value::as_str),
            Some("create_file"),
            "the lease must carry the ROLE's scripted tool, not a placeholder: {leases:?}"
        );

        // …and the turn then completes on that same connection, which is what
        // lets `amp --execute` exit.
        second.tool_result();
        assert_eq!(
            second.frames("message_added").len(),
            1,
            "the turn must be closed with the assistant message amp's completion check reads"
        );
    }

    /// A SECOND `amp` process against the same server gets its own turn.
    ///
    /// This is the failure mode of the abandoned fix that keyed turn state on
    /// the THREAD id: this server mints one thread id per process, so
    /// "per-thread" was really per-server, and the second phase of a loop was
    /// refused because the first had already set `turn_started`. `clientId` is
    /// per `amp` process, which is the granularity the state actually has.
    #[test]
    fn a_second_amp_process_is_not_refused_by_the_first_ones_finished_turn() {
        let state = implement_role_state();

        let mut first = Connection::open(&state);
        first.executor_connect("amp-x-session-one", 1);
        first.append_user_msg("Implement milestone M0 from the plan");
        first.tools_register();
        assert_eq!(
            first.frames("tool_lease").len(),
            1,
            "the first session must run its turn"
        );
        first.tool_result();

        let mut second = Connection::open(&state);
        second.executor_connect("amp-x-session-two", 1);
        second.append_user_msg("Implement milestone M0 from the plan");
        second.tools_register();
        // The role has ONE turn, so this prompt is legitimately exhausted — but
        // the session must still be driven to completion rather than stranded,
        // which is the difference between "the loop reports a scenario gap" and
        // "the loop hangs".
        assert_eq!(
            second.frames("message_added").len(),
            1,
            "a second amp process must get its own turn state, not the first session's"
        );
    }

    /// A lease that was in flight when the socket died is re-served, ONCE, on
    /// the connection that replaced it.
    #[test]
    fn an_outstanding_lease_is_re_served_on_the_replacement_connection() {
        let state = implement_role_state();
        const CLIENT: &str = "amp-x-mid-turn";

        let mut first = Connection::open(&state);
        first.executor_connect(CLIENT, 1);
        first.append_user_msg("Implement milestone M0 from the plan");
        first.tools_register();
        assert_eq!(
            first.frames("tool_lease").len(),
            1,
            "the turn starts on the first socket"
        );

        // The socket dies with the lease unanswered; amp re-handshakes.
        let mut second = Connection::open(&state);
        second.executor_connect(CLIENT, 2);
        second.tools_register();
        assert_eq!(
            second.frames("tool_lease").len(),
            1,
            "an unanswered lease must be re-served to the executor that can still run it"
        );
        // amp repeats `executor_tools_register` within one connection; that must
        // not duplicate the lease.
        second.tools_register();
        assert!(
            second.frames("tool_lease").is_empty(),
            "a repeated bootstrap frame on the SAME connection must not re-serve the lease"
        );
    }

    /// A user message re-delivered across a reconnect must not consume the
    /// role's NEXT turn.
    ///
    /// amp's transport re-sends client-originated thread messages after a
    /// reconnect. Because `take_turn_for` advances a role cursor, answering the
    /// replay as if it were new would hand it turn #2 — and, once the role ran
    /// out, `SCENARIO EXHAUSTED` for a prompt the scenario answers perfectly
    /// well.
    #[test]
    fn a_re_delivered_user_message_does_not_consume_the_roles_next_turn() {
        let state = AmpState::new(AmpProtoConfig {
            scenario_roles: vec![AmpScenarioRole {
                name: "implement".to_string(),
                prompt_contains: vec!["Implement milestone".to_string()],
                prompt_excludes: Vec::new(),
                turns: vec![
                    AmpScenarioTurn {
                        tools: vec![tool("first.json")],
                        text: "First.".to_string(),
                    },
                    AmpScenarioTurn {
                        tools: vec![tool("second.json")],
                        text: "Second.".to_string(),
                    },
                ],
            }],
            ..Default::default()
        });
        const CLIENT: &str = "amp-x-replay";
        const PROMPT: &str = "Implement milestone M0 from the plan";

        let first = Connection::open(&state);
        first.executor_connect(CLIENT, 1);
        first.append_user_msg(PROMPT);

        let mut second = Connection::open(&state);
        second.executor_connect(CLIENT, 2);
        second.append_user_msg(PROMPT);
        second.tools_register();

        let leases = second.frames("tool_lease");
        assert_eq!(
            leases.len(),
            1,
            "the replay must still produce exactly one lease"
        );
        assert_eq!(
            leases[0].pointer("/params/args/path").and_then(Value::as_str),
            Some("first.json"),
            "the replay must replay the FIRST turn, not advance the role's cursor: {leases:?}"
        );
    }

    /// ONE role definition answers a dynamic sibling SET, and each sibling walks
    /// its own cursor.
    ///
    /// amp is the one agent whose role routing is not the scenario player's — it
    /// runs its inference server-side and never sends an LLM request — so
    /// without this it would be the single agent that could not run a fan-out
    /// scenario. The `${match:…}` LANGUAGE still has one definition: the host
    /// supplies it through [`PromptMatcher`], and this test stands in for the
    /// host with the same all-of-plus-capture semantics.
    #[test]
    fn one_role_definition_gives_each_matched_sibling_its_own_cursor() {
        let role = AmpScenarioRole {
            name: "explore".to_string(),
            prompt_contains: vec!["Your assigned direction: ${match:style}".to_string()],
            prompt_excludes: Vec::new(),
            turns: vec![
                AmpScenarioTurn {
                    tools: vec![tool("first.json")],
                    text: "Started ${match:style}.".to_string(),
                },
                AmpScenarioTurn {
                    tools: vec![tool("second.json")],
                    text: "Finished ${match:style}.".to_string(),
                },
            ],
        };
        let matcher: PromptMatcher = Arc::new(|literals: &[String], prompt: &str| {
            // The host's matcher, reduced to the one pattern this test uses.
            let literal = literals.first()?;
            let (prefix, _) = literal.split_once("${match:")?;
            let start = prompt.find(prefix)? + prefix.len();
            let value: String =
                prompt[start..].chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
            (!value.is_empty()).then(|| vec![("style".to_string(), value)])
        });
        let state = AmpState::new(AmpProtoConfig {
            scenario_roles: vec![role],
            ..Default::default()
        })
        .with_prompt_matcher(matcher);

        // Interleaved, because concurrent explorations arrive in no fixed order.
        let take = |style: &str| {
            state
                .take_turn_for(&format!(
                    "Your assigned direction: {style}
"
                ))
                .unwrap_or_else(|| panic!("{style} must be answered"))
        };
        let (minimal_first, minimal_captures) = take("Minimalist");
        let (brutal_first, brutal_captures) = take("Brutalist");
        let (minimal_second, _) = take("Minimalist");
        let (brutal_second, _) = take("Brutalist");

        assert_eq!(
            minimal_captures,
            vec![("style".to_string(), "Minimalist".to_string())]
        );
        assert_eq!(
            brutal_captures,
            vec![("style".to_string(), "Brutalist".to_string())]
        );
        assert_eq!(minimal_first.text, "Started ${match:style}.");
        assert_eq!(
            brutal_first.text, "Started ${match:style}.",
            "the second sibling must start at ITS OWN first turn, not at the first sibling's              exhausted position"
        );
        assert_eq!(minimal_second.text, "Finished ${match:style}.");
        assert_eq!(brutal_second.text, "Finished ${match:style}.");

        // Each instance's captures name the sibling its turn is answering for.
        assert_eq!(
            substitute_captures(&minimal_first.text, &minimal_captures).unwrap(),
            "Started Minimalist."
        );
        assert_eq!(
            substitute_captures(&brutal_first.text, &brutal_captures).unwrap(),
            "Started Brutalist."
        );
    }

    /// A capture the role never declared is an ERROR, not a literal written into
    /// a path amp would then create.
    #[test]
    fn an_undeclared_capture_fails_rather_than_being_written_out() {
        let captures = vec![("style".to_string(), "Minimalist".to_string())];
        let error = substitute_captures("previews/${match:direction}/logo.svg", &captures)
            .expect_err("an undeclared capture must not be substituted silently");
        assert!(error.contains("direction"), "{error}");
        assert_eq!(
            substitute_captures("previews/${match:style}/logo.svg", &captures).unwrap(),
            "previews/Minimalist/logo.svg"
        );
        // Text with no placeholder is left exactly alone.
        assert_eq!(
            substitute_captures("plain text", &captures).unwrap(),
            "plain text"
        );
    }
}
