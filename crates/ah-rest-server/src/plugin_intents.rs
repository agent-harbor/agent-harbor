// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The core's answer to a plugin's `intent/run` (protocol 1.5,
//! `specs/Intents.md` § Capabilities, "Whose grant" and "Using"; D5).
//!
//! The plugin host forwards a plugin's `ctx.intents.run(url, { viewer })` as an
//! `intent/run` line tagged with the worker's tenant. The core answers each
//! with one `intent/result`:
//!
//! - a line with no `requestId` names nothing to answer and is dropped;
//! - a shared-tier envelope is `not-granted` (it holds no tenant's grants);
//! - a malformed request, a URL over 2048 bytes, or a URL the resolver
//!   (`ah_intents::parse_intent`) refuses is `invalid`;
//! - otherwise the intent's origin is the plugin's installed Extension, and
//!   the grant is that Extension's effective grant in its
//!   `extensions.<name>.grants` record (the operator's decision of
//!   2026-11-25). A plugin the core cannot link to an installed Extension is
//!   `not-granted`: there is no fallback to the manifest's declaration.
//!
//! The link is the installing organization's install record, which names each
//! UI plugin it staged by its `ah-plugin.json` id (M9f). The grant is checked
//! through the runtime grant broker over the organization's owner grants
//! record and its administrator ceiling ([`IntentGrants`];
//! `crate::plugin_intent_grants` reads them). A `sessions: "viewed"` grant
//! covers only the session the named viewer shows in the plugin's widget;
//! any other session needs `any`.
//!
//! A granted session popup or account switch is `unavailable` until the
//! viewer delivery of M9e exists (Intents.md § Where the layer runs,
//! "Dispatch"); so is every other granted form, none of which has a delivery
//! path from a hosted plugin yet.
//!
//! [`decide`] is pure; the supervisor writes the line it returns.

use ah_core::dashboard_wire::{ViewerIntent, ViewerPopup};
use ah_extensions::capability::{
    CapabilityAccess, CapabilityName, CapabilityScope, IntentSessionReach,
};
use ah_intents::{
    Decision, ExtensionIdentity, Form, Grant, Intent, LinkPolicy, Origin, ScopeNeed, SessionPopup,
    parse_intent,
};
use ah_plugin_protocol::messages::{
    INTENT_ERROR_INVALID, INTENT_ERROR_NOT_GRANTED, INTENT_ERROR_UNAVAILABLE, INTENT_RESULT_METHOD,
    INTENT_URL_MAX_BYTES, IntentResultParams, IntentRunParams,
};
use serde_json::Value;
use tracing::{info, warn};

/// The installed Extension a hosted plugin belongs to, as the core resolves
/// it from its installed record (never from the plugin).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkedExtension {
    /// The Extension's name (`extensions.<name>`).
    pub extension: String,
    /// The `ui_plugin` part the plugin is.
    pub part_id: String,
    /// The publisher account that signed the installed revision.
    pub publisher: String,
}

/// What the core reads to decide a hosted plugin's intent.
pub trait IntentGrants {
    /// The installed Extension `plugin` belongs to for `tenant`, if any.
    fn extension_of(&self, tenant: &str, plugin: &str) -> Option<LinkedExtension>;

    /// Whether the linked part's effective grant covers `access` right now;
    /// the reason when it does not.
    fn authorize(&self, linked: &LinkedExtension, access: &CapabilityAccess) -> Result<(), String>;

    /// The session `viewer` shows in `plugin`'s widget, when `tenant`'s
    /// plugin was told of that viewer.
    fn viewer_session(&self, tenant: &str, plugin: &str, viewer: &str) -> Option<String>;
}

/// No hosted plugin is linked: every intent is `not-granted`. What the core
/// uses when it has no database to read the links from.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoLinks;

impl IntentGrants for NoLinks {
    fn extension_of(&self, _tenant: &str, _plugin: &str) -> Option<LinkedExtension> {
        None
    }

    fn authorize(&self, _: &LinkedExtension, _: &CapabilityAccess) -> Result<(), String> {
        Err("no grant is readable".to_string())
    }

