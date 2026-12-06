// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M9d verification, "the link and the grant check" (the core's half): a
//! hosted plugin's intent is decided against the effective grant of the
//! Extension its organization installed it with.
//!
//! No mocks: a real Extension with a UI plugin that requests the popup intent
//! is published into a real signed registry, verified, and installed by the
//! real EX18 transaction into a file-backed owner layer classified as the
//! organization's owner grants record; the core's real `decide` reads it
//! through the real runtime grant broker, and the viewer's session comes from
//! the real plugin frame hub's kept opens. A granted popup of the viewer's own
//! session is delivered down that viewer's stream (the `viewed` path,
//! `specs/Intents.md` § Where the layer runs); one about another session needs
//! the `any` path: the origin daemon's registry delivers it, or it is `unavailable`.

#[path = "support/test_log.rs"]
mod test_log;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ah_extensions::capability::{
    CapabilityAccess, CapabilityEnvelope, CapabilityName, CapabilityScope, IntentSessionReach,
    PartType,
};
use ah_extensions::install::{FileFragmentStore, FragmentStore, InstallRequest};
use ah_extensions::update_policy::{CheckStatus, HardCheck};
use ah_extensions::{
    InstallError, PartGrant, PublisherIdentity, Registry, RegrantRequest, RepositoryNarrowing,
    RuntimeSupport, TrustedGrants, TrustedScope, install_verified_extension, load_extension,
    regrant_installed,
};
use ah_plugin_protocol::messages::INTENT_ERROR_NOT_GRANTED;
use ah_plugin_protocol::relay::VIEWER_INTENT_EVENT;
use ah_rest_server::plugin_frames::tui_event_is_for;
use ah_rest_server::plugin_frames::{ViewerOpenRecord, plugin_frame_hub};
use ah_rest_server::plugin_intent_grants::TenantIntentGrants;
use ah_rest_server::plugin_intents::{IntentLine, answer_viewed, decide};
use serde_json::json;

const PLUGIN: &str = "ci-status-panel";
const VIEWER: &str = "v-7d2c4f6a903f9c2a7e51b04d6c8a1e0b";
const VIEWED: &str = "01JDX7Q3VIEWED";
const OTHER: &str = "01JDX7Q3OTHERS";

fn popup(reach: IntentSessionReach) -> CapabilityAccess {
    CapabilityAccess::new(
        CapabilityName::IntentSessionOpenPopup,
        CapabilityScope::IntentSessions { sessions: reach },
    )
    .unwrap()
}

/// An Extension whose UI plugin requests the popup intent for `reach`.
fn extension(root: &Path, reach: &str) -> PathBuf {
    let dir = root.join("ci");
    std::fs::create_dir_all(dir.join("ci-status")).unwrap();
    std::fs::write(
        dir.join("extension.toml"),
        "name = \"ci\"\nversion = \"1.0.0\"\ndescription = \"CI status.\"\n\
         [[ui_plugins]]\npath = \"ci-status\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("ci-status/ah-plugin.json"),
        format!(
            r#"{{ "id": "{PLUGIN}", "version": "1.0.0", "main": "index.mjs",
                 "capabilities": {{ "sessions": ["read"], "intents": [
                   {{ "form": "session.open-popup", "scope": {{ "sessions": "{reach}" }},
                      "required": false, "reason": "Open the cost popup" }} ] }} }}"#
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join("ci-status/index.mjs"),
        "export function activate() {}\n",
    )
    .unwrap();
    dir
}

/// Install the Extension into a file-backed owner grants record, approving
/// what `approve` keeps of each part's requests.
fn install(
    root: &Path,
    reach: &str,
    approve: impl Fn(&CapabilityAccess) -> bool,
) -> (FileFragmentStore, PathBuf) {
    let source = extension(root, reach);
    let registry = Registry::new(root.join("registry"));
    let publisher = PublisherIdentity::from_seed("acme", [5; 32]);
    registry
        .publish(&load_extension(&source).unwrap(), &source, &publisher)
        .unwrap();
    let artifact = registry.verify("ci", "1.0.0").unwrap();
    let mut owner = TrustedGrants::empty(TrustedScope::org_owner_record());
    let mut runtime = RuntimeSupport::none();
    for envelope in artifact.part_envelopes().unwrap() {
        runtime = runtime.declare_supporting_all_of(&envelope);
        let approved: Vec<_> =
            envelope.requested().iter().filter(|a| approve(a)).cloned().collect();
        owner = owner.with_grant(
            PartGrant::new(envelope.subject().clone(), artifact.revision(), approved).unwrap(),
        );
    }
    let fragment = FileFragmentStore::new(root.join("owner-record.json"));
    let store_root = root.join("store");
    let checks: BTreeMap<_, _> =
        HardCheck::ALL.into_iter().map(|check| (check, CheckStatus::Passed)).collect();
    install_verified_extension(InstallRequest {
        artifact: &artifact,
        store_root: &store_root,
        fragment: &fragment,
        owner: &owner,
        admin: &TrustedGrants::empty(TrustedScope::of(config_core::Scope::DbOrg).unwrap()),
        repository: &RepositoryNarrowing::unrestricted(),
        runtime: &runtime,
        checks: &checks,
    })
    .unwrap();
    (fragment, store_root.join("ci"))
}

