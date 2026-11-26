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
//! Linking the server's hosted plugins to their installed Extensions is
//! milestone M9d. Until it lands, [`IntentLinks`] has only [`NoLinks`], so
//! every well-formed intent is refused `not-granted`, and the reason says so.
//!
//! [`decide`] is pure; the supervisor writes the line it returns.

use ah_intents::{Form, parse_intent};
use ah_plugin_protocol::messages::{
    INTENT_ERROR_INVALID, INTENT_ERROR_NOT_GRANTED, INTENT_RESULT_METHOD, INTENT_URL_MAX_BYTES,
    IntentResultParams, IntentRunParams,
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
}

/// Where the core looks up a hosted plugin's installed Extension.
pub trait IntentLinks {
    /// The installed Extension `plugin` belongs to for `tenant`, if any.
    fn extension_of(&self, tenant: &str, plugin: &str) -> Option<LinkedExtension>;
}

/// No hosted plugin is linked yet (until M9d): every intent is `not-granted`.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoLinks;

impl IntentLinks for NoLinks {
    fn extension_of(&self, _tenant: &str, _plugin: &str) -> Option<LinkedExtension> {
        None
    }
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
    links: &dyn IntentLinks,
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
    match links.extension_of(tenant, plugin) {
        None => answer(
            INTENT_ERROR_NOT_GRANTED,
            format!(
                "plugin {plugin} is not linked to an installed Extension, so it holds no grant \
                 for {}",
                intent.form().capability().unwrap_or("this form")
            ),
        ),
        // The effective-grant check of a linked plugin is M9d; no link exists
        // before it, and a link without that check must not grant anything.
        Some(linked) => answer(
            INTENT_ERROR_NOT_GRANTED,
            format!(
                "plugin {plugin} (Extension {}) holds no checked grant for {}",
                linked.extension,
                intent.form().capability().unwrap_or("this form")
            ),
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
                assert!(!result.ok, "nothing runs before M9d's link");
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

    /// A link without M9d's grant check grants nothing.
    #[test]
    fn a_linked_plugin_is_not_granted_without_a_checked_grant() {
        struct Linked;
        impl IntentLinks for Linked {
            fn extension_of(&self, _: &str, plugin: &str) -> Option<LinkedExtension> {
                Some(LinkedExtension {
                    extension: "ci".into(),
                    part_id: plugin.into(),
                })
            }
        }
        let line = decide(
            Some("tenant"),
            Some("t1"),
            &json!({ "requestId": "p:t1:1", "plugin": "ci-status", "url": POPUP }),
            &Linked,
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