    fn viewer_session(&self, _: &str, _: &str, _: &str) -> Option<String> {
        None
    }
}

/// The access an intent needs from its form's grant: the target page or
/// command it names, or the session it names, reached as `viewed` when it is
/// the session the plugin's named viewer shows and as `any` otherwise.
fn access_needed(
    intent: &ah_intents::Intent,
    viewer_session: Option<&str>,
) -> Option<CapabilityAccess> {
    let name: CapabilityName =
        serde_json::from_value(Value::String(intent.form().capability()?.to_string())).ok()?;
    let scope = match intent.scope_need() {
        ScopeNeed::Target(target) => CapabilityScope::Named {
            id: target.as_str().to_string(),
        },
        ScopeNeed::Command(command) => CapabilityScope::Named {
            id: command.to_string(),
        },
        ScopeNeed::Session(session) => CapabilityScope::IntentSessions {
            sessions: if viewer_session == Some(session.as_str()) {
                IntentSessionReach::Viewed
            } else {
                IntentSessionReach::Any
            },
        },
        ScopeNeed::NotOffered => return None,
    };
    CapabilityAccess::new(name, scope).ok()
}

/// What to do with one `intent/run` line.
#[derive(Debug, Clone, PartialEq)]
pub enum IntentLine {
    /// Answer with this result, tagged with `tenant`.
    Answer {
        tenant: Option<String>,
        result: Box<IntentResultParams>,
    },
    /// A granted popup or account switch of the viewer's own session, the
    /// `viewed` path (`specs/Intents.md` § Where the layer runs). The caller
    /// sends `intent` down `viewer`'s stream of `tenant`, and answers with
    /// `result` (`ok`) when it did, or refuses it `unavailable` when the
    /// viewer is not listening.
    Deliver {
        tenant: String,
        viewer: String,
        intent: ViewerIntent,
        result: Box<IntentResultParams>,
    },
    /// A granted popup or account switch about another session of the tenant,
    /// the `any` path (`specs/Intents.md` § Where the layer runs). The caller
    /// asks the session's origin daemon to deliver `intent` to that session's
    /// live viewers, and answers with `result` through [`answer_session`].
    DeliverSession {
        tenant: String,
        session_id: String,
        intent: ViewerIntent,
        result: Box<IntentResultParams>,
    },
    /// A granted account switch: the core switches the session's account at
    /// once, with no confirmation, and is never delivered to a viewer (whose
    /// Switch Account would ask; `specs/Intents.md` § Switch a session's
    /// account, "From `extension` with the grant"). The caller runs it
    /// through [`answer_switch`]: `result` (`ok`) when the session's proxy
    /// switched it, `unavailable` with the reason otherwise.
    SwitchAccount {
        tenant: String,
        session_id: String,
        /// The account to move to, as the proxy names it (the intent's
        /// `<agent>:<name>` without its agent); `None` for the picker's
        /// choice.
        account: Option<String>,
        result: Box<IntentResultParams>,
    },
    /// Nothing can be answered: the line names no request id.
    Drop,
}

/// The account an intent's `to` names, as the proxy resolves it: the name
/// after the agent of an agent-qualified id (`claude:work` is `work`).
pub fn switch_target(to: &str) -> &str {
    to.rsplit_once(':').map_or(to, |(_, name)| name)
}

/// The session an intent names, for the forms whose grant is per session.
fn intent_session(intent: &Intent) -> Option<&str> {
    match intent {
        Intent::SessionPopup { session, .. } | Intent::AccountSwitch { session, .. } => {
            Some(session.as_str())
        }
        _ => None,
    }
}

/// The viewer-facing form of a granted intent: the popup or the account
/// switch a session viewer applies. `None` for any other form.
pub fn viewer_intent(intent: &Intent) -> Option<ViewerIntent> {
    match intent {
        Intent::SessionPopup { popup, .. } => Some(ViewerIntent::Popup {
            popup: match popup {
                SessionPopup::Cost => ViewerPopup::Cost,
                SessionPopup::Context => ViewerPopup::Context,
                SessionPopup::Account => ViewerPopup::Account,
                SessionPopup::Version => ViewerPopup::Version,
            },
        }),
        Intent::AccountSwitch { to, .. } => Some(ViewerIntent::SwitchAccount {
            to: to.as_ref().map(|to| to.as_str().to_string()),
        }),
        _ => None,
    }
}

