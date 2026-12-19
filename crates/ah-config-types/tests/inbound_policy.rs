// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Inbound agent policy templates and `[[inbound_policy]]` entries
//! (`specs/Inbound-Agent-Policies.md` § "The template's fields"; milestone
//! Inbound-Agent-Policies M0).
//!
//! `specs/Schemas/inbound-agent-policy-template.schema.json` is the published
//! contract and `ah_config_types::inbound_policy::parse_template` the check
//! every writer runs. Each valid template must pass both and round-trip
//! unchanged; each refusal case is one fault, and both must refuse it, the
//! validator naming its field. The fault-free twin of every case passes both,
//! so a case cannot pass by refusing everything (the negative control).
//!
//! The entries are read by the real `config-core` loader from real files: a
//! user file's entries come through, typed; a repository file's are dropped by
//! scope and reported (`inbound_policy` is a host key, never chosen by a
//! repository); and an entry with an unknown template field refuses the file.
//!
//! # Mocks
//!
//! None.

use ah_config_types::inbound_policy::{
    Caps, CredentialKeyword, CredentialScope, DeliveryRights, InboundPolicyEntry,
    InboundPolicyMatch, InboundPolicyTemplate, ManagerInvolvement, built_in, built_in_policies,
    check_strengthening, fill_template, is_protected_built_in, parse_template, quarantine_template,
    validate_policy,
};
use serde_json::{Value, json};

fn schema() -> jsonschema::Validator {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../specs/Schemas/inbound-agent-policy-template.schema.json");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let value: Value = serde_json::from_str(&text).expect("schema is JSON");
    jsonschema::validator_for(&value).expect("schema compiles")
}

/// Templates both must accept.
fn valid() -> Vec<Value> {
    vec![
        json!({}),
        json!({
            "workspace": "none",
            "sandbox_profile": "vm",
            "executor_selector": {},
            "egress_policy": { "model_provider": true, "hosts": [] },
            "credential_scope": [],
            "consent_boundary": [],
            "delivery_rights": "reply_only",
            "caps": { "max_wall_clock_minutes": 15, "max_concurrent_per_source": 1, "max_budget_usd": 0.5, "max_ahr_mb": 64 },
            "manager_involvement": "triage"
        }),
        json!({
            "workspace": "ws-eng",
            "starting_point": "main-warm",
            "sandbox_profile": "third_party_native_minimal_v1",
            "executor_selector": { "pool": "quarantine", "tags": ["linux", "gpu"] },
            "egress_policy": { "model_provider": false, "hosts": ["api.example.com", "*.example.org", "localhost"] },
            "credential_scope": ["github-repo-token"],
            "consent_boundary": ["task.steer"],
            "delivery_rights": "merge",
            "manager_involvement": "direct"
        }),
        json!({
            "workspace": "bound",
            "workspace_access": "read_write",
            "starting_point": "workspace_default",
            "sandbox_profile": "workspace_default",
            "executor_selector": "workspace_default",
            "egress_policy": "workspace_default",
            "credential_scope": "workspace_default"
        }),
        json!({ "workspace_access": "read_only", "credential_scope": "install_grant" }),
    ]
}

