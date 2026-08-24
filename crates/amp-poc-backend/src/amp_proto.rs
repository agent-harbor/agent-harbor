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
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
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
    tracing::info!(%body, "user_actor_credentials");
    Json(json!({
        "userId": "auth-bypass-user",
        "wsToken": "poc-ws-token",
        "poolName": "default",
        "threadId": state.thread_id.as_str(),
        "threadVersion": 1
    }))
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

/// Drives the amp thread-actor conversation state machine.
pub struct Driver {
    state: AmpState,
    tx: mpsc::UnboundedSender<Message>,
    thread_id: String,
    /// Index of the scenario tool currently leased to amp (see
    /// [`AmpState::scenario_tools`]); advanced on each `executor_tool_result`.
    served: AtomicUsize,
    /// Set once the scripted turn has been finished so a duplicate
    /// `executor_tool_result` (amp may emit bootstrap + real results) does not
    /// re-drive the turn.
    turn_finished: AtomicBool,
    /// Guards begin_turn so a single user message drives exactly one turn.
    turn_started: AtomicBool,
    /// Set once amp's `client_append_user_msg` has arrived.
    user_msg_pending: AtomicBool,
    /// Set once amp's executor has finished registering its tools
    /// (`executor_tools_register` / `executor_tools_bootstrap_complete`). The
    /// scripted turn is deferred until this is true so amp's real tool schema is
    /// mirrored to the archive request log BEFORE the (fast) turn completes and
    /// amp exits — otherwise `--execute` amp can exit before bootstrapping.
    tools_seen: AtomicBool,
    /// Stable assistant messageId for the current turn. amp registers this id in
    /// `currentTurnAssistantIds` when it sees a *busy* `agent_state` carrying it,
    /// and the final `message_added` MUST reuse it or amp's execute-mode
    /// completion check (`nXT`) rejects the frame and never exits. Reconstructed
    /// first-hand from the amp binary.
    turn_msg_id: std::sync::OnceLock<String>,
    /// The scenario turn this connection is playing, chosen from the user
    /// message by [`AmpState::take_turn_for`]. `None` on the flat-tool and
    /// standalone-POC paths, which have no roles.
    selected_turn: Mutex<Option<AmpScenarioTurn>>,
}

impl Driver {
    pub fn new(state: AmpState, tx: mpsc::UnboundedSender<Message>, thread_id: String) -> Self {
        Self {
            state,
            tx,
            thread_id,
            served: AtomicUsize::new(0),
            turn_finished: AtomicBool::new(false),
            turn_started: AtomicBool::new(false),
            user_msg_pending: AtomicBool::new(false),
            tools_seen: AtomicBool::new(false),
            turn_msg_id: std::sync::OnceLock::new(),
            selected_turn: Mutex::new(None),
        }
    }

    /// The tools this connection must drive amp through, in order.
    fn scripted_tools(&self) -> Vec<AmpScenarioTool> {
        if let Some(turn) = self.selected_turn.lock().ok().and_then(|t| t.clone()) {
            return turn.tools;
        }
        self.state.scenario_tools.as_ref().clone()
    }

    /// The assistant text this connection's turn ends with.
    fn scripted_text(&self) -> String {
        self.selected_turn
            .lock()
            .ok()
            .and_then(|turn| turn.as_ref().map(|turn| turn.text.clone()))
            .filter(|text| !text.trim().is_empty())
            .unwrap_or_else(|| "Done.".to_string())
    }

    /// Whether this connection has a scripted turn at all.
    fn has_script(&self) -> bool {
        self.selected_turn.lock().is_ok_and(|turn| turn.is_some())
            || !self.state.scenario_tools.is_empty()
    }

    /// The stable assistant messageId for this turn (created on first use).
    fn turn_message_id(&self) -> &str {
        self.turn_msg_id.get_or_init(|| format!("M-{}", amp_alnum_22()))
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
                // The RESPONSE to executor_connect IS the executor_connected
                // payload — amp reads C.guidanceInventory / C.resumeBootstrap off
                // the RPC result and resolves identity.role from it. Sending it as
                // a separate event leaves role=null and the TUI stuck "Connecting".
                let connected = json!({
                    "type": "executor_connected",
                    "executorId": client_id,
                    "registeredToolCount": 0,
                    "guidanceInventory": [],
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
                    // Mirror it into the host's request log BEFORE answering, so
                    // a turn that then fails to match still leaves the prompt
                    // that failed to match in the evidence.
                    if let Some(hook) = &self.state.prompt_hook {
                        hook(&prompt);
                    }
                    match self.state.take_turn_for(&prompt) {
                        Some(turn) => {
                            let (turn, captures) = turn;
                            let turn = self.state.resolve_turn(turn, &prompt, &captures);
                            tracing::info!(
                                tools = turn.tools.len(),
                                text_len = turn.text.len(),
                                "amp: matched a scenario role for this prompt"
                            );
                            if let Ok(mut slot) = self.selected_turn.lock() {
                                *slot = Some(turn);
                            }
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
                            if let Ok(mut slot) = self.selected_turn.lock() {
                                *slot = Some(AmpScenarioTurn {
                                    tools: Vec::new(),
                                    text: "SCENARIO EXHAUSTED: no amp role answers this prompt."
                                        .to_string(),
                                });
                            }
                        }
                    }
                    self.user_msg_pending.store(true, Ordering::SeqCst);
                    self.maybe_begin_scenario_turn();
                    return;
                }
                if self.state.scenario_tools.is_empty() {
                    // Fallback (standalone POC): emit the marker lease immediately
                    // — the interactive approval flow does not depend on the
                    // executor tool-registration bootstrap.
                    if !self.turn_started.swap(true, Ordering::SeqCst) {
                        self.begin_turn_fallback_marker();
                    }
                } else {
                    // Scenario mode: defer until amp's tools are registered so the
                    // archive mirror runs before the (fast) turn ends amp.
                    self.user_msg_pending.store(true, Ordering::SeqCst);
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
                self.tools_seen.store(true, Ordering::SeqCst);
                self.maybe_begin_scenario_turn();
            }
            "executor_tools_bootstrap_complete" => {
                if let Some(id) = &rpc_id {
                    self.rpc_ok(id, json!({}));
                }
                // Secondary trigger: the executor is fully ready even if the
                // tools_register frame carried no tools.
                self.tools_seen.store(true, Ordering::SeqCst);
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
        if !self.user_msg_pending.load(Ordering::SeqCst) || !self.tools_seen.load(Ordering::SeqCst)
        {
            return;
        }
        if self.turn_started.swap(true, Ordering::SeqCst) {
            return;
        }
        // Announce a BUSY assistant turn carrying the stable turn messageId: amp
        // adds it to `currentTurnAssistantIds` (state ∈
        // {working,streaming,tool_use,running_tools}) so the closing
        // `message_added` is accepted. Then serve the first scripted tool.
        self.send(json!({
            "type": "agent_state",
            "state": "streaming",
            "messageId": self.turn_message_id()
        }));
        self.serve_scenario_tool(0);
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
        self.served.store(index, Ordering::SeqCst);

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
        if self.turn_finished.load(Ordering::SeqCst) {
            return;
        }
        let next = self.served.load(Ordering::SeqCst) + 1;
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
        if self.turn_finished.swap(true, Ordering::SeqCst) {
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
        *driver.selected_turn.lock().unwrap() = state
            .take_turn_for("Implement milestone M0 from the plan")
            .map(|(turn, _captures)| turn);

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