/// Decide an `intent/run` line from its routing tag (`scope`, `tenant`) and
/// params.
pub fn decide(
    scope: Option<&str>,
    tenant: Option<&str>,
    params: &Value,
    grants: &dyn IntentGrants,
) -> IntentLine {
    let request_id = params.get("requestId").and_then(Value::as_str).filter(|s| !s.is_empty());
    let plugin = params.get("plugin").and_then(Value::as_str).unwrap_or("");
    let Some(request_id) = request_id else {
        warn!(
            plugin,
            "plugin-host: an intent/run without a requestId; dropped"
        );
        return IntentLine::Drop;
    };
    let tenant_tag = tenant.map(str::to_string);
    let answer = |code: &str, message: String| {
        info!(
            plugin,
            tenant = tenant.unwrap_or("-"),
            code,
            "intent origin=extension decision=refuse: {message}"
        );
        IntentLine::Answer {
            tenant: tenant_tag.clone(),
            result: Box::new(IntentResultParams::refused(
                request_id, plugin, code, message,
            )),
        }
    };
    if scope == Some("shared") {
        return answer(
            INTENT_ERROR_NOT_GRANTED,
            format!(
                "plugin {plugin} sent an intent from its shared-tier execution, which holds no \
                 tenant's grants"
            ),
        );
    }
    let Some(tenant) = tenant else {
        return answer(
            INTENT_ERROR_NOT_GRANTED,
            format!("plugin {plugin} sent an intent that names no tenant"),
        );
    };
    let request: IntentRunParams = match serde_json::from_value(params.clone()) {
        Ok(request) => request,
        Err(err) => {
            return answer(
                INTENT_ERROR_INVALID,
                format!("plugin {plugin} sent a malformed intent/run: {err}"),
            );
        }
    };
    if request.url.len() > INTENT_URL_MAX_BYTES {
        return answer(
            INTENT_ERROR_INVALID,
            format!("plugin {plugin} sent an intent URL over {INTENT_URL_MAX_BYTES} bytes"),
        );
    }
    let intent = match parse_intent(&request.url) {
        Ok(intent) => intent,
        Err(refusal) => {
            return answer(
                INTENT_ERROR_INVALID,
                format!("plugin {plugin} sent an intent the layer refuses ({refusal})"),
            );
        }
    };
    if intent.form() == Form::Create {
        return answer(
            INTENT_ERROR_NOT_GRANTED,
            format!("plugin {plugin}: creating a task from a link is not offered to Extensions"),
        );
    }
    let capability = intent.form().capability().unwrap_or("this form");
    let Some(linked) = grants.extension_of(tenant, plugin) else {
        return answer(
            INTENT_ERROR_NOT_GRANTED,
            format!(
                "plugin {plugin} is not linked to an installed Extension, so it holds no grant \
                 for {capability}"
            ),
        );
    };
    let viewer_session = request
        .viewer
        .as_deref()
        .and_then(|viewer| grants.viewer_session(tenant, plugin, viewer));
    let held = match access_needed(&intent, viewer_session.as_deref()) {
        None => Err(format!(
            "{capability} names no scope an Extension can be granted"
        )),
        Some(access) => grants.authorize(&linked, &access),
    };
    let origin = Origin::Extension(ExtensionIdentity {
        extension: linked.extension.clone(),
        publisher: linked.publisher.clone(),
        part_type: "ui_plugin".to_string(),
        part_id: linked.part_id.clone(),
    });
    let grant = if held.is_ok() {
        Grant::Held
    } else {
        Grant::NotHeld
    };
    match (
        ah_intents::decide(&intent, &origin, grant, &LinkPolicy::default()),
        held,
    ) {
        (Decision::Run, _) if intent.form() == Form::AccountSwitch => {
            // Granted: switched at once, in the core, never through a viewer.
            let Intent::AccountSwitch { session, to } = &intent else {
                unreachable!("the form is the account switch");
            };
            info!(
                plugin,
                tenant,
                extension = %linked.extension,
                capability,
                "intent origin=extension decision=run: granted, switched at once"
            );
            IntentLine::SwitchAccount {
                tenant: tenant.to_string(),
                session_id: session.as_str().to_string(),
                account: to.as_ref().map(|to| switch_target(to.as_str()).to_string()),
                result: Box::new(IntentResultParams {
                    request_id: request_id.to_string(),
                    plugin: plugin.to_string(),
                    ok: true,
                    error: None,
                    extra: serde_json::Map::new(),
                }),
            }
        }
        (Decision::Run, _) => {
            // The `viewed` path: the grant covers the session the widget's
            // viewer shows, so the intent is about that viewer's own session
            // and goes back down its stream. Any other session needs the
            // `any` path, which M9h has not built yet.
            let viewed = viewer_session
                .as_deref()
                .is_some_and(|shown| intent_session(&intent) == Some(shown));
            let other = intent_session(&intent).map(str::to_string);
            match (viewed, viewer_intent(&intent), request.viewer.clone()) {
                (true, Some(viewer_intent), Some(viewer)) => {
                    info!(
                        plugin,
                        tenant,
                        extension = %linked.extension,
                        capability,
                        "intent origin=extension decision=run: granted, to the requesting viewer"
                    );
                    IntentLine::Deliver {
                        tenant: tenant.to_string(),
                        viewer,
                        intent: viewer_intent,
                        result: Box::new(IntentResultParams {
                            request_id: request_id.to_string(),
                            plugin: plugin.to_string(),
                            ok: true,
                            error: None,
                            extra: serde_json::Map::new(),
                        }),
                    }
                }
                (false, Some(viewer_intent), _) => match other.clone() {
                    Some(session_id) => {
                        info!(
                            plugin,
                            tenant,
                            extension = %linked.extension,
                            capability,
                            "intent origin=extension decision=run: granted, to the session's origin"
                        );
                        IntentLine::DeliverSession {
                            tenant: tenant.to_string(),
                            session_id,
                            intent: viewer_intent,
                            result: Box::new(IntentResultParams {
                                request_id: request_id.to_string(),
                                plugin: plugin.to_string(),
                                ok: true,
                                error: None,
                                extra: serde_json::Map::new(),
                            }),
                        }
                    }
                    None => answer(
                        INTENT_ERROR_UNAVAILABLE,
                        format!("plugin {plugin} sent an intent that names no session"),
                    ),
                },
                _ => answer(
                    INTENT_ERROR_UNAVAILABLE,
                    format!(
                        "plugin {plugin} (Extension {}) holds {capability}, but the intent is \
                         not about the session its viewer shows, which needs the any path \
                         (M9h, not built yet)",
                        linked.extension
                    ),
                ),
            }
        }
        (_, Err(reason)) => answer(
            INTENT_ERROR_NOT_GRANTED,
            format!(
                "plugin {plugin} (Extension {}) holds no grant covering {capability}: {reason}",
                linked.extension
            ),
        ),
        (_, Ok(())) => answer(
            INTENT_ERROR_NOT_GRANTED,
            format!("plugin {plugin}: {capability} is not offered to Extensions"),
        ),
    }
}

