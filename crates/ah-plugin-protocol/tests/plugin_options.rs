// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Plugin options on the wire and at install (protocol 1.2, PF-AREQ2 in
//! `specs/Plugin-Framework.md` § Plugin Options): the `plugin/options`
//! notification round-trips through its typed params, a manifest's `options`
//! declaration is validated at install (unknown type, `secret-ref`, a default
//! invalid for its type, ...) naming the option, and the promotion monitor's
//! real manifest declares valid options.

mod common;

use ah_plugin_protocol::marketplace::{HostContract, InstallError, plan_install};
use ah_plugin_protocol::messages::{HelloParams, Message, PluginOptionsParams};
use ah_plugin_protocol::plugin_options::{
    OptionDeclError, PLUGIN_OPTIONS_METHOD, PluginOptionType, check_option_value, declared_options,
    repository_url_values,
};
use serde_json::{Value, json};
use std::path::PathBuf;

#[test]
fn plugin_options_golden_round_trips() {
    let golden = common::load_golden("plugin_options");
    let msg: Message = serde_json::from_value(golden.clone()).unwrap();
    assert_eq!(msg.method, PLUGIN_OPTIONS_METHOD);
    let params: PluginOptionsParams = msg.params_as().unwrap();
    assert_eq!(params.plugin, "promotion-monitor");
    assert_eq!(params.tenant, "t1");
    assert_eq!(params.options["refresh-interval"], json!("10m"));
    assert!(params.extra.is_empty(), "every golden field is typed");
    let back = serde_json::to_value(Message::notification(PLUGIN_OPTIONS_METHOD, &params)).unwrap();
    assert_eq!(back, golden);

    // A newer minor's extra field is preserved, not rejected.
    let mut newer = golden["params"].clone();
    newer["origin"] = json!("reload");
    let params: PluginOptionsParams = serde_json::from_value(newer.clone()).unwrap();
    assert_eq!(params.extra.get("origin"), Some(&json!("reload")));
    assert_eq!(serde_json::to_value(&params).unwrap(), newer);

    // Plugin, tenant and options are required.
    for field in ["plugin", "tenant", "options"] {
        let mut missing = golden["params"].clone();
        missing.as_object_mut().unwrap().remove(field);
        assert!(
            serde_json::from_value::<PluginOptionsParams>(missing).is_err(),
            "{field} is required"
        );
    }
}

#[test]
fn hello_options_golden_declares_valid_options() {
    let golden = common::load_golden("hello_options");
    let hello: HelloParams = serde_json::from_value(golden["params"].clone()).unwrap();
    let manifest = serde_json::to_value(&hello.plugins[0]).unwrap();
    let decls = declared_options("promotion-monitor", &manifest).expect("valid options");
    let types: Vec<_> = decls.iter().map(|d| (d.key.as_str(), d.option_type)).collect();
    assert_eq!(
        types,
        [
            ("refresh-interval", PluginOptionType::Duration),
            ("campaigns", PluginOptionType::Json)
        ]
    );
    assert_eq!(decls[0].default, Some(json!("5m")));
    // The campaign map's schema accepts the spec's example and refuses a
    // repository without an owner.
    let campaigns = &decls[1];
    let example = json!({
        "promote-gui-assert@promotions": ["metacraft-labs/GuiAssert", "metacraft-labs/TermAssert"]
    });
    assert_eq!(check_option_value(campaigns, &example), Ok(example.clone()));
    assert!(check_option_value(campaigns, &json!({ "s": ["GuiAssert"] })).is_err());
    // A value stored as a string holding JSON (as `--set` stores it) is parsed.
    assert_eq!(
        check_option_value(campaigns, &Value::String(example.to_string())),
        Ok(example)
    );
}

fn manifest_with(options: Value) -> Value {
    json!({ "id": "opts", "version": "0.1.0", "options": options })
}

/// Whether a rejection is the one a case expects.
type ExpectedRejection = fn(&OptionDeclError) -> bool;