fn grants(fragment: &FileFragmentStore) -> TenantIntentGrants {
    TenantIntentGrants::from_documents(
        fragment.load().unwrap().fragment.document,
        json!({ "extensions": {} }),
    )
}

/// What the core answers `plugin`'s popup intent for `session`, sent for
/// `viewer`.
fn outcome(
    grants: &TenantIntentGrants,
    plugin: &str,
    session: &str,
    viewer: Option<&str>,
) -> String {
    outcome_logged(
        &mut test_log::TestLog::new("intent-outcome"),
        grants,
        plugin,
        session,
        viewer,
    )
}

fn outcome_logged(
    log: &mut test_log::TestLog,
    grants: &TenantIntentGrants,
    plugin: &str,
    session: &str,
    viewer: Option<&str>,
) -> String {
    let mut params = json!({
        "requestId": "p:t1:1",
        "plugin": plugin,
        "url": format!("agent-harbor://session/{session}/popup/cost"),
    });
    if let Some(viewer) = viewer {
        params["viewer"] = json!(viewer);
    }
    let line = decide(Some("tenant"), Some("t1"), &params, grants);
    log.record(format!("{params} -> {line:?}"));
    match line {
        IntentLine::Answer { result, .. } => {
            assert!(!result.ok, "a refused intent is not run");
            result.error.expect("a code").code
        }
        IntentLine::Deliver { .. } => "deliver".to_string(),
        IntentLine::DeliverSession { .. } => "deliver-session".to_string(),
        IntentLine::SwitchAccount { .. } => "switch".to_string(),
        IntentLine::Drop => "drop".to_string(),
    }
}

fn open_widget() {
    plugin_frame_hub().record_open(ViewerOpenRecord {
        contribution_id: format!("{PLUGIN}:cost"),
        viewer: VIEWER.to_string(),
        session: VIEWED.to_string(),
        view: "native-live".to_string(),
        box_w: 12,
        tenant: None,
    });
}

#[test]
fn a_linked_plugins_intent_is_decided_by_its_installed_grant() {
    open_widget();
    let tmp = tempfile::tempdir().unwrap();
    let (fragment, store_dir) = install(tmp.path(), "viewed", |_| true);
    let linked = grants(&fragment);

    // Granted for the session its viewer shows: the core decides to run it and
    // delivers it down the viewer's stream (the `viewed` path).
    assert_eq!(outcome(&linked, PLUGIN, VIEWED, Some(VIEWER)), "deliver");
    // A `viewed` grant does not cover another session, nor a session without
    // the viewer that shows it.
    assert_eq!(
        outcome(&linked, PLUGIN, OTHER, Some(VIEWER)),
        INTENT_ERROR_NOT_GRANTED
    );
    assert_eq!(
        outcome(&linked, PLUGIN, VIEWED, None),
        INTENT_ERROR_NOT_GRANTED
    );
    // The same plugin id staged with no installed Extension has no link.
    assert_eq!(
        outcome(
            &TenantIntentGrants::from_documents(json!({}), json!({})),
            PLUGIN,
            VIEWED,
            Some(VIEWER)
        ),
        INTENT_ERROR_NOT_GRANTED
    );
    // A plugin the install record does not name has no link.
    assert_eq!(
        outcome(&linked, "someone-else", VIEWED, Some(VIEWER)),
        INTENT_ERROR_NOT_GRANTED
    );

    // Revoking the grant refuses the next intent.
    let revoke = |current: &TrustedGrants,
                  _: &[CapabilityEnvelope]|
     -> Result<TrustedGrants, InstallError> {
        let mut next = TrustedGrants::empty(current.scope());
        for grant in current.grants().values() {
            let kept: Vec<_> = grant
                .approved()
                .iter()
                .filter(|access| **access != popup(IntentSessionReach::Viewed))
                .cloned()
                .collect();
            next = next.with_grant(PartGrant::new(
                grant.subject().clone(),
                grant.revision(),
                kept,
            )?);
        }
        Ok(next)
    };
    let mut runtime = RuntimeSupport::none();
    let envelopes = ah_extensions::installed_part_envelopes(
        &fragment.load().unwrap().fragment.document,
        "ci",
        &store_dir,
    )
    .unwrap()
    .0;
    for envelope in &envelopes {
        runtime = runtime.declare_supporting_all_of(envelope);
    }
    let parts = regrant_installed(RegrantRequest {
        extra: "ci",
        store_dir: &store_dir,
        fragment: &fragment,
        owner_scope: TrustedScope::org_owner_record(),
        change: &revoke,
        admin: &TrustedGrants::empty(TrustedScope::of(config_core::Scope::DbOrg).unwrap()),
        runtime: &runtime,
    })
    .unwrap();
    assert!(
        parts.iter().all(|part| part.part.part_type != PartType::UiPlugin
            || !part.effective.access().contains(&popup(IntentSessionReach::Viewed)))
    );
    assert_eq!(
        outcome(&grants(&fragment), PLUGIN, VIEWED, Some(VIEWER)),
        INTENT_ERROR_NOT_GRANTED,
        "a revoked grant refuses the next intent"
    );
}