/// The state the server registered at boot, through which the `any` path
/// reaches a session's origin daemon (`answer_session`).
static INTENT_STATE: std::sync::OnceLock<crate::state::AppState> = std::sync::OnceLock::new();

/// Register the server's state for the `any` path. Called once at boot; a
/// second call keeps the first state.
pub fn register_intent_state(state: crate::state::AppState) {
    let _ = INTENT_STATE.set(state);
}

/// Deliver a granted `any`-path intent about `session_id` and give its
/// requester the answer: `result` (`ok`) when the session's origin daemon
/// delivered it to a live viewer, or `unavailable` with the reason.
pub async fn answer_session(
    tenant: &str,
    session_id: &str,
    intent: &ViewerIntent,
    result: IntentResultParams,
) -> IntentResultParams {
    let answer = match INTENT_STATE.get() {
        None => Err("the server holds no state to reach the session's daemon with".to_string()),
        Some(state) => session_daemon_answer(state, tenant, session_id, intent).await,
    };
    session_result(answer, result)
}

/// Run a granted account switch of `session_id` for `tenant`'s Extension
/// ([`IntentLine::SwitchAccount`]) and give its requester the answer:
/// `result` when the session's proxy switched it, `unavailable` with the
/// reason when it could not (no proxy serves the session, the proxy refused,
/// no answer in time).
pub async fn answer_switch(
    tenant: &str,
    session_id: &str,
    account: Option<String>,
    result: IntentResultParams,
) -> IntentResultParams {
    let outcome = match INTENT_STATE.get() {
        None => Err("the server holds no state to switch the session with".to_string()),
        Some(state) => {
            let org = crate::plugin_sessions::org_of_tenant(tenant);
            crate::handlers::account_switch::switch_granted(state, org, session_id, account).await
        }
    };
    match outcome {
        Ok(()) => result,
        Err(why) => IntentResultParams::refused(
            &result.request_id,
            &result.plugin,
            INTENT_ERROR_UNAVAILABLE,
            why,
        ),
    }
}

