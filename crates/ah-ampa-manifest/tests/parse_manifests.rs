// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the AMPA manifest parser.
//!
//! These exercise the public surface from outside the crate so the
//! re-exports double as proof the visibility is correct.  The
//! verification entries listed in `AMPA-v1.1.milestones.org` for E.1
//! map directly to the test functions here:
//!
//! - `ampa_v1_manifest_still_parses` — a v1.0 manifest (Slack example
//!   from spec §8.1) round-trips through the v1.1 parser.
//! - `ampa_v1_1_manifest_parses_with_ui_automation_class` — the
//!   v1.1 Mastodon example from spec §8.5 parses; all v1.1 fields
//!   land on the expected values.
//! - `adapter_class_default_is_api_native` — defaulting matches the
//!   spec's "Hosts that do not understand them treat them as
//!   defaults" guarantee.
//! - `required_executor_features_round_trip` — a non-empty
//!   constraint list round-trips through JSON without loss.
//! - `unknown_capability_field_warns_but_parses` — manifests with
//!   future capability fields parse, emit a warning, and preserve
//!   the field in `AdapterCapabilities::extras` (forward-compat).

use ah_ampa_manifest::{
    AdapterCapabilities, AdapterClass, AdapterManifest, AttributeConstraintWire, AuthModel,
    BodyFormat, ConversationUnit, ExpectedVolume, InboundTransport, ManifestParseError,
    MentionResolution, ParseWarning, RespawnPolicy, SchemaVersion, SecretSource,
    SessionPersistence, ThreadingSupport, Transport, WebhookSignatureScheme,
    v1_1_capability_field_names,
};
use ah_domain_types::{AttributeConstraint, FeatureName, RequiredFeature};
use semver::VersionReq;
use serde_json::json;

const SLACK_V1: &str = include_str!("fixtures/slack_v1.json");
const MASTODON_UI_V1_1: &str = include_str!("fixtures/mastodon_ui_v1_1.json");