#[test]
fn install_rejects_an_invalid_options_declaration_naming_the_option() {
    let host = HostContract::v1();
    let cases: Vec<(Value, ExpectedRejection)> = vec![
        (
            json!([{ "key": "k", "type": "float" }]),
            |e| matches!(e, OptionDeclError::UnknownType { key, found, .. } if key == "k" && found == "float"),
        ),
        (
            json!([{ "key": "token", "type": "secret-ref" }]),
            |e| matches!(e, OptionDeclError::SecretRef { key, .. } if key == "token"),
        ),
        (
            json!([{ "key": "k", "type": "duration", "default": "1h30m" }]),
            |e| matches!(e, OptionDeclError::InvalidDefault { key, .. } if key == "k"),
        ),
        (
            json!([{ "key": "k", "type": "duration", "default": 300 }]),
            |e| matches!(e, OptionDeclError::InvalidDefault { key, .. } if key == "k"),
        ),
        (
            json!([{ "key": "k", "type": "int", "default": "many" }]),
            |e| matches!(e, OptionDeclError::InvalidDefault { key, .. } if key == "k"),
        ),
        (
            json!([{ "key": "k", "type": "enum", "enum": ["a"], "default": "b" }]),
            |e| matches!(e, OptionDeclError::InvalidDefault { key, .. } if key == "k"),
        ),
        (
            json!([{ "key": "k", "type": "enum" }]),
            |e| matches!(e, OptionDeclError::EnumWithoutValues { key, .. } if key == "k"),
        ),
        (
            json!([{ "key": "k", "type": "json", "schema": { "type": "array" }, "default": {} }]),
            |e| matches!(e, OptionDeclError::InvalidDefault { key, .. } if key == "k"),
        ),
        (
            json!([{ "key": "k", "type": "json", "schema": { "type": 7 } }]),
            |e| matches!(e, OptionDeclError::InvalidSchema { key, .. } if key == "k"),
        ),
        (
            json!([{ "key": "k", "type": "string", "schema": {} }]),
            |e| matches!(e, OptionDeclError::SchemaOnNonJson { key, .. } if key == "k"),
        ),
        (
            json!([{ "key": "k", "type": "string" }, { "key": "k", "type": "int" }]),
            |e| matches!(e, OptionDeclError::DuplicateKey { key, .. } if key == "k"),
        ),
        (json!([{ "type": "string" }]), |e| {
            matches!(e, OptionDeclError::MissingKey { index: 0, .. })
        }),
        (json!({ "k": "string" }), |e| {
            matches!(e, OptionDeclError::NotAnArray { .. })
        }),
    ];
    for (options, expected) in cases {
        let manifest = manifest_with(options.clone());
        match plan_install(&host, &manifest) {
            Err(InstallError::InvalidOptions(error)) => {
                assert!(expected(&error), "{options}: unexpected {error:?}");
                assert!(error.to_string().contains("plugin `opts`"), "{error}");
            }
            other => panic!("{options}: expected an option rejection, got {other:?}"),
        }
    }
}

#[test]
fn install_accepts_every_type_with_a_valid_default() {
    let manifest = manifest_with(json!([
        { "key": "s", "type": "string", "default": "x", "label": "S", "description": "d" },
        { "key": "b", "type": "bool", "default": true },
        { "key": "n", "type": "int", "default": 3, "required": true },
        { "key": "e", "type": "enum", "enum": ["a", "b"], "default": "b" },
        { "key": "d", "type": "duration", "default": "45" },
        { "key": "j", "type": "json", "schema": { "type": "array" }, "default": [1] },
        { "key": "any", "type": "json" }
    ]));
    let plan = plan_install(&HostContract::v1(), &manifest).expect("valid options install");
    assert_eq!(plan.plugin_id, "opts");
    // A manifest without options installs as before.
    plan_install(
        &HostContract::v1(),
        &json!({ "id": "plain", "version": "0.1.0" }),
    )
    .expect("no options");
}

/// The promotion monitor's own manifest
/// (`js-libs/plugin-host/plugins/promotion-monitor/ah-plugin.json`) passes
/// install-time validation and declares the options PMON-M2 names.
#[test]
fn the_promotion_monitor_manifest_declares_valid_options() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../js-libs/plugin-host/plugins/promotion-monitor/ah-plugin.json");
    let manifest: Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("read manifest")).unwrap();
    plan_install(&HostContract::v1(), &manifest).expect("the monitor installs");
    let decls = declared_options("promotion-monitor", &manifest).unwrap();
    let by_key = |k: &str| decls.iter().find(|d| d.key == k).unwrap_or_else(|| panic!("{k}"));
    assert_eq!(
        by_key("refresh-interval").option_type,
        PluginOptionType::Duration
    );
    assert_eq!(by_key("refresh-interval").default, Some(json!("5m")));
    assert_eq!(by_key("campaigns").option_type, PluginOptionType::Json);
    assert_eq!(by_key("repos").option_type, PluginOptionType::Json);
    assert_eq!(
        by_key("pr-red-quiet").option_type,
        PluginOptionType::Duration
    );
    assert_eq!(by_key("pr-red-quiet").default, Some(json!("6h")));

    // PMON-M6: `repos` and `campaigns` take `owner/name` (and `repos` a bare
    // name) or a GitHub URL, in one list; only the URL alternative is marked
    // `format: repository-url`. A list mixing both is valid as a whole (the
    // format is not asserted), so existing `owner/name` configurations keep
    // working; the marked walk also yields the `owner/name` values (it
    // follows every `anyOf` branch), which have no canonical form and are
    // skipped by the core when it decides what the options name.
    let url = "https://github.com/metacraft-labs/GuiAssert";
    let repos = json!([url, "metacraft-labs/TermAssert", "nim-pty"]);
    assert_eq!(
        check_option_value(by_key("repos"), &repos),
        Ok(repos.clone())
    );
    assert_eq!(
        repository_url_values(by_key("repos"), &repos),
        [url, "metacraft-labs/TermAssert", "nim-pty"]
    );
    let campaigns = json!({ "promote@promotions": [url, "metacraft-labs/TermAssert"] });
    assert_eq!(
        check_option_value(by_key("campaigns"), &campaigns),
        Ok(campaigns.clone())
    );
    assert_eq!(
        repository_url_values(by_key("campaigns"), &campaigns),
        [url, "metacraft-labs/TermAssert"]
    );
    // Another forge's URL, or a bare name in the campaign map, is refused.
    for bad in [json!(["https://gitlab.com/a/b"]), json!(["not a repo"])] {
        assert!(check_option_value(by_key("repos"), &bad).is_err(), "{bad}");
    }
    assert!(check_option_value(by_key("campaigns"), &json!({ "s": ["GuiAssert"] })).is_err());
}