/// The origin daemon's answer to a `viewerIntent` for `session_id`: the request
/// goes to the origin the session is registered with, as a prompt does. A
/// session this server runs itself has no origin daemon to route through.
async fn session_daemon_answer(
    state: &crate::state::AppState,
    tenant: &str,
    session_id: &str,
    intent: &ViewerIntent,
) -> Result<ah_rest_api_contract::DaemonDiffAnswer, String> {
    // The plugin's tenant names an organization. The single-tenant default `t1`
    // is tenant zero, the org the session and the daemon channel are keyed by,
    // so resolve it the way the session routes do ([`org_of_tenant`]).
    let org = crate::plugin_sessions::org_of_tenant(tenant);
    match crate::handlers::direct_sessions::direct_session_in_org(state, org, session_id).await {
        Ok(Some(direct)) => state
            .daemon_channels
            .request_viewer_intent(org, &direct.origin_device_id, session_id, intent.clone())
            .await
            .map_err(|error| error.to_string()),
        Ok(None) => Err(
            "this server runs the session itself, and the any path reaches a session only through its origin daemon (not built)"
                .to_string(),
        ),
        Err(error) => Err(format!("the session cannot be read: {error}")),
    }
}

/// Map the origin's answer to the requester's result: `ok` only when a viewer
/// took the intent. `no-viewer` and every other answer are `unavailable`.
pub fn session_result(
    answer: Result<ah_rest_api_contract::DaemonDiffAnswer, String>,
    result: IntentResultParams,
) -> IntentResultParams {
    let refuse = |why: String| {
        IntentResultParams::refused(
            &result.request_id,
            &result.plugin,
            INTENT_ERROR_UNAVAILABLE,
            why,
        )
    };
    match answer {
        Err(why) => refuse(why),
        Ok(answer) if answer.status == 200 && answer.body["outcome"] == "delivered" => result,
        Ok(answer) if answer.status == 200 && answer.body["outcome"] == "no-viewer" => refuse(
            "no live viewer of the session is open, and an Extension's intent opens no page"
                .to_string(),
        ),
        Ok(answer) => refuse(format!(
            "the session's origin answered {} to the intent",
            answer.status
        )),
    }
}

/// Deliver a granted intent of the `viewed` path to `viewer` and give its
/// requester the answer: `result` (`ok`) when the viewer's stream took it, or
/// `unavailable` when no stream of that viewer is listening.
pub fn answer_viewed(
    tenant: &str,
    viewer: &str,
    intent: &ViewerIntent,
    result: IntentResultParams,
) -> IntentResultParams {
    if crate::plugin_frames::plugin_frame_hub().push_viewer_intent(tenant, viewer, intent) {
        return result;
    }
    IntentResultParams::refused(
        &result.request_id,
        &result.plugin,
        INTENT_ERROR_UNAVAILABLE,
        format!("the viewer {viewer} that showed the widget is no longer listening"),
    )
}