#[test]
fn ampa_v1_manifest_still_parses() {
    let (manifest, warnings) =
        AdapterManifest::parse_json_str(SLACK_V1).expect("v1 Slack manifest parses");

    // Top-level fields land as expected.
    assert_eq!(manifest.schema_version, SchemaVersion::V1);
    assert_eq!(manifest.name, "ah-adapter-slack");
    assert_eq!(manifest.channel_type, "slack");
    assert_eq!(manifest.version, "1.0.0");
    assert_eq!(
        manifest.binary,
        "/usr/local/lib/ah-adapters/slack/ah-adapter-slack"
    );
    assert_eq!(manifest.args, vec!["serve", "--stdio"]);
    match &manifest.transport {
        Transport::StdioJsonRpc { framing } => assert_eq!(framing, "newline_delimited"),
        other => panic!("expected StdioJsonRpc transport, got {other:?}"),
    }

    // v1 capability fields populated.
    let c = &manifest.capabilities;
    assert_eq!(c.conversation_unit, ConversationUnit::SlidingWindow);
    assert_eq!(c.body_format, BodyFormat::SlackBlockKit);
    match &c.mention_resolution {
        MentionResolution::StructuredField { field_path } => {
            assert_eq!(field_path, "authorizations.0.user_id");
        }
        other => panic!("unexpected mention_resolution: {other:?}"),
    }
    match &c.auth_model {
        AuthModel::OauthWithRefresh { scopes } => {
            assert!(scopes.contains(&"chat:write".to_string()));
        }
        other => panic!("unexpected auth_model: {other:?}"),
    }
    match &c.webhook_signature_scheme {
        WebhookSignatureScheme::HmacSha256 {
            header,
            secret_source,
        } => {
            assert_eq!(header, "X-Slack-Signature");
            assert_eq!(*secret_source, SecretSource::OrgInstall);
        }
        other => panic!("unexpected webhook_signature_scheme: {other:?}"),
    }
    assert_eq!(c.recommended_inbound_transport, InboundTransport::Webhook);
    assert!(matches!(
        c.attention_capability,
        ah_ampa_manifest::AttentionCapability::FullReadActOnMention
    ));
    assert_eq!(c.supports_threading, ThreadingSupport::FlatReplies);
    assert!(c.supports_attachments);
    assert!(!c.supports_voice);
    assert!(c.delivery_id_header.is_none());

    // v1.1 fields defaulted (spec §7.1).
    assert_eq!(c.adapter_class, AdapterClass::ApiNative);
    assert!(c.required_executor_features.is_empty());
    assert!(!c.requires_browser_profile);
    assert!(!c.requires_desktop_session);
    assert!(!c.requires_human_bootstrap);
    assert!(!c.may_request_human_attention);
    assert_eq!(c.session_persistence, SessionPersistence::TokensInInstall);
    assert_eq!(c.expected_volume, ExpectedVolume::ModerateSupport);
    assert!(c.terms_of_service_url.is_none());

    // Non-capability blocks.
    assert_eq!(manifest.install_form_schema.fields.len(), 4);
    assert_eq!(manifest.custom_tools.len(), 1);
    assert_eq!(manifest.custom_tools[0].name, "slack_post_block_kit_picker");
    assert_eq!(manifest.custom_tools[0].namespace, "slack");
    assert!(manifest.common_tools_opt_in.contains(&"search_messages".to_string()));
    assert_eq!(manifest.security.sandbox, "seccomp");
    assert_eq!(manifest.security.filesystem_access, "scratch_tmpdir");
    assert_eq!(manifest.security.network_access, "outbound_only");
    assert!(manifest.process_lifecycle.per_install_session);
    assert_eq!(manifest.process_lifecycle.max_concurrent_sessions, 100);
    assert_eq!(
        manifest.process_lifecycle.respawn_policy,
        RespawnPolicy::OnCrash
    );
    assert_eq!(manifest.minimum_host_version, "0.1.0");

    // Convenience helpers reflect the v1 defaults.
    assert!(!c.has_executor_constraints());
    assert!(!c.requires_install_binding());
    assert!(!c.is_ui_automation());

    // No parse warnings for a clean v1 manifest.
    assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
}

#[test]
fn ampa_v1_1_manifest_parses_with_ui_automation_class() {
    let (manifest, warnings) =
        AdapterManifest::parse_json_str(MASTODON_UI_V1_1).expect("v1.1 Mastodon manifest parses");

    assert_eq!(manifest.schema_version, SchemaVersion::V1_1);
    assert_eq!(manifest.name, "ah-adapter-mastodon-ui");
    assert_eq!(manifest.channel_type, "mastodon");

    // protocol_versions array carries `1` and `1.1`.
    assert_eq!(manifest.protocol_versions.len(), 2);
    assert_eq!(manifest.protocol_versions[0].as_u64(), Some(1));
    // 1.1 is a JSON number; check it parses as 1.1.
    assert_eq!(manifest.protocol_versions[1].as_f64(), Some(1.1));

    let c = &manifest.capabilities;

    // v1.1 fields all populated per spec §8.5.
    assert_eq!(c.adapter_class, AdapterClass::UiAutomation);
    assert!(!c.required_executor_features.is_empty());
    let rf = &c.required_executor_features[0];
    assert_eq!(rf.name.as_str(), "browser.automation");
    assert!(rf.version_req.matches(&semver::Version::parse("1.5.0").unwrap()));
    assert!(!rf.version_req.matches(&semver::Version::parse("0.9.0").unwrap()));
    assert_eq!(rf.attribute_constraints.len(), 1);
    match &rf.attribute_constraints[0] {
        AttributeConstraint::Contains { key, value } => {
            assert_eq!(key, "engines");
            assert_eq!(value, &json!("chromium"));
        }
        other => panic!("expected Contains constraint, got {other:?}"),
    }
    assert!(c.requires_browser_profile);
    assert!(!c.requires_desktop_session);
    assert!(c.requires_human_bootstrap);
    assert!(c.may_request_human_attention);
    assert_eq!(c.session_persistence, SessionPersistence::CookiesInProfile);
    assert_eq!(c.expected_volume, ExpectedVolume::LowMarketing);
    assert_eq!(
        c.terms_of_service_url.as_deref(),
        Some("https://docs.joinmastodon.org/user/acceptable-use/")
    );

    // Convenience helpers reflect the UI-automation shape.
    assert!(c.has_executor_constraints());
    assert!(c.requires_install_binding());
    assert!(c.is_ui_automation());

    // Install-form schema carries the agent_browser_profile_ref field.
    let abp = manifest
        .install_form_schema
        .fields
        .iter()
        .find(|f| f.name == "agent_browser_profile_id")
        .expect("agent_browser_profile_id field present");
    assert_eq!(abp.field_type, "agent_browser_profile_ref");
    assert!(abp.required);

    // Security profile is the VM-class default §7.2 calls for.
    assert_eq!(manifest.security.sandbox, "vm_required");

    // No parse warnings — the manifest fully populates the v1.1
    // capability set, declares ToS, and requires a binding.
    assert!(
        warnings.is_empty(),
        "unexpected warnings for fully-populated v1.1 manifest: {warnings:?}"
    );
}