/// `(what, faulty, corrected, field the validator names)`.
fn refusals() -> Vec<(&'static str, Value, Value, &'static str)> {
    vec![
        (
            "an unknown field",
            json!({"wrkspace": "none"}),
            json!({"workspace": "none"}),
            "wrkspace",
        ),
        (
            "an unknown key inside a field",
            json!({"caps": {"max_minutes": 5}}),
            json!({"caps": {"max_wall_clock_minutes": 5}}),
            "caps",
        ),
        (
            "the disabled sandbox",
            json!({"sandbox_profile": "disabled"}),
            json!({"sandbox_profile": "vm"}),
            "sandbox_profile",
        ),
        (
            "an empty sandbox name",
            json!({"sandbox_profile": " "}),
            json!({"sandbox_profile": "local"}),
            "sandbox_profile",
        ),
        (
            "a starting point without a workspace",
            json!({"workspace": "none", "starting_point": "main"}),
            json!({"workspace": "ws-1", "starting_point": "main"}),
            "starting_point",
        ),
        (
            "an unknown delivery right",
            json!({"delivery_rights": "publish"}),
            json!({"delivery_rights": "report"}),
            "delivery_rights",
        ),
        (
            "an unknown manager mode",
            json!({"manager_involvement": "maybe"}),
            json!({"manager_involvement": "direct"}),
            "manager_involvement",
        ),
        (
            "a zero cap",
            json!({"caps": {"max_concurrent_per_source": 0}}),
            json!({"caps": {"max_concurrent_per_source": 1}}),
            "caps.max_concurrent_per_source",
        ),
        (
            "a fractional cap",
            json!({"caps": {"max_ahr_mb": 1.5}}),
            json!({"caps": {"max_ahr_mb": 2}}),
            "caps",
        ),
        (
            "a zero budget",
            json!({"caps": {"max_budget_usd": 0}}),
            json!({"caps": {"max_budget_usd": 0.01}}),
            "caps.max_budget_usd",
        ),
        (
            "a negative budget",
            json!({"caps": {"max_budget_usd": -1}}),
            json!({"caps": {"max_budget_usd": 1}}),
            "caps.max_budget_usd",
        ),
        (
            "a host that is not a host",
            json!({"egress_policy": {"hosts": ["https://evil.example/x"]}}),
            json!({"egress_policy": {"hosts": ["evil.example"]}}),
            "egress_policy.hosts",
        ),
        (
            "a wildcard inside a host",
            json!({"egress_policy": {"hosts": ["api.*.example"]}}),
            json!({"egress_policy": {"hosts": ["*.example"]}}),
            "egress_policy.hosts",
        ),
        (
            "an empty credential name",
            json!({"credential_scope": [""]}),
            json!({"credential_scope": ["k"]}),
            "credential_scope",
        ),
        (
            "a credential scope that is not a list",
            json!({"credential_scope": "all"}),
            json!({"credential_scope": ["all"]}),
            "credential_scope",
        ),
        (
            "an empty tag",
            json!({"executor_selector": {"tags": [""]}}),
            json!({"executor_selector": {"tags": ["t"]}}),
            "executor_selector.tags",
        ),
        (
            "an unknown workspace access",
            json!({"workspace_access": "write"}),
            json!({"workspace_access": "read_write"}),
            "workspace_access",
        ),
        (
            "a keyword that is not workspace_default",
            json!({"executor_selector": "any"}),
            json!({"executor_selector": "workspace_default"}),
            "executor_selector",
        ),
        (
            "an egress keyword that is not workspace_default",
            json!({"egress_policy": "open"}),
            json!({"egress_policy": "workspace_default"}),
            "egress_policy",
        ),
        (
            "a template that is not an object",
            json!(["workspace"]),
            json!({}),
            "",
        ),
    ]
}

#[test]
fn inbound_policy_schema_roundtrip() {
    let schema = schema();
    for template in valid() {
        let errors: Vec<String> = schema.iter_errors(&template).map(|e| e.to_string()).collect();
        assert!(
            errors.is_empty(),
            "the schema refused {template}: {errors:?}"
        );
        let parsed = parse_template(&template)
            .unwrap_or_else(|e| panic!("the validator refused {template}: {e}"));
        assert_eq!(
            serde_json::to_value(&parsed).unwrap(),
            template,
            "round-trips unchanged"
        );
    }
    for (what, faulty, corrected, field) in refusals() {
        assert!(
            !schema.is_valid(&faulty),
            "the schema accepted {what}: {faulty}"
        );
        let refusal = parse_template(&faulty).expect_err(what);
        assert_eq!(refusal.field, field, "{what}: {refusal}");
        // Negative control: the same template without the fault passes both.
        assert!(
            schema.is_valid(&corrected),
            "the schema refused the corrected {what}: {corrected}"
        );
        parse_template(&corrected)
            .unwrap_or_else(|e| panic!("the validator refused the corrected {what}: {e}"));
    }
    // The ladder is ordered lowest first, as the clamp compares it.
    assert!(DeliveryRights::ReplyOnly < DeliveryRights::Report);
    assert!(DeliveryRights::Push < DeliveryRights::Merge);
}

struct Loaded {
    _dir: tempfile::TempDir,
    resolved: config_core::Resolved,
}

type LoadError = Box<dyn std::error::Error + Send + Sync>;

