// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Intent forms are Extension capabilities (`specs/Intents.md` § Capabilities,
//! INT-AREQ5; M9c deliverable 6).
//!
//! No mocks: each case writes a real Extension (`extension.toml` with a
//! `[[ui_plugins]]` part and its `ah-plugin.json`) to disk and loads it with
//! the real `load_extension`; the part's requests come from the real
//! `derive_part_requests`; the update decisions from the real
//! `evaluate_update` over envelopes built from those requests.

use std::collections::BTreeMap;
use std::path::Path;

use ah_extensions::capability::{
    CapabilityAccess, CapabilityEnvelope, CapabilityName, CapabilityRequest, CapabilityScope,
    CapabilitySubject, IntentSessionReach, PartType,
};
use ah_extensions::part_requests::derive_part_requests;
use ah_extensions::schema::load_extension;
use ah_extensions::update_policy::{
    CheckStatus, ExtensionRevision, HardCheck, PartRevision, ReleaseRelation, UpdateBlocker,
    UpdatePolicies, UpdatePolicy, evaluate_update,
};

/// Write an Extension whose UI plugin's `capabilities` are `capabilities`.
fn extension(root: &Path, version: &str, capabilities: &str) -> std::path::PathBuf {
    let dir = root.join(format!("ci-{version}"));
    std::fs::create_dir_all(dir.join("ci-status")).expect("mkdir");
    std::fs::write(
        dir.join("extension.toml"),
        format!(
            "name = \"ci\"\nversion = \"{version}\"\ndescription = \"CI status.\"\n\
             [[ui_plugins]]\npath = \"ci-status\"\n"
        ),
    )
    .expect("write extension.toml");
    std::fs::write(
        dir.join("ci-status/ah-plugin.json"),
        format!(
            r#"{{ "id": "ci-status", "version": "{version}", "main": "index.mjs",
                 "capabilities": {capabilities} }}"#
        ),
    )
    .expect("write ah-plugin.json");
    std::fs::write(
        dir.join("ci-status/index.mjs"),
        "export function activate() {}\n",
    )
    .expect("write index.mjs");
    dir
}

/// The UI plugin part's requests of the Extension at `dir`.
fn ui_plugin_requests(dir: &Path) -> Vec<CapabilityRequest> {
    let extra = load_extension(dir).expect("the Extension loads");
    derive_part_requests(&extra)
        .expect("parts")
        .into_iter()
        .find(|part| part.part_type == PartType::UiPlugin)
        .expect("a UI plugin part")
        .requests
}

fn intent_atoms(requests: &[CapabilityRequest]) -> Vec<(CapabilityName, CapabilityScope, bool)> {
    let mut atoms: Vec<_> = requests
        .iter()
        .filter(|r| format!("{:?}", r.name).starts_with("Intent"))
        .map(|r| (r.name, r.scope.clone(), r.required))
        .collect();
    atoms.sort_by(|a, b| format!("{a:?}").cmp(&format!("{b:?}")));
    atoms
}

const POPUP_VIEWED: &str = r#"{ "intents": [
    { "form": "session.open-popup", "scope": { "sessions": "viewed" }, "required": true,
      "reason": "Open the cost popup from the widget" } ] }"#;

#[test]
fn a_ui_plugins_intent_requests_reach_its_part() {
    let tmp = tempfile::tempdir().expect("tmp");
    let dir = extension(
        tmp.path(),
        "1.0.0",
        r#"{ "intents": [
            { "form": "session.open-popup", "scope": { "sessions": "viewed" }, "required": true,
              "reason": "Open the cost popup from the widget" },
            { "form": "input-command.prepare", "scope": { "commands": ["search"] },
              "reason": "Search sessions from the widget" } ] }"#,
    );
    let requests = ui_plugin_requests(&dir);
    assert_eq!(
        intent_atoms(&requests),
        vec![
            (
                CapabilityName::IntentInputCommandPrepare,
                CapabilityScope::Named {
                    id: "search".into()
                },
                false
            ),
            (
                CapabilityName::IntentSessionOpenPopup,
                CapabilityScope::IntentSessions {
                    sessions: IntentSessionReach::Viewed
                },
                true
            ),
        ]
    );
    // The part's own requests are still there.
    assert!(requests.iter().any(|r| r.name == CapabilityName::PackagedCodeExecute));
    // And the envelope the install approves accepts them.
    let subject = CapabilitySubject::new(
        "ci",
        PartType::UiPlugin,
        "ci-status",
        "publisher",
        "ab".repeat(32),
    )
    .expect("subject");
    CapabilityEnvelope::new(subject, requests).expect("a valid envelope");
}

#[test]
fn an_unknown_form_or_scope_fails_the_install_closed() {
    for capabilities in [
        r#"{ "intents": [{ "form": "session.delete", "scope": { "sessions": "viewed" } }] }"#,
        r#"{ "intents": [{ "form": "open-page", "scope": { "targets": ["files"] } }] }"#,
        r#"{ "intents": [{ "form": "session.open-popup", "scope": { "commands": ["s"] } }] }"#,
        r#"{ "intents": [{ "form": "account.switch", "scope": { "sessions": "any" } }] }"#,
    ] {
        let tmp = tempfile::tempdir().expect("tmp");
        let dir = extension(tmp.path(), "1.0.0", capabilities);
        let error = load_extension(&dir).expect_err(capabilities);
        assert!(
            format!("{error:#}").contains("capabilities.intents"),
            "the error names the field: {error:#}"
        );
    }
}

