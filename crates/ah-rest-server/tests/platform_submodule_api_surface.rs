// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_process_output::ReliableOutput;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use ah_auth::AuthorizeParams;
use ah_platform_api::front_door::{
    self, DEFAULT_CANONICAL_ORIGIN, FrontDoorConfig, FrontDoorDecision, HostKind,
};
use axum::http::{HeaderMap, HeaderValue, Method, Uri, header};

#[test]
fn platform_submodule_api_surface_stays_in_sync() {
    let mut log = TestLog::new("platform-submodule-api-surface-stays-in-sync");
    log.write_line("checking platform API surface used by top-level AH crates");

    assert_platform_flake_input_matches_submodule(&mut log);

    let signing_key = front_door::derive_signing_key(b"agent-harbor-platform-sync-regression");
    assert_ne!(
        signing_key,
        [0u8; 32],
        "front-door signing key derivation must remain wired; {}",
        log.failure_hint()
    );

    let config = FrontDoorConfig::production(DEFAULT_CANONICAL_ORIGIN.to_string(), signing_key)
        .with_marketing_root("https://get.agent-harbor.test/");

    assert_eq!(
        front_door::classify_host("agent-harbor.dev"),
        Some(HostKind::Alias),
        "front-door host classification changed unexpectedly; {}",
        log.failure_hint()
    );

    let mut headers = HeaderMap::new();
    headers.insert(
        header::HOST,
        HeaderValue::from_static("www.agent-harbor.com"),
    );
    let uri: Uri = "/portal/sessions?from=alias".parse().expect("valid URI");
    let decision = front_door::decide(&config, &Method::GET, &uri, &headers);
    match decision {
        FrontDoorDecision::AliasRedirect { location } => {
            log.write_line(&format!("alias redirect location: {location}"));
            assert!(
                location.starts_with(DEFAULT_CANONICAL_ORIGIN),
                "alias redirect must target canonical origin; {}",
                log.failure_hint()
            );
            assert!(
                location.ends_with("/portal/sessions?from=alias"),
                "alias redirect must preserve allowlisted app path; {}",
                log.failure_hint()
            );
        }
        other => panic!(
            "alias host should redirect through the front-door layer, got {other:?}; {}",
            log.failure_hint()
        ),
    }

    let _router: axum::Router = front_door::front_door_layer(config.clone(), axum::Router::new());

    let authorize_params = AuthorizeParams {
        state: "csrf-state",
        code_challenge: Some("s256-code-challenge"),
        nonce: Some("oidc-nonce"),
    };
    assert_eq!(authorize_params.state, "csrf-state");
    assert_eq!(authorize_params.code_challenge, Some("s256-code-challenge"));
    assert_eq!(authorize_params.nonce, Some("oidc-nonce"));

    log.write_line("platform API surface check completed");
}

fn assert_platform_flake_input_matches_submodule(log: &mut TestLog) {
    let root = repo_root();
    let flake_lock_path = root.join("flake.lock");
    let flake_lock = fs::read_to_string(&flake_lock_path).unwrap_or_else(|err| {
        panic!(
            "read {} failed: {err}; {}",
            flake_lock_path.display(),
            log.failure_hint()
        )
    });
    let flake_lock: serde_json::Value = serde_json::from_str(&flake_lock).unwrap_or_else(|err| {
        panic!(
            "parse {} failed: {err}; {}",
            flake_lock_path.display(),
            log.failure_hint()
        )
    });
    let locked_rev = flake_lock
        .pointer("/nodes/platform/locked/rev")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_else(|| {
            panic!(
                "{} does not contain nodes.platform.locked.rev; {}",
                flake_lock_path.display(),
                log.failure_hint()
            )
        });
    let submodule_rev = platform_submodule_head(&root, log);

    log.write_line(&format!("platform flake input rev: {locked_rev}"));
    log.write_line(&format!("platform submodule HEAD: {submodule_rev}"));

    assert_eq!(
        locked_rev,
        submodule_rev,
        "platform flake input must match the platform submodule checkout because Nix package builds overlay platform crates from inputs.platform; {}",
        log.failure_hint()
    );
}

fn platform_submodule_head(root: &Path, log: &TestLog) -> String {
    let platform_dir = root.join("platform");
    let output = Command::new("git")
        .arg("-C")
        .arg(&platform_dir)
        .arg("rev-parse")
        .arg("HEAD")
        .reliable_output()
        .unwrap_or_else(|err| {
            panic!(
                "read platform submodule HEAD from {} failed: {err}; {}",
                platform_dir.display(),
                log.failure_hint()
            )
        });
    if !output.status.success() {
        panic!(
            "read platform submodule HEAD from {} failed with status {}; stderr: {}; {}",
            platform_dir.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim(),
            log.failure_hint()
        );
    }
    String::from_utf8(output.stdout)
        .unwrap_or_else(|err| {
            panic!(
                "platform submodule HEAD was not UTF-8: {err}; {}",
                log.failure_hint()
            )
        })
        .trim()
        .to_string()
}

struct TestLog {
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        let dir = repo_root()
            .join("target")
            .join("test-logs")
            .join("platform-submodule-api-surface");
        fs::create_dir_all(&dir).expect("create platform API surface log dir");
        let path = dir.join(format!("{name}-{stamp}.log"));
        fs::File::create(&path)
            .unwrap_or_else(|err| panic!("create log {} failed: {err}", path.display()));
        Self { path }
    }

    fn write_line(&mut self, line: &str) {
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(&self.path)
            .unwrap_or_else(|err| panic!("open log {} failed: {err}", self.path.display()));
        writeln!(file, "{line}")
            .unwrap_or_else(|err| panic!("write log {} failed: {err}", self.path.display()));
    }

    fn failure_hint(&self) -> String {
        let size = fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        format!("log file: {} ({size} bytes)", self.path.display())
    }
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("ah-rest-server crate should be under crates/")
        .to_path_buf()
}