#[test]
fn adapter_class_default_is_api_native() {
    // Default lands per spec §7.1 ("Hosts that do not understand them
    // treat them as defaults (adapter_class = api_native, ...)").
    assert_eq!(AdapterClass::default(), AdapterClass::ApiNative);
    assert_eq!(
        SessionPersistence::default(),
        SessionPersistence::TokensInInstall
    );
    assert_eq!(ExpectedVolume::default(), ExpectedVolume::ModerateSupport);

    // Verify the JSON wire form of the default.
    let s = serde_json::to_string(&AdapterClass::default()).unwrap();
    assert_eq!(s, "\"api_native\"");

    // The v1 manifest fixture defaults match.
    let (m, _) = AdapterManifest::parse_json_str(SLACK_V1).unwrap();
    assert_eq!(m.capabilities.adapter_class, AdapterClass::ApiNative);
}

#[test]
fn required_executor_features_round_trip() {
    // Build a RequiredFeature from scratch + round-trip it through
    // the JSON capability block.
    let req = RequiredFeature {
        name: FeatureName::new("messaging.imessage").unwrap(),
        version_req: VersionReq::parse(">=1.0, <2.0").unwrap(),
        attribute_constraints: vec![
            AttributeConstraint::Equals {
                key: "host_os".to_string(),
                value: json!("macos"),
            },
            AttributeConstraint::OneOf {
                key: "macos_version".to_string(),
                values: vec![json!("14"), json!("15")],
            },
            AttributeConstraint::Contains {
                key: "frameworks".to_string(),
                value: json!("Messages.framework"),
            },
        ],
        scope_required: None,
    };

    // Construct a minimal manifest carrying this requirement.
    let json_input = format!(
        r#"{{
            "schema_version": "ampa-manifest/v1.1",
            "name": "ah-adapter-imessage",
            "channel_type": "imessage",
            "version": "0.1.0",
            "protocol_versions": [1, 1.1],
            "binary": "/x",
            "transport": {{ "kind": "stdio_json_rpc", "framing": "newline_delimited" }},
            "capabilities": {{
                "conversation_unit": "sliding_window",
                "body_format": "plain_text",
                "mention_resolution": {{ "kind": "addressed" }},
                "auth_model": {{ "kind": "credentials" }},
                "webhook_signature_scheme": {{ "kind": "none" }},
                "recommended_inbound_transport": "gateway_ws",
                "attention_capability": {{ "kind": "full_read_act_on_mention" }},
                "supports_threading": "flat_replies",
                "adapter_class": "ui_automation",
                "required_executor_features": [{features}],
                "requires_desktop_session": true,
                "may_request_human_attention": true,
                "session_persistence": "passwordstore_with_unlock",
                "expected_volume": "low_marketing",
                "terms_of_service_url": "https://example.com/tos"
            }},
            "install_form_schema": {{ "fields": [] }},
            "security": {{ "sandbox": "vm_required", "filesystem_access": "configured_paths", "network_access": "outbound_only" }},
            "process_lifecycle": {{ "per_install_session": true, "max_concurrent_sessions": 1, "respawn_policy": "on_crash" }},
            "minimum_host_version": "0.0.0"
        }}"#,
        features = serde_json::to_string(&req).unwrap()
    );

    let (manifest, warnings) = AdapterManifest::parse_json_str(&json_input).unwrap();
    assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
    assert_eq!(manifest.capabilities.required_executor_features.len(), 1);
    assert_eq!(manifest.capabilities.required_executor_features[0], req);

    // Round-trip back to JSON and re-parse — bit-identical structurally.
    let serialized = serde_json::to_string(&manifest).unwrap();
    let (re_manifest, re_warnings) = AdapterManifest::parse_json_str(&serialized).unwrap();
    assert!(
        re_warnings.is_empty(),
        "unexpected re-parse warnings: {re_warnings:?}"
    );
    assert_eq!(
        re_manifest, manifest,
        "round-trip preserves the full manifest"
    );
}

