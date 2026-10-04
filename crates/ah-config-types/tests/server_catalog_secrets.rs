// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Catalog diagnostics reach daemon logs and config-reload HTTP responses.
//! Neither TOML source excerpts nor invalid values belong in those outputs.

use ah_config_types::server::parse_servers_catalog;
use std::io::Write;

struct TestLog {
    file: std::fs::File,
    path: std::path::PathBuf,
}

impl TestLog {
    fn new() -> Self {
        let (file, path) = tempfile::Builder::new()
            .prefix("server-catalog-secrets-")
            .suffix(".log")
            .tempfile()
            .expect("create unique log")
            .keep()
            .expect("retain log");
        Self { file, path }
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

#[test]
fn catalog_parse_errors_do_not_disclose_secrets_or_source_values() {
    let mut log = TestLog::new();
    for secret in [
        "sk-proj-reviewfixture-7c94f08cb49c4c5bb07974bf9179366a",
        "ghp_0123456789abcdefghijklmnopqrstuvwxyzABCD",
    ] {
        for body in [
            format!(
                "[servers.dev]\nurl = \"https://example.test\"\nauth_mode = \"api_key\"\napi_key = \"{secret}\" trailing-garbage\n"
            ),
            // Serde includes rejected enum values in its message even if the
            // source excerpt has been removed from the TOML error.
            format!("[servers.dev]\nurl = \"https://example.test\"\nauth_mode = \"{secret}\"\n"),
            "[servers.dev]\nurl = \"https://example.test\"\nauth_mode = \"header\"\nenabled = \"private-customer-context\"\n".to_string(),
        ] {
            let error = parse_servers_catalog(&body).expect_err("malformed catalog must fail");
            writeln!(log.file, "{error}").unwrap();
            assert!(
                !error.contains(secret),
                "catalog diagnostic disclosed credential data"
            );
            assert!(
                !error.contains("private-customer-context"),
                "catalog diagnostic disclosed source data"
            );
            assert!(error.contains("failed to parse servers catalog"));
        }
    }
    let valid = "[servers.dev]\nurl = \"https://example.test\"\nauth_mode = \"api_key\"\napi_key = \"preserve-stored-key\"\n";
    assert_eq!(
        parse_servers_catalog(valid).unwrap()["dev"].api_key.as_deref(),
        Some("preserve-stored-key")
    );
}