/// A user and a repository file, loaded as the CLI loads them (an invalid
/// file refused).
fn load(user: &str, repo: &str) -> Result<Loaded, LoadError> {
    let dir = tempfile::tempdir()?;
    let write = |name: &str, text: &str| -> std::io::Result<std::path::PathBuf> {
        let path = dir.path().join(name);
        std::fs::write(&path, text)?;
        Ok(path)
    };
    let paths = config_core::paths::Paths {
        system: write("system.toml", "")?,
        user: write("user.toml", user)?,
        repo: Some(write("repo.toml", repo)?),
        repo_user: None,
        cli_config: None,
    };
    let resolved = config_core::load_all_with_workspace_file(
        &paths,
        None,
        &[],
        None,
        config_core::FileLayerPolicy::RejectInvalid,
    )?;
    Ok(Loaded {
        _dir: dir,
        resolved,
    })
}

fn entries(loaded: &Loaded) -> Vec<InboundPolicyEntry> {
    match loaded.resolved.json.get("inbound_policy") {
        None => Vec::new(),
        Some(value) => serde_json::from_value(value.clone()).expect("entries are typed"),
    }
}

const USER_POLICIES: &str = r#"
[[inbound_policy]]
name = "support-email"
priority = 10
match = { channel_type = "email", binding_state = "unbound" }
template = { workspace = "none", sandbox_profile = "vm", delivery_rights = "reply_only" }

[[inbound_policy]]
name = "kitchen"
match = { channel_type = "voice", input_mode = "ambient", endpoint = "ep-kitchen" }
"#;

#[test]
fn inbound_policy_config_entries() {
    // A user file's entries come through, typed.
    let loaded = load(USER_POLICIES, "").expect("loads");
    let read = entries(&loaded);
    assert_eq!(
        read.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
        ["support-email", "kitchen"]
    );
    assert_eq!(read[0].priority, 10);
    assert_eq!(
        read[0].template.delivery_rights,
        Some(DeliveryRights::ReplyOnly)
    );
    assert_eq!(read[1].priority, 0, "priority defaults to 0");
    assert_eq!(read[1].matching.endpoint.as_deref(), Some("ep-kitchen"));
    assert_eq!(
        read[1].template,
        InboundPolicyTemplate::default(),
        "a template left out is empty"
    );
    for entry in &read {
        let value = serde_json::to_value(&entry.template).unwrap();
        parse_template(&value).expect("a loaded template passes the validator");
    }

    // A repository file's entries are dropped by scope and reported.
    let repo_policy = r#"
[[inbound_policy]]
name = "repo-wants-push"
template = { delivery_rights = "merge" }
"#;
    let loaded = load(USER_POLICIES, repo_policy).expect("loads");
    assert_eq!(
        entries(&loaded).len(),
        2,
        "the repository's entry is not taken"
    );
    assert!(
        entries(&loaded).iter().all(|e| e.name != "repo-wants-push"),
        "the repository's entry is not taken"
    );
    let refused: Vec<String> = loaded
        .resolved
        .provenance
        .scope_refusals
        .iter()
        .map(|r| r.key.clone())
        .collect();
    assert!(
        refused.iter().any(|key| key.starts_with("inbound_policy")),
        "the dropped entry is reported: {refused:?}"
    );
    // Negative control: without the repository entry nothing is refused.
    let loaded = load(USER_POLICIES, "").expect("loads");
    assert!(
        loaded
            .resolved
            .provenance
            .scope_refusals
            .iter()
            .all(|r| !r.key.starts_with("inbound_policy"))
    );

    // An unknown template field refuses the file.
    let typo = "[[inbound_policy]]\nname = \"x\"\ntemplate = { wrkspace = \"none\" }\n";
    assert!(
        load(typo, "").is_err(),
        "an unknown template field refuses the file"
    );
}

fn template(value: Value) -> InboundPolicyTemplate {
    parse_template(&value).unwrap_or_else(|e| panic!("{value}: {e}"))
}