#[test]
fn unknown_capability_field_warns_but_parses() {
    // A v1.2 capability the v1.1 parser does not know about must
    // round-trip via the extras bag + emit a warning.
    let s = r#"{
        "schema_version": "ampa-manifest/v1.1",
        "name": "ah-adapter-future",
        "channel_type": "future",
        "version": "0.1.0",
        "protocol_versions": [1, 1.1, 1.2],
        "binary": "/x",
        "transport": { "kind": "stdio_json_rpc", "framing": "newline_delimited" },
        "capabilities": {
            "conversation_unit": "sliding_window",
            "body_format": "plain_text",
            "mention_resolution": { "kind": "addressed" },
            "auth_model": { "kind": "bot_token" },
            "webhook_signature_scheme": { "kind": "none" },
            "recommended_inbound_transport": "webhook",
            "attention_capability": { "kind": "full_read_act_on_mention" },
            "supports_threading": "none",
            "future_capability_xyz": "some_value",
            "another_unknown_one": { "nested": 42 }
        },
        "install_form_schema": { "fields": [] },
        "security": { "sandbox": "none", "filesystem_access": "none", "network_access": "none" },
        "process_lifecycle": { "per_install_session": true, "max_concurrent_sessions": 1, "respawn_policy": "on_crash" },
        "minimum_host_version": "0.0.0"
    }"#;

    let (manifest, warnings) = AdapterManifest::parse_json_str(s).unwrap();

    // Parse succeeded; unknown fields landed in extras (sorted).
    assert_eq!(manifest.capabilities.extras.len(), 2);
    assert!(manifest.capabilities.extras.contains_key("another_unknown_one"));
    assert!(manifest.capabilities.extras.contains_key("future_capability_xyz"));
    assert_eq!(
        manifest.capabilities.extras["future_capability_xyz"],
        json!("some_value")
    );
    assert_eq!(
        manifest.capabilities.extras["another_unknown_one"],
        json!({"nested": 42})
    );

    // Warning emitted listing the unknown fields, sorted.
    let cap_warning = warnings
        .iter()
        .find_map(|w| match w {
            ParseWarning::UnknownCapabilityFields(names) => Some(names.clone()),
            _ => None,
        })
        .expect("UnknownCapabilityFields warning present");
    assert_eq!(
        cap_warning,
        vec![
            "another_unknown_one".to_string(),
            "future_capability_xyz".to_string()
        ]
    );

    // Round-trip preserves the unknown fields (operators can inspect
    // them in the loaded manifest and forward them to a future host
    // version without rewriting the file).
    let serialized = serde_json::to_string(&manifest).unwrap();
    assert!(serialized.contains("future_capability_xyz"));
    assert!(serialized.contains("another_unknown_one"));

    let (re_manifest, _) = AdapterManifest::parse_json_str(&serialized).unwrap();
    assert_eq!(
        re_manifest.capabilities.extras["future_capability_xyz"],
        json!("some_value")
    );
}

