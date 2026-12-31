// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration types for the `[intents]` section (`specs/Intents.md` §
//! Open a session popup, "Its configuration key").
//!
//! ```toml
//! [intents.from-links]
//! session-popup = "ask"   # default "open"
//! ```
//!
//! `intents.from-links.session-popup` is INT-AREQ4's one named exception: a
//! `session/<id>/popup/<popup>` link from the operating system's URL handler
//! or `ah open` opens the popup with no confirmation while it is `open`, and
//! asks while it is `ask`. It is **security-critical**
//! ([`crate::policy_floor::SecurityCriticalKey::IntentsFromLinksSessionPopup`],
//! the ladder `open` < `ask`): a repository's `.agents/config.toml` may turn
//! the confirmation on, never off against a stricter value above it.
//! [`resolve_intents`] applies the floor; the URL handler and `ah open` read
//! the key through it each time a popup link arrives.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::policy_floor::{
    KeyRequest, PolicyFloorReport, ScopeRef, SecurityCriticalKey, SecurityValue, SessionPolicy,
    apply_policy_floor,
};

/// The section's top-level key.
pub const SECTION: &str = "intents";

/// Whether a session popup link from `os` asks first.
#[derive(
    Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, Eq, schemars::JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum SessionPopupFromLinks {
    /// The popup opens with no confirmation (the operator's default, D3).
    #[default]
    Open,
    /// Agent Harbor asks before it opens the popup.
    Ask,
}

impl SessionPopupFromLinks {
    /// The value's spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Ask => "ask",
        }
    }

    /// The value of `intents.from-links.session-popup` in a report of the
    /// policy floor: the default when no layer sets the key, and
    /// [`Self::Ask`], the stricter, for anything that is not `open`.
    pub fn after_floor(floor: &PolicyFloorReport) -> Self {
        let Some(row) = floor.row(SecurityCriticalKey::IntentsFromLinksSessionPopup) else {
            return Self::Open;
        };
        match &row.effective {
            None if row.refusal().is_none() => Self::Open,
            Some(SecurityValue::Text(text)) if text == "open" => Self::Open,
            _ => Self::Ask,
        }
    }
}

/// `[intents.from-links]`: how links from the operating system's URL handler
/// and `ah open` are decided.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
#[serde(deny_unknown_fields)]
pub struct IntentsFromLinksConfig {
    /// Whether a session popup link asks before it opens the popup
    /// (default `open`; `ask` turns a confirmation on).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_popup: Option<SessionPopupFromLinks>,
}

/// The `[intents]` section of one configuration layer.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
#[serde(deny_unknown_fields)]
pub struct IntentsConfig {
    /// `[intents.from-links]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_links: Option<IntentsFromLinksConfig>,
}

/// One configuration layer's `[intents]` section and the scope it came from,
/// lowest precedence first in a slice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntentsLayer {
    /// The layer's scope, with the trust tier it was loaded at.
    pub scope: ScopeRef,
    /// What the layer set.
    pub section: IntentsConfig,
}

impl IntentsLayer {
    /// The section of a whole layer document, or `None` when the layer has no
    /// `[intents]` table. A malformed section is an error, not an absence.
    pub fn from_layer_document(
        scope: ScopeRef,
        document: &serde_json::Value,
    ) -> Result<Option<Self>, serde_json::Error> {
        let Some(section) = document.get(SECTION) else {
            return Ok(None);
        };
        if section.is_null() {
            return Ok(None);
        }
        let section = IntentsConfig::deserialize(section)?;
        Ok(Some(Self { scope, section }))
    }

    fn session_popup(&self) -> Option<SessionPopupFromLinks> {
        self.section.from_links.as_ref()?.session_popup
    }
}

/// The section after the policy floor and the administrator's pins.
#[derive(Debug, Clone)]
pub struct ResolvedIntents {
    /// The effective `intents.from-links.session-popup`.
    pub session_popup: SessionPopupFromLinks,
    /// The floor's rows, for `ah config --explain-security`.
    pub floor: PolicyFloorReport,
}

