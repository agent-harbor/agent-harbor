// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The rules by which a legacy `[[server]]` entry reads as a
//! `[servers.<name>]` catalog entry (`specs/Configuration.md` § "Connected
//! Server Catalog"): which entries alias, which name wins, what an entry with
//! no `auth_mode` reads as, and that a malformed document is left to its
//! consumer. The end-to-end load is config-core's
//! `test_legacy_server_array_aliases_to_servers_catalog`.

use ah_config_types::server::{
    ServerAuthMode, alias_legacy_server_array, legacy_server_entry, parse_servers_catalog,
};
use serde_json::json;
use std::io::Write;

/// A unique log per test; its path is printed only when the test fails.
struct TestLog {
    file: std::fs::File,
    path: std::path::PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let (file, path) = tempfile::Builder::new()
            .prefix(&format!("{name}-"))
            .suffix(".log")
            .tempfile()
            .expect("create unique log")
            .keep()
            .expect("retain log");
        Self { file, path }
    }

    fn record(&mut self, what: impl std::fmt::Display) {
        let _ = writeln!(self.file, "{what}");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = self.file.metadata().map(|meta| meta.len()).unwrap_or_default();
            let _ = writeln!(
                std::io::stderr(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// `name` becomes the key and leaves the table; the other keys stay as they
/// are, and no `auth_mode` is added: the catalog read infers one.
#[test]
fn legacy_entry_reads_as_the_keyed_table() {
    let mut log = TestLog::new("legacy_entry_reads_as_the_keyed_table");
    let cases = [
        (
            json!({"name": "a", "url": "https://a.example"}),
            json!({"url": "https://a.example"}),
        ),
        (
            json!({"name": "a", "url": "https://a.example", "api-key-file": "/k"}),
            json!({"url": "https://a.example", "api-key-file": "/k"}),
        ),
        (
            json!({"name": "a", "url": "https://a.example", "auth-mode": "oauth2"}),
            json!({"url": "https://a.example", "auth-mode": "oauth2"}),
        ),
        (
            json!({"name": "a", "url": "https://a.example", "auth_mode": "header", "api_key": "k", "enabled": false}),
            json!({"url": "https://a.example", "auth_mode": "header", "api_key": "k", "enabled": false}),
        ),
    ];
    for (entry, expected) in cases {
        let (name, body) = legacy_server_entry(&entry).expect("keyable");
        log.record(format!(
            "{entry} -> {name} {}",
            serde_json::Value::Object(body.clone())
        ));
        assert_eq!(name, "a");
        assert_eq!(serde_json::Value::Object(body), expected, "{entry}");
    }
}

/// Any catalog entry, keyed or legacy, that sets no `auth_mode` reads as the
/// mode `ah servers add` records for the same keys: `api_key` with an
/// `api_key` or an `api_key_file` (either spelling), `header` otherwise. A
/// mode the entry sets is kept.
#[test]
fn an_entry_without_an_auth_mode_reads_as_the_inferred_one() {
    let mut log = TestLog::new("an_entry_without_an_auth_mode_reads_as_the_inferred_one");
    for (keys, expected) in [
        ("", ServerAuthMode::Header),
        ("api_key = \"k\"\n", ServerAuthMode::ApiKey),
        ("api-key = \"k\"\n", ServerAuthMode::ApiKey),
        ("api_key_file = \"/k\"\n", ServerAuthMode::ApiKey),
        ("api-key-file = \"/k\"\n", ServerAuthMode::ApiKey),
        (
            "auth_mode = \"oauth2\"\napi_key = \"k\"\n",
            ServerAuthMode::Oauth2,
        ),
        (
            "auth-mode = \"header\"\napi_key_file = \"/k\"\n",
            ServerAuthMode::Header,
        ),
    ] {
        for body in [
            format!("[servers.a]\nurl = \"https://a.example\"\n{keys}"),
            format!("[[server]]\nname = \"a\"\nurl = \"https://a.example\"\n{keys}"),
        ] {
            let catalog = parse_servers_catalog(&body).expect("parses");
            log.record(format!("{body:?} -> {:?}", catalog["a"].auth_mode));
            assert_eq!(catalog["a"].auth_mode, expected, "{body}");
        }
    }
}

/// An entry with no name, a blank name, a non-string name, no URL or a
/// non-string URL, or one that is not a table, cannot be keyed.
#[test]
fn an_entry_without_a_name_or_url_is_not_keyable() {
    let mut log = TestLog::new("an_entry_without_a_name_or_url_is_not_keyable");
    for entry in [
        json!({"url": "https://a.example"}),
        json!({"name": "", "url": "https://a.example"}),
        json!({"name": "  ", "url": "https://a.example"}),
        json!({"name": 7, "url": "https://a.example"}),
        json!({"name": "a"}),
        json!({"name": "a", "url": null}),
        json!({"name": "a", "url": 7}),
        json!("a"),
        json!(["a", "https://a.example"]),
    ] {
        log.record(&entry);
        assert!(legacy_server_entry(&entry).is_none(), "{entry}");
    }
}

/// In a document: aliased entries move into `servers`; the keyed table and
/// the first legacy entry of a name win; the rest stay under `server`, which
/// goes away when it is left empty.
#[test]
fn a_document_moves_its_legacy_entries_into_the_catalog() {
    let mut log = TestLog::new("a_document_moves_its_legacy_entries_into_the_catalog");
    let mut document = json!({
        "remote-server": "a",
        "server": [
            {"name": "a", "url": "https://a.example"},
            {"name": "b", "url": "https://legacy-b.example"},
            {"name": "a", "url": "https://second-a.example"},
            {"url": "https://nameless.example"},
        ],
        "servers": {"b": {"url": "https://b.example", "auth_mode": "oauth2"}},
    });
    alias_legacy_server_array(&mut document);
    log.record(&document);
    assert_eq!(
        document["servers"],
        json!({
            "a": {"url": "https://a.example"},
            "b": {"url": "https://b.example", "auth_mode": "oauth2"},
        })
    );
    assert_eq!(
        document["server"],
        json!([
            {"name": "b", "url": "https://legacy-b.example"},
            {"name": "a", "url": "https://second-a.example"},
            {"url": "https://nameless.example"},
        ])
    );
    assert_eq!(document["remote-server"], "a");

    let mut only_legacy = json!({"server": [{"name": "a", "url": "https://a.example"}]});
    alias_legacy_server_array(&mut only_legacy);
    log.record(&only_legacy);
    assert_eq!(
        only_legacy,
        json!({"servers": {"a": {"url": "https://a.example"}}})
    );
}

/// A document with nothing to alias, or a malformed `server` / `servers`, is
/// left exactly as it is, for its consumer (the schema, the catalog parser)
/// to judge.
#[test]
fn a_document_with_nothing_to_alias_is_left_alone() {
    let mut log = TestLog::new("a_document_with_nothing_to_alias_is_left_alone");
    for document in [
        json!({}),
        json!("not a table"),
        json!({"servers": {"a": {"url": "https://a.example", "auth_mode": "header"}}}),
        json!({"server": []}),
        json!({"server": [{"url": "https://nameless.example"}]}),
        json!({"server": {"name": "a", "url": "https://a.example"}}),
        json!({"server": [{"name": "a", "url": "https://a.example"}], "servers": "oops"}),
        json!({"server": [{"name": "a", "url": "https://a.example"}], "servers": ["oops"]}),
    ] {
        let mut aliased = document.clone();
        alias_legacy_server_array(&mut aliased);
        log.record(&aliased);
        assert_eq!(aliased, document);
    }
}

/// The catalog parser reads the same entries the layer alias does.
#[test]
fn the_catalog_parser_reads_legacy_entries_by_the_same_rules() {
    let mut log = TestLog::new("the_catalog_parser_reads_legacy_entries_by_the_same_rules");
    let body = "[[server]]\nname = \"a\"\nurl = \"https://a.example\"\n\n\
                [[server]]\nname = \"b\"\nurl = \"https://legacy-b.example\"\n\n\
                [[server]]\nname = \"a\"\nurl = \"https://second-a.example\"\n\n\
                [[server]]\nurl = \"https://nameless.example\"\n\n\
                [[server]]\nname = \"k\"\nurl = \"https://k.example\"\napi-key-file = \"/k\"\n\n\
                [servers.b]\nurl = \"https://b.example\"\nauth_mode = \"oauth2\"\n";
    let catalog = parse_servers_catalog(body).expect("parses");
    log.record(format!("{catalog:?}"));
    assert_eq!(catalog.keys().collect::<Vec<_>>(), ["a", "b", "k"]);
    assert_eq!(catalog["a"].url, "https://a.example");
    assert_eq!(catalog["a"].auth_mode, ServerAuthMode::Header);
    assert!(catalog["a"].enabled);
    assert_eq!(catalog["b"].url, "https://b.example");
    assert_eq!(catalog["b"].auth_mode, ServerAuthMode::Oauth2);
    assert_eq!(catalog["k"].auth_mode, ServerAuthMode::ApiKey);
    assert_eq!(
        catalog["k"].api_key_file.as_deref(),
        Some(std::path::Path::new("/k"))
    );

    // A `server` that is not an array of tables is not the legacy catalog.
    let catalog = parse_servers_catalog("server = \"https://a.example\"\n").expect("parses");
    assert!(catalog.is_empty());
}

/// A legacy entry whose fields are malformed fails the catalog as a malformed
/// keyed entry does, naming the entry by position and never quoting a value.
#[test]
fn a_malformed_legacy_entry_is_refused_without_quoting_it() {
    let mut log = TestLog::new("a_malformed_legacy_entry_is_refused_without_quoting_it");
    let secret = "sk-proj-legacyfixture-0123456789abcdef";
    for body in [
        format!(
            "[[server]]\nname = \"a\"\nurl = \"https://a.example\"\nauth_mode = \"{secret}\"\n"
        ),
        format!(
            "[[server]]\nname = \"ok\"\nurl = \"https://ok.example\"\n\n\
             [[server]]\nname = \"a\"\nurl = \"https://a.example\"\nenabled = \"{secret}\"\n"
        ),
    ] {
        let error = parse_servers_catalog(&body).expect_err("malformed legacy entry must fail");
        log.record(&error);
        assert!(error.contains("failed to parse servers catalog"), "{error}");
        assert!(error.contains("legacy [[server]] entry"), "{error}");
        assert!(!error.contains(secret), "the diagnostic quoted a value");
    }
}