#[test]
fn unsupported_schema_version_rejected_with_structured_error() {
    let s = r#"{
        "schema_version": "ampa-manifest/v2.0",
        "name": "x",
        "channel_type": "x",
        "version": "1.0.0",
        "protocol_versions": [2],
        "binary": "/x",
        "transport": { "kind": "stdio_json_rpc", "framing": "newline_delimited" },
        "capabilities": {
            "conversation_unit": "sliding_window",
            "body_format": "plain_text",
            "mention_resolution": { "kind": "addressed" },
            "auth_model": { "kind": "bot_token" },
            "webhook_signature_scheme": { "kind": "none" },
            "recommended_inbound_transport": "webhook",
            "attention_capability": { "kind": "full_read_act_on_mention" },
            "supports_threading": "none"
        },
        "install_form_schema": { "fields": [] },
        "security": { "sandbox": "none", "filesystem_access": "none", "network_access": "none" },
        "process_lifecycle": { "per_install_session": true, "max_concurrent_sessions": 1, "respawn_policy": "on_crash" },
        "minimum_host_version": "0.0.0"
    }"#;
    let err = AdapterManifest::parse_json_str(s).unwrap_err();
    match err {
        ManifestParseError::UnsupportedSchemaVersion(v) => assert_eq!(v, "ampa-manifest/v2.0"),
        other => panic!("expected UnsupportedSchemaVersion, got {other:?}"),
    }
}

#[test]
fn ui_automation_without_tos_emits_compliance_warning() {
    // §7.2 demands the host gate the install flow on ToS ack.  The
    // parser surfaces the missing URL as a warning so operators can
    // flag the manifest before it ever ships.
    let s = r#"{
        "schema_version": "ampa-manifest/v1.1",
        "name": "ah-adapter-mystery",
        "channel_type": "mystery",
        "version": "0.1.0",
        "protocol_versions": [1, 1.1],
        "binary": "/x",
        "transport": { "kind": "stdio_json_rpc", "framing": "newline_delimited" },
        "capabilities": {
            "conversation_unit": "sliding_window",
            "body_format": "plain_text",
            "mention_resolution": { "kind": "addressed" },
            "auth_model": { "kind": "credentials" },
            "webhook_signature_scheme": { "kind": "none" },
            "recommended_inbound_transport": "gateway_ws",
            "attention_capability": { "kind": "full_read_act_on_mention" },
            "supports_threading": "flat_replies",
            "adapter_class": "ui_automation",
            "requires_browser_profile": true,
            "may_request_human_attention": true,
            "session_persistence": "cookies_in_profile",
            "expected_volume": "low_marketing"
        },
        "install_form_schema": { "fields": [] },
        "security": { "sandbox": "vm_required", "filesystem_access": "configured_paths", "network_access": "outbound_only" },
        "process_lifecycle": { "per_install_session": true, "max_concurrent_sessions": 1, "respawn_policy": "on_crash" },
        "minimum_host_version": "0.0.0"
    }"#;
    let (_, warnings) = AdapterManifest::parse_json_str(s).unwrap();
    assert!(
        warnings.contains(&ParseWarning::UiAutomationMissingTos),
        "expected UiAutomationMissingTos warning, got {warnings:?}"
    );
}