/// Resolve the section from its per-layer values (lowest precedence first)
/// through [`apply_policy_floor`], honouring the pinned keys in `enforced`:
/// for a pinned key only the lowest layer naming it is read.
pub fn resolve_intents(layers: &[IntentsLayer], enforced: &BTreeSet<String>) -> ResolvedIntents {
    let key = SecurityCriticalKey::IntentsFromLinksSessionPopup;
    let pinned = enforced.contains(key.dotted())
        || enforced.contains("intents.from-links")
        || enforced.contains(SECTION);
    let mut history: Vec<(ScopeRef, SecurityValue)> = layers
        .iter()
        .filter_map(|layer| {
            layer.session_popup().map(|value| {
                (
                    layer.scope.clone(),
                    SecurityValue::Text(value.as_str().into()),
                )
            })
        })
        .collect();
    if pinned {
        history.truncate(1);
    }
    let floor = apply_policy_floor(&[KeyRequest { key, history }], SessionPolicy::UNRESTRICTED);
    ResolvedIntents {
        session_popup: SessionPopupFromLinks::after_floor(&floor),
        floor,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy_floor::{ConfigScopeTier, Constraint};

    fn layer(scope: &str, tier: ConfigScopeTier, value: &str) -> IntentsLayer {
        let document =
            serde_json::json!({ "intents": { "from-links": { "session-popup": value } } });
        IntentsLayer::from_layer_document(ScopeRef::new(scope, tier), &document)
            .expect("parses")
            .expect("present")
    }

    #[test]
    fn the_default_opens_the_popup() {
        assert_eq!(
            resolve_intents(&[], &BTreeSet::new()).session_popup,
            SessionPopupFromLinks::Open
        );
    }

    #[test]
    fn the_user_file_turns_the_confirmation_on() {
        let layers = [layer("user", ConfigScopeTier::Configured, "ask")];
        assert_eq!(
            resolve_intents(&layers, &BTreeSet::new()).session_popup,
            SessionPopupFromLinks::Ask
        );
    }

    #[test]
    fn a_repository_cannot_turn_the_users_confirmation_off() {
        let layers = [
            layer("user", ConfigScopeTier::Configured, "ask"),
            layer("repo", ConfigScopeTier::Untrusted, "open"),
        ];
        assert_eq!(
            resolve_intents(&layers, &BTreeSet::new()).session_popup,
            SessionPopupFromLinks::Ask
        );
    }

    #[test]
    fn a_repository_may_turn_the_confirmation_on() {
        let layers = [
            layer("user", ConfigScopeTier::Configured, "open"),
            layer("repo", ConfigScopeTier::Untrusted, "ask"),
        ];
        assert_eq!(
            resolve_intents(&layers, &BTreeSet::new()).session_popup,
            SessionPopupFromLinks::Ask
        );
    }

    /// A row that is not plainly `open` is `ask`; a report without the row, or
    /// with one that no layer set, is the default.
    #[test]
    fn a_report_gives_open_only_where_the_floor_leaves_it() {
        use crate::policy_floor::{FloorRefusal, FloorRefusalKind, KeyOutcome};
        let key = SecurityCriticalKey::IntentsFromLinksSessionPopup;
        let refusal = FloorRefusal {
            kind: FloorRefusalKind::ThirdPartySandboxModeForbidden,
            key,
            requested: String::new(),
            scope: None,
            required: None,
        };
        for (effective, constraint, expected) in [
            (None, Constraint::Honoured, SessionPopupFromLinks::Open),
            (
                Some(SecurityValue::text("open")),
                Constraint::Honoured,
                SessionPopupFromLinks::Open,
            ),
            (
                Some(SecurityValue::text("ask")),
                Constraint::Honoured,
                SessionPopupFromLinks::Ask,
            ),
            (
                Some(SecurityValue::Bool(true)),
                Constraint::Honoured,
                SessionPopupFromLinks::Ask,
            ),
            (
                None,
                Constraint::Refused(refusal),
                SessionPopupFromLinks::Ask,
            ),
        ] {
            let report = PolicyFloorReport {
                rows: vec![KeyOutcome {
                    key,
                    requested: None,
                    requesting_scope: None,
                    effective,
                    constraint,
                }],
            };
            assert_eq!(
                SessionPopupFromLinks::after_floor(&report),
                expected,
                "{report:?}"
            );
        }
        assert_eq!(
            SessionPopupFromLinks::after_floor(&PolicyFloorReport::default()),
            SessionPopupFromLinks::Open
        );
    }

    #[test]
    fn an_unknown_key_or_value_is_an_error() {
        let scope = ScopeRef::new("user", ConfigScopeTier::Configured);
        for document in [
            serde_json::json!({ "intents": { "from-links": { "session-popups": "ask" } } }),
            serde_json::json!({ "intents": { "from-links": { "session-popup": "never" } } }),
            serde_json::json!({ "intents": { "from-link": {} } }),
        ] {
            assert!(IntentsLayer::from_layer_document(scope.clone(), &document).is_err());
        }
        assert_eq!(
            IntentsLayer::from_layer_document(scope, &serde_json::json!({ "ui": "tui" }))
                .expect("parses"),
            None
        );
    }
}