#[test]
fn an_any_grant_covers_every_session() {
    open_widget();
    let tmp = tempfile::tempdir().unwrap();
    let (fragment, _) = install(tmp.path(), "any", |_| true);
    let linked = grants(&fragment);
    // The viewer's own session is the `viewed` path: delivered down the stream.
    assert_eq!(outcome(&linked, PLUGIN, VIEWED, Some(VIEWER)), "deliver");
    // Another session is the `any` path: sent to its origin daemon.
    assert_eq!(outcome(&linked, PLUGIN, OTHER, None), "deliver-session");
}

/// Negative control: the manifest declares the form, but the install approved
/// only the plugin's other requests.
#[test]
fn a_declared_form_without_an_approved_grant_is_refused() {
    open_widget();
    let tmp = tempfile::tempdir().unwrap();
    let (fragment, _) = install(tmp.path(), "viewed", |access| {
        access.name() != CapabilityName::IntentSessionOpenPopup
    });
    assert_eq!(
        outcome(&grants(&fragment), PLUGIN, VIEWED, Some(VIEWER)),
        INTENT_ERROR_NOT_GRANTED
    );
}

/// The `viewed` path, end to end on the real hub: a granted popup of the
/// viewer's own session is delivered to that viewer's stream and to no other
/// viewer's, and an intent about another session of the same grant waits for
/// the `any` path, so it is `unavailable`.
#[test]
fn a_granted_popup_reaches_the_viewer_that_showed_it_and_no_other() {
    open_widget();
    let tmp = tempfile::tempdir().unwrap();
    let (fragment, _) = install(tmp.path(), "viewed", |_| true);
    let linked = grants(&fragment);
    let mut viewer_stream = plugin_frame_hub().subscribe_tui_for_viewer("t1", Some(VIEWER)).1;

    let params = json!({
        "requestId": "p:t1:9",
        "plugin": PLUGIN,
        "url": format!("agent-harbor://session/{VIEWED}/popup/cost"),
        "viewer": VIEWER,
    });
    let IntentLine::Deliver {
        tenant,
        viewer,
        intent,
        result,
    } = decide(Some("tenant"), Some("t1"), &params, &linked)
    else {
        panic!("a granted popup of the viewer's own session is delivered");
    };
    assert_eq!((tenant.as_str(), viewer.as_str()), ("t1", VIEWER));
    assert!(answer_viewed(&tenant, &viewer, &intent, *result).ok);

    // The viewer's own stream receives the intent, addressed to it alone.
    let event = viewer_stream.try_recv().expect("the viewer's stream takes the intent");
    assert_eq!(event.event, VIEWER_INTENT_EVENT);
    let data: serde_json::Value = serde_json::from_str(&event.data).unwrap();
    assert_eq!(data["viewer"], VIEWER);
    assert_eq!(data["intent"], json!({ "kind": "popup", "popup": "cost" }));
    assert!(tui_event_is_for(&event, Some(VIEWER)));
    assert!(!tui_event_is_for(&event, Some("v-another-viewer")));

    // An intent about another session is the `any` path, to its origin daemon.
    let tmp_any = tempfile::tempdir().unwrap();
    let (other_fragment, _) = install(tmp_any.path(), "any", |_| true);
    let any = grants(&other_fragment);
    assert_eq!(
        outcome(&any, PLUGIN, OTHER, Some(VIEWER)),
        "deliver-session"
    );
}