#[test]
fn ui_automation_without_binding_requirement_warns() {
    // §7.2: UI-automation drives `ah browser` or `ah desktop`.  A
    // manifest declaring neither requires_browser_profile nor
    // requires_desktop_session is almost certainly mis-authored.
    let s = r#"{
        "schema_version": "ampa-manifest/v1.1",
        "name": "ah-adapter-bare-ui",
        "channel_type": "bare",
        "version": "0.1.0",
        "protocol_versions": [1, 1.1],
        "binary": "/x",
        "transport": { "kind": "stdio_json_rpc", "framing": "newline_delimited" },
        "capabilities": {
            "conversation_unit": "sliding_window",
            "body_format": "plain_text",
            "mention_resolution": { "kind": "addressed" },
            "auth_model": { "kind": "credentials" },
            "webhook_signature_scheme": { "kind": "none" },
            "recommended_inbound_transport": "gateway_ws",
            "attention_capability": { "kind": "full_read_act_on_mention" },
            "supports_threading": "flat_replies",
            "adapter_class": "ui_automation",
            "may_request_human_attention": true,
            "session_persistence": "passwordstore_with_unlock",
            "expected_volume": "low_marketing",
            "terms_of_service_url": "https://example.com/tos"
        },
        "install_form_schema": { "fields": [] },
        "security": { "sandbox": "vm_required", "filesystem_access": "configured_paths", "network_access": "outbound_only" },
        "process_lifecycle": { "per_install_session": true, "max_concurrent_sessions": 1, "respawn_policy": "on_crash" },
        "minimum_host_version": "0.0.0"
    }"#;
    let (_, warnings) = AdapterManifest::parse_json_str(s).unwrap();
    assert!(
        warnings.contains(&ParseWarning::UiAutomationWithoutBindingRequirement),
        "expected UiAutomationWithoutBindingRequirement warning, got {warnings:?}"
    );
}

#[test]
fn v1_1_capability_field_names_match_spec_table() {
    // §7.1 lists 9 capability additions; verify the exposed
    // enumeration matches.
    let names = v1_1_capability_field_names();
    let expected: Vec<&str> = vec![
        "adapter_class",
        "expected_volume",
        "may_request_human_attention",
        "required_executor_features",
        "requires_browser_profile",
        "requires_desktop_session",
        "requires_human_bootstrap",
        "session_persistence",
        "terms_of_service_url",
    ];
    let got: Vec<&str> = names.to_vec();
    assert_eq!(got, expected);
}

#[test]
fn capabilities_helpers_reflect_v1_defaults() {
    // Default AdapterCapabilities reports the v1 shape (no executor
    // constraints, no binding required, not ui_automation).  This
    // doubles as a Default-impl coverage check.
    let caps = AdapterCapabilities {
        channel_type: None,
        conversation_unit: ConversationUnit::SlidingWindow,
        body_format: BodyFormat::PlainText,
        mention_resolution: MentionResolution::Addressed,
        auth_model: AuthModel::BotToken,
        webhook_signature_scheme: WebhookSignatureScheme::None,
        recommended_inbound_transport: InboundTransport::Webhook,
        attention_capability: ah_ampa_manifest::AttentionCapability::FullReadActOnMention,
        supports_threading: ThreadingSupport::None,
        supports_attachments: false,
        supports_voice: false,
        delivery_id_header: None,
        adapter_class: AdapterClass::default(),
        required_executor_features: Vec::new(),
        requires_browser_profile: false,
        requires_desktop_session: false,
        requires_human_bootstrap: false,
        may_request_human_attention: false,
        session_persistence: SessionPersistence::default(),
        expected_volume: ExpectedVolume::default(),
        terms_of_service_url: None,
        extras: Default::default(),
    };
    assert!(!caps.has_executor_constraints());
    assert!(!caps.requires_install_binding());
    assert!(!caps.is_ui_automation());
}

// Re-export pattern check: the public surface must include the
// AttributeConstraint type from ah_domain_types so adapter authors
// constructing manifests programmatically don't have to add a separate
// dep.  AttributeConstraintWire is the parser-local alias proving the
// type is re-exported; we also touch it here to assert the alias name
// stays in scope.
#[allow(dead_code)]
fn _assert_attribute_constraint_is_reexported(_: AttributeConstraintWire) {}