#[test]
fn any_session_covers_the_viewed_session_and_not_the_reverse() {
    let any = CapabilityAccess::new(
        CapabilityName::IntentAccountSwitch,
        CapabilityScope::IntentSessions {
            sessions: IntentSessionReach::Any,
        },
    )
    .unwrap();
    let viewed = CapabilityAccess::new(
        CapabilityName::IntentAccountSwitch,
        CapabilityScope::IntentSessions {
            sessions: IntentSessionReach::Viewed,
        },
    )
    .unwrap();
    assert!(any.covers(&viewed));
    assert!(!viewed.covers(&any));
    // A grant for one form never covers another.
    let popup = CapabilityAccess::new(
        CapabilityName::IntentSessionOpenPopup,
        CapabilityScope::IntentSessions {
            sessions: IntentSessionReach::Viewed,
        },
    )
    .unwrap();
    assert!(!any.covers(&popup));
}

/// An installed and a candidate revision of the Extension, with the UI
/// plugin's requests as each `ah-plugin.json` declares them.
fn revisions(before: &str, after: &str) -> (ExtensionRevision, ExtensionRevision) {
    let tmp = tempfile::tempdir().expect("tmp");
    let revision = |version: &str, capabilities: &str, fill: &str| {
        let requests = ui_plugin_requests(&extension(tmp.path(), version, capabilities));
        let subject = |part_type, id: &str| {
            CapabilitySubject::new("ci", part_type, id, "publisher", "ab".repeat(32)).unwrap()
        };
        let envelope =
            CapabilityEnvelope::new(subject(PartType::UiPlugin, "ci-status"), requests).unwrap();
        ExtensionRevision::new(
            subject(PartType::Payload, "package"),
            version,
            &fill.repeat(64),
            &fill.repeat(64),
            [PartRevision::new(envelope, &fill.repeat(64)).unwrap()],
        )
        .unwrap()
    };
    (
        revision("1.0.0", before, "a"),
        revision("2.0.0", after, "b"),
    )
}

fn decide(
    installed: &ExtensionRevision,
    candidate: &ExtensionRevision,
    policy: UpdatePolicy,
) -> bool {
    let checks: BTreeMap<HardCheck, CheckStatus> = [
        HardCheck::SignatureAndContent,
        HardCheck::ImmutableVersion,
        HardCheck::Revocation,
        HardCheck::Entitlement,
        HardCheck::AdministratorCeiling,
        HardCheck::Protocol,
        HardCheck::Platform,
        HardCheck::RuntimeConfinement,
    ]
    .into_iter()
    .map(|check| (check, CheckStatus::Passed))
    .collect();
    let decision = evaluate_update(
        installed,
        candidate,
        &UpdatePolicies {
            package_default: policy,
            plugins: BTreeMap::new(),
        },
        ReleaseRelation::Upgrade,
        &checks,
    );
    if !decision.permits_automatic_update() && policy != UpdatePolicy::OnlyManualUpdate {
        assert_eq!(
            decision.subjects[0].blockers,
            vec![UpdateBlocker::CapabilitiesChanged]
        );
    }
    decision.permits_automatic_update()
}

#[test]
fn an_update_that_adds_an_intent_form_stays_pending_until_approved() {
    let widened = r#"{ "intents": [
        { "form": "session.open-popup", "scope": { "sessions": "viewed" }, "required": true },
        { "form": "account.switch", "scope": { "sessions": "viewed" }, "required": true } ] }"#;
    let (installed, candidate) = revisions(POPUP_VIEWED, widened);
    assert!(!decide(
        &installed,
        &candidate,
        UpdatePolicy::OnlyManualUpdate
    ));
    assert!(!decide(
        &installed,
        &candidate,
        UpdatePolicy::AutoUpdateOnlyWithTheSameCapabilities
    ));
    assert!(decide(
        &installed,
        &candidate,
        UpdatePolicy::AutoUpdateAlways
    ));
}

#[test]
fn an_update_that_widens_an_intent_scope_stays_pending_and_an_equal_one_installs() {
    let any = r#"{ "sessions": ["read"], "intents": [
        { "form": "session.open-popup", "scope": { "sessions": "any" }, "required": true } ] }"#;
    let (installed, candidate) = revisions(POPUP_VIEWED, any);
    assert!(!decide(
        &installed,
        &candidate,
        UpdatePolicy::AutoUpdateOnlyWithTheSameCapabilities
    ));
    // The control: the same requests (only the reason differs) install.
    let same = r#"{ "intents": [
        { "form": "session.open-popup", "scope": { "sessions": "viewed" }, "required": true,
          "reason": "Reworded" } ] }"#;
    let (installed, candidate) = revisions(POPUP_VIEWED, same);
    assert!(decide(
        &installed,
        &candidate,
        UpdatePolicy::AutoUpdateOnlyWithTheSameCapabilities
    ));
}
