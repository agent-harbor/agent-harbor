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

use ah_extensions::capability::{
    CapabilityAccess, CapabilityName, CapabilityScope, IntentSessionReach,
};
use ah_intents::{
    Decision, ExtensionIdentity, Form, Grant, LinkPolicy, Origin, ScopeNeed, parse_intent,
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
    /// Nothing can be answered: the line names no request id.
    Drop,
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
        (Decision::Run, _) => {
            info!(
                plugin,
                tenant,
                extension = %linked.extension,
                capability,
                "intent origin=extension decision=run: granted, no delivery path yet"
            );
            IntentLine::Answer {
                tenant: tenant_tag.clone(),
                result: Box::new(IntentResultParams::refused(
                    request_id,
                    plugin,
                    INTENT_ERROR_UNAVAILABLE,
                    format!(
                        "plugin {plugin} (Extension {}) holds {capability}, but no surface \
                         this server can deliver to shows the target yet",
                        linked.extension
                    ),
                )),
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
            IntentLine::Drop => "drop".to_string(),
        }
    }

    /// A `viewed` grant covers the session the named viewer shows, and only
    /// it; a granted intent has no delivery path yet (M9e), so it is
    /// `unavailable` rather than `not-granted`.
    #[test]
    fn a_viewed_grant_covers_only_the_session_its_viewer_shows() {
        let viewed = Linked {
            granted: vec![popup(IntentSessionReach::Viewed)],
        };
        let other = "agent-harbor://session/01JDX7Q3OTHERS/popup/cost";
        assert_eq!(
            outcome(&viewed, POPUP, Some(VIEWER)),
            INTENT_ERROR_UNAVAILABLE
        );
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
        assert_eq!(outcome(&any, POPUP, Some(VIEWER)), INTENT_ERROR_UNAVAILABLE);
        assert_eq!(outcome(&any, other, None), INTENT_ERROR_UNAVAILABLE);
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
            INTENT_ERROR_UNAVAILABLE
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