/// The built-ins as the spec gives them (§ "The built-ins' values"), and the
/// strengthening rule for the two that cannot be deleted (§ "Strengthening").
/// Each refused weakening has an accepted twin that changes the same field the
/// other way, so the check cannot pass by refusing every edit.
#[test]
fn inbound_policy_built_ins_and_strengthening() {
    let schema = schema();
    let built_ins = built_in_policies();
    assert_eq!(
        built_ins.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
        [
            built_in::QUARANTINE,
            built_in::BOUND_CONVERSATION,
            built_in::TRUSTED_TASK,
            built_in::VOICE_AMBIENT,
            built_in::VOICE_EXPLICIT
        ]
    );
    for policy in &built_ins {
        assert_eq!(policy.priority, 0, "{}", policy.name);
        let value = serde_json::to_value(&policy.template).unwrap();
        let errors: Vec<String> = schema.iter_errors(&value).map(|e| e.to_string()).collect();
        assert!(
            errors.is_empty(),
            "{}: the schema refused {value}: {errors:?}",
            policy.name
        );
        validate_policy(&policy.matching, &policy.template)
            .unwrap_or_else(|e| panic!("{}: {e}", policy.name));
        // Every built-in names every field it can: filling it from
        // quarantine changes nothing.
        assert_eq!(
            fill_template(&policy.template, &quarantine_template()),
            policy.template,
            "{}",
            policy.name
        );
    }
    let by_name = |name: &str| built_ins.iter().find(|p| p.name == name).unwrap().clone();
    assert_eq!(
        by_name(built_in::QUARANTINE).template,
        quarantine_template()
    );
    assert_eq!(
        serde_json::to_value(quarantine_template()).unwrap(),
        json!({
            "workspace": "none",
            "workspace_access": "read_only",
            "sandbox_profile": "vm",
            "executor_selector": {},
            "egress_policy": { "model_provider": true, "hosts": [] },
            "credential_scope": [],
            "consent_boundary": [],
            "delivery_rights": "reply_only",
            "caps": { "max_wall_clock_minutes": 15, "max_concurrent_per_source": 1, "max_budget_usd": 0.5, "max_ahr_mb": 64 },
            "manager_involvement": "triage"
        })
    );
    assert_eq!(
        by_name(built_in::VOICE_EXPLICIT).template,
        by_name(built_in::TRUSTED_TASK).template
    );
    assert_eq!(
        by_name(built_in::VOICE_AMBIENT).template.caps,
        quarantine_template().caps
    );
    assert!(
        is_protected_built_in(built_in::QUARANTINE)
            && is_protected_built_in(built_in::VOICE_AMBIENT)
    );
    assert!(
        !is_protected_built_in(built_in::TRUSTED_TASK) && !is_protected_built_in("support-email")
    );

    // `install_grant` belongs to a voice policy only.
    let voice_ambient = by_name(built_in::VOICE_AMBIENT);
    let email = InboundPolicyMatch {
        channel_type: Some("email".to_string()),
        ..InboundPolicyMatch::default()
    };
    let refusal =
        validate_policy(&email, &voice_ambient.template).expect_err("install_grant outside voice");
    assert_eq!(refusal.field, "credential_scope");
    validate_policy(&voice_ambient.matching, &voice_ambient.template)
        .expect("the voice twin passes");

    // A field left out takes quarantine's value; workspace_access, read-only.
    let filled = fill_template(
        &template(json!({"delivery_rights": "report", "caps": {"max_ahr_mb": 8}})),
        &quarantine_template(),
    );
    assert_eq!(filled.workspace.as_deref(), Some("none"));
    assert_eq!(filled.delivery_rights, Some(DeliveryRights::Report));
    assert_eq!(
        filled.caps,
        Some(Caps {
            max_wall_clock_minutes: Some(15),
            max_concurrent_per_source: Some(1),
            max_budget_usd: Some(0.5),
            max_ahr_mb: Some(8)
        })
    );

    // Strengthening quarantine: `(field, weaker, no weaker)`, each an edit of
    // the shipped template.
    let quarantine = quarantine_template();
    let edit = |change: Value| {
        let mut value = serde_json::to_value(&quarantine).unwrap();
        for (key, field) in change.as_object().unwrap() {
            value[key] = field.clone();
        }
        template(value)
    };
    let check = |before: &InboundPolicyTemplate, after: &InboundPolicyTemplate| {
        check_strengthening(before, after, &quarantine_template())
    };
    check(&quarantine, &quarantine).expect("an unchanged template");
    for (field, weaker, stronger) in [
        (
            "workspace",
            json!({"workspace": "ws-1"}),
            json!({"workspace": "none"}),
        ),
        (
            "sandbox_profile",
            json!({"sandbox_profile": "local"}),
            json!({"sandbox_profile": "vm"}),
        ),
        (
            "egress_policy",
            json!({"egress_policy": {"model_provider": true, "hosts": ["api.example.com"]}}),
            json!({"egress_policy": {"model_provider": false, "hosts": []}}),
        ),
        (
            "egress_policy",
            json!({"egress_policy": "workspace_default"}),
            json!({"egress_policy": {"model_provider": false}}),
        ),
        (
            "credential_scope",
            json!({"credential_scope": ["github-token"]}),
            json!({"credential_scope": []}),
        ),
        (
            "consent_boundary",
            json!({"consent_boundary": ["task.steer"]}),
            json!({"consent_boundary": []}),
        ),
        (
            "delivery_rights",
            json!({"delivery_rights": "push"}),
            json!({"delivery_rights": "reply_only"}),
        ),
        (
            "manager_involvement",
            json!({"manager_involvement": "direct"}),
            json!({"manager_involvement": "triage"}),
        ),
        (
            "caps.max_wall_clock_minutes",
            json!({"caps": {"max_wall_clock_minutes": 16, "max_concurrent_per_source": 1, "max_budget_usd": 0.5, "max_ahr_mb": 64}}),
            json!({"caps": {"max_wall_clock_minutes": 5, "max_concurrent_per_source": 1, "max_budget_usd": 0.5, "max_ahr_mb": 64}}),
        ),
        (
            "caps.max_ahr_mb",
            json!({"caps": {"max_wall_clock_minutes": 15, "max_concurrent_per_source": 1, "max_budget_usd": 0.5}}),
            json!({"caps": {"max_wall_clock_minutes": 15, "max_concurrent_per_source": 1, "max_budget_usd": 0.5, "max_ahr_mb": 1}}),
        ),
        (
            "caps.max_budget_usd",
            json!({"caps": {"max_wall_clock_minutes": 15, "max_concurrent_per_source": 1, "max_budget_usd": 0.51, "max_ahr_mb": 64}}),
            json!({"caps": {"max_wall_clock_minutes": 15, "max_concurrent_per_source": 1, "max_budget_usd": 0.25, "max_ahr_mb": 64}}),
        ),
    ] {
        let refusal =
            check(&quarantine, &edit(weaker.clone())).expect_err(&format!("weaker: {weaker}"));
        assert_eq!(refusal.field, field, "{weaker}: {refusal}");
        check(&quarantine, &edit(stronger.clone()))
            .unwrap_or_else(|e| panic!("no weaker: {stronger}: {e}"));
    }

    // Strengthening voice-ambient: its keywords only stay or become `[]`,
    // and the sandbox climbs the ladder.
    let ambient = voice_ambient.template.clone();
    let edit_ambient = |change: Value| {
        let mut value = serde_json::to_value(&ambient).unwrap();
        for (key, field) in change.as_object().unwrap() {
            value[key] = field.clone();
        }
        template(value)
    };
    for (field, weaker, stronger) in [
        (
            "credential_scope",
            json!({"credential_scope": ["k"]}),
            json!({"credential_scope": []}),
        ),
        (
            "credential_scope",
            json!({"credential_scope": "workspace_default"}),
            json!({"credential_scope": "install_grant"}),
        ),
        (
            "sandbox_profile",
            json!({"sandbox_profile": "workspace_default"}),
            json!({"sandbox_profile": "devcontainer"}),
        ),
        (
            "sandbox_profile",
            json!({"sandbox_profile": "third_party_native_minimal_v1"}),
            json!({"sandbox_profile": "vm"}),
        ),
        (
            "workspace_access",
            json!({"workspace": "none", "workspace_access": "read_write"}),
            json!({"workspace_access": "read_only"}),
        ),
    ] {
        let refusal =
            check(&ambient, &edit_ambient(weaker.clone())).expect_err(&format!("weaker: {weaker}"));
        assert_eq!(refusal.field, field, "{weaker}: {refusal}");
        check(&ambient, &edit_ambient(stronger.clone()))
            .unwrap_or_else(|e| panic!("no weaker: {stronger}: {e}"));
    }
    // A field left out of the edit takes quarantine's value: dropping the
    // ambient sandbox makes it `vm`, dropping its grant makes it `[]`.
    let mut dropped = ambient.clone();
    dropped.sandbox_profile = None;
    dropped.credential_scope = None;
    check(&ambient, &dropped).expect("an inherited quarantine value is no weaker");
    assert_eq!(
        fill_template(&dropped, &quarantine_template()).credential_scope,
        Some(CredentialScope::Names(Vec::new()))
    );
    assert_ne!(
        ambient.credential_scope,
        Some(CredentialScope::Keyword(
            CredentialKeyword::WorkspaceDefault
        ))
    );
    assert_eq!(
        ambient.manager_involvement,
        Some(ManagerInvolvement::Direct)
    );
}