/// The `intent/result` line written to the host's stdin, tagged with the
/// tenant the request came from like every routed line.
pub fn result_line(tenant: Option<&str>, result: &IntentResultParams) -> String {
    serde_json::json!({
        "method": INTENT_RESULT_METHOD,
        "tenant": tenant,
        "params": result,
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const POPUP: &str = "agent-harbor://session/01JDX7Q3ABCDEF/popup/cost";

    fn run(params: Value, scope: Option<&str>, tenant: Option<&str>) -> IntentLine {
        decide(scope, tenant, &params, &NoLinks)
    }

    fn code(line: &IntentLine) -> Option<&str> {
        match line {
            IntentLine::Answer { result, .. } => {
                assert!(!result.ok, "nothing is delivered before M9e");
                result.error.as_ref().map(|e| e.code.as_str())
            }
            IntentLine::Deliver { .. }
            | IntentLine::DeliverSession { .. }
            | IntentLine::SwitchAccount { .. } => {
                panic!("an unlinked plugin delivers nothing")
            }
            IntentLine::Drop => None,
        }
    }

    #[test]
    fn a_well_formed_intent_of_an_unlinked_plugin_is_not_granted() {
        let line = run(
            json!({ "requestId": "p:t1:1", "plugin": "ci-status", "url": POPUP,
                    "viewer": "v-3f9c2a7e51b04d6c8a1e0b7d2c4f6a90" }),
            Some("tenant"),
            Some("t1"),
        );
        let IntentLine::Answer { tenant, result } = &line else {
            panic!("answered");
        };
        assert_eq!(tenant.as_deref(), Some("t1"));
        assert_eq!(result.request_id, "p:t1:1");
        assert_eq!(result.plugin, "ci-status");
        let error = result.error.as_ref().expect("a refusal");
        assert_eq!(error.code, INTENT_ERROR_NOT_GRANTED);
        assert!(
            error.message.contains("not linked to an installed Extension")
                && error.message.contains("intent.session.open-popup"),
            "{}",
            error.message
        );
        let written: Value = serde_json::from_str(&result_line(Some("t1"), result)).unwrap();
        assert_eq!(written["method"], "intent/result");
        assert_eq!(written["tenant"], "t1");
    }

    /// A linked plugin whose grant covers `granted` (and nothing else), with
    /// one viewer showing session `VIEWED` in its widget.
    struct Linked {
        granted: Vec<CapabilityAccess>,
    }

    const VIEWER: &str = "v-3f9c2a7e51b04d6c8a1e0b7d2c4f6a90";
    const VIEWED: &str = "01JDX7Q3ABCDEF";

    impl IntentGrants for Linked {
        fn extension_of(&self, _: &str, plugin: &str) -> Option<LinkedExtension> {
            (plugin == "ci-status").then(|| LinkedExtension {
                extension: "ci".into(),
                part_id: "ci-status".into(),
                publisher: "acme".into(),
            })
        }

        fn authorize(&self, _: &LinkedExtension, access: &CapabilityAccess) -> Result<(), String> {
            // `any` covers `viewed`, as the broker's grants do.
            let covers = |granted: &CapabilityAccess| {
                granted == access
                    || (granted.name() == access.name()
                        && *granted.scope()
                            == CapabilityScope::IntentSessions {
                                sessions: IntentSessionReach::Any,
                            })
            };
            if self.granted.iter().any(covers) {
                Ok(())
            } else {
                Err(format!("{access:?} is not granted"))
            }
        }

        fn viewer_session(&self, _: &str, plugin: &str, viewer: &str) -> Option<String> {
            (plugin == "ci-status" && viewer == VIEWER).then(|| VIEWED.to_string())
        }
    }

    fn popup(reach: IntentSessionReach) -> CapabilityAccess {
        CapabilityAccess::new(
            CapabilityName::IntentSessionOpenPopup,
            CapabilityScope::IntentSessions { sessions: reach },
        )
        .unwrap()
    }

    fn outcome(grants: &dyn IntentGrants, url: &str, viewer: Option<&str>) -> String {
        let mut params = json!({ "requestId": "p:t1:1", "plugin": "ci-status", "url": url });
        if let Some(viewer) = viewer {
            params["viewer"] = json!(viewer);
        }
        match decide(Some("tenant"), Some("t1"), &params, grants) {
            IntentLine::Answer { result, .. } => {
                result.error.map(|e| e.code).unwrap_or_else(|| "ok".to_string())
            }
            IntentLine::Deliver { .. } => "deliver".to_string(),
            IntentLine::DeliverSession { .. } => "deliver-session".to_string(),
            IntentLine::SwitchAccount { account, .. } => {
                format!("switch:{}", account.as_deref().unwrap_or("(picked)"))
            }
            IntentLine::Drop => "drop".to_string(),
        }
    }

    /// M9i: a granted account switch switches at once, with no confirmation
    /// (`specs/Intents.md` § Switch a session's account, "From `extension`
    /// with the grant"): the core runs it, it is never delivered to a viewer
    /// (whose Switch Account would ask). The account is the bare name the
    /// proxy resolves; with no `to`, the picker's choice. Both reaches.
    #[test]
    fn m9i_a_granted_account_switch_runs_at_once_and_reaches_no_viewer() {
        let switch = |sessions| Linked {
            granted: vec![
                CapabilityAccess::new(
                    CapabilityName::IntentAccountSwitch,
                    CapabilityScope::IntentSessions { sessions },
                )
                .unwrap(),
            ],
        };
        let own = format!("agent-harbor://account/switch?session={VIEWED}&to=claude:work");
        assert_eq!(
            outcome(&switch(IntentSessionReach::Viewed), &own, Some(VIEWER)),
            "switch:work",
            "the viewer's own session: switched, not delivered to the viewer"
        );
        let other = "agent-harbor://account/switch?session=01JDX7Q3OTHERS";
        assert_eq!(
            outcome(&switch(IntentSessionReach::Any), other, None),
            "switch:(picked)",
            "another session: switched, not delivered to its viewers"
        );
        assert_eq!(
            outcome(&switch(IntentSessionReach::Viewed), other, Some(VIEWER)),
            INTENT_ERROR_NOT_GRANTED,
            "a viewed grant still covers only the viewer's session"
        );
    }

    /// A `viewed` grant covers the session the named viewer shows, and only
    /// it: a granted popup of that session is delivered down the viewer's
    /// stream (M9e); one about another session is `not-granted`.
    #[test]
    fn a_viewed_grant_covers_only_the_session_its_viewer_shows() {
        let viewed = Linked {
            granted: vec![popup(IntentSessionReach::Viewed)],
        };
        let other = "agent-harbor://session/01JDX7Q3OTHERS/popup/cost";
        assert_eq!(outcome(&viewed, POPUP, Some(VIEWER)), "deliver");
        assert_eq!(
            outcome(&viewed, other, Some(VIEWER)),
            INTENT_ERROR_NOT_GRANTED
        );
        // No viewer, or one the plugin was not told of, shows no session.
        assert_eq!(outcome(&viewed, POPUP, None), INTENT_ERROR_NOT_GRANTED);
        assert_eq!(
            outcome(&viewed, POPUP, Some("v-00000000000000000000000000000000")),
            INTENT_ERROR_NOT_GRANTED
        );

        let any = Linked {
            granted: vec![popup(IntentSessionReach::Any)],
        };
        // With `any`, the viewer's own session still goes down its stream
        // (the `viewed` path); another session goes to its origin daemon.
        assert_eq!(outcome(&any, POPUP, Some(VIEWER)), "deliver");
        assert_eq!(outcome(&any, other, None), "deliver-session");
    }

    /// A linked plugin with no grant for the form, or a grant for another
    /// form, is refused; so is a plugin with no link at all.
    #[test]
    fn a_linked_plugin_needs_a_grant_for_the_form() {
        let none = Linked { granted: vec![] };
        assert_eq!(
            outcome(&none, POPUP, Some(VIEWER)),
            INTENT_ERROR_NOT_GRANTED
        );
        let switch = Linked {
            granted: vec![
                CapabilityAccess::new(
                    CapabilityName::IntentAccountSwitch,
                    CapabilityScope::IntentSessions {
                        sessions: IntentSessionReach::Any,
                    },
                )
                .unwrap(),
            ],
        };
        assert_eq!(
            outcome(&switch, POPUP, Some(VIEWER)),
            INTENT_ERROR_NOT_GRANTED
        );
        assert_eq!(
            outcome(
                &switch,
                "agent-harbor://account/switch?session=01JDX7Q3ABCDEF&to=claude:work",
                None
            ),
            "switch:work"
        );
        let line = decide(
            Some("tenant"),
            Some("t1"),
            &json!({ "requestId": "p:t1:1", "plugin": "unlinked", "url": POPUP }),
            &switch,
        );
        assert_eq!(code(&line), Some(INTENT_ERROR_NOT_GRANTED));
    }

    #[test]
    fn refusals_before_any_grant_is_read() {
        let base = |url: &str| json!({ "requestId": "p:t1:1", "plugin": "ci-status", "url": url });
        assert_eq!(
            code(&run(base(POPUP), Some("shared"), None)),
            Some(INTENT_ERROR_NOT_GRANTED)
        );
        assert_eq!(
            code(&run(base(POPUP), Some("tenant"), None)),
            Some(INTENT_ERROR_NOT_GRANTED)
        );
        for bad in [
            base("https://example.com/"),
            base("agent-harbor://session/01JDX7Q3ABCDEF/popup/billing"),
            base(&format!("agent-harbor://task/{}", "a".repeat(2048))),
            json!({ "requestId": "p:t1:1", "plugin": "ci-status" }),
            json!({ "requestId": "p:t1:1", "plugin": "ci-status", "url": 7 }),
        ] {
            assert_eq!(
                code(&run(bad.clone(), Some("tenant"), Some("t1"))),
                Some(INTENT_ERROR_INVALID),
                "{bad}"
            );
        }
        assert_eq!(
            code(&run(
                base("agent-harbor://create?spec=x"),
                Some("tenant"),
                Some("t1")
            )),
            Some(INTENT_ERROR_NOT_GRANTED),
            "create is not offered"
        );
        assert_eq!(
            run(
                json!({ "plugin": "ci-status", "url": POPUP }),
                Some("tenant"),
                Some("t1")
            ),
            IntentLine::Drop
        );
    }
}

#[cfg(test)]
mod session_answer_tests {
    use super::*;

    fn requested() -> IntentResultParams {
        IntentResultParams {
            request_id: "r".to_string(),
            plugin: "p".to_string(),
            ok: true,
            error: None,
            extra: serde_json::Map::new(),
        }
    }

    fn answered(
        status: u16,
        body: serde_json::Value,
    ) -> Result<ah_rest_api_contract::DaemonDiffAnswer, String> {
        Ok(ah_rest_api_contract::DaemonDiffAnswer { status, body })
    }

    /// The `any` path is `ok` only when the origin's daemon delivered the
    /// intent to a live viewer; `no-viewer`, a refusal and no route are
    /// `unavailable`, so a granted popup never reports success it did not get.
    #[test]
    fn a_session_answer_is_ok_only_when_a_viewer_took_it() {
        assert!(
            session_result(
                answered(200, serde_json::json!({"outcome": "delivered"})),
                requested()
            )
            .ok
        );

        let no_viewer = session_result(
            answered(200, serde_json::json!({"outcome": "no-viewer"})),
            requested(),
        );
        assert!(!no_viewer.ok);
        assert!(no_viewer.error.is_some());

        let refused = session_result(
            answered(404, serde_json::json!({"code": "session_not_found"})),
            requested(),
        );
        assert!(!refused.ok);

        let unreachable = session_result(Err("no reverse stream".to_string()), requested());
        assert!(!unreachable.ok);
        assert!(unreachable.error.is_some());
    }
}
