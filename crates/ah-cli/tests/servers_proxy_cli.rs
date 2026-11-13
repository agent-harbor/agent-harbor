// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print progress (Logging Guidelines).
#![allow(clippy::disallowed_methods)]
#![cfg(unix)]

//! `ah servers proxy ...` (remote LLM proxy milestone M3,
//! `milestones/2026-10-16-Remote-LLM-Proxy.milestones.org`) end to end: the
//! real `ah` binary against the real server.
//!
//! # Mocks
//!
//! None. The server is the real `ah-rest-server` running in-process on a
//! loopback port (`RestHarness`, real database) with an API key configured;
//! every command runs the real `ah` binary, which resolves a
//! `[servers.home]` catalog entry (URL + `api_key_file`) from its `AH_HOME`
//! config through the shared server resolution (`server_access`). The server's answers are
//! checked over real HTTP with the minted service token (introspection and
//! the registration push a proxy makes).

use ah_process_output::ReliableOutput;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;

use ah_rest_server::ServerConfig;
use ah_rest_server::config::{AcpConfig, DeploymentMode};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use serde_json::{Value, json};

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-cli-servers-proxy-logs");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        let file = std::fs::File::create(&path).expect("log file");
        Self { path, file }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        use std::io::Write as _;
        let _ = writeln!(self.file, "{}", text.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

struct Cli {
    ah_home: PathBuf,
}

impl Cli {
    fn run(&self, log: &mut TestLog, args: &[&str]) -> Output {
        let output = Command::new(env!("CARGO_BIN_EXE_ah"))
            .args(args)
            .env("AH_HOME", &self.ah_home)
            .env_remove("AH_API_KEY")
            .stdin(Stdio::null())
            .reliable_output()
            .expect("run ah");
        log.line(format!(
            "ah {args:?}: {} stdout={} stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
        output
    }

    fn json(&self, log: &mut TestLog, args: &[&str]) -> Value {
        let mut argv = vec!["--json"];
        argv.extend_from_slice(args);
        let output = self.run(log, &argv);
        assert!(
            output.status.success(),
            "ah {args:?} must succeed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).expect("JSON output")
    }
}

fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path).expect("stat").permissions().mode() & 0o777
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn servers_proxy_cli_issues_lists_revokes_and_mints_service_token() {
    let mut log = TestLog::new("servers_proxy_cli_issues_lists_revokes_and_mints_service_token");
    let api_key = format!("cli-owner-key-{}", uuid::Uuid::new_v4().simple());
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        api_key: Some(api_key.clone()),
        api_keys: Some(HashMap::new()),
        deployment_mode: DeploymentMode::SingleUser,
        enable_cors: true,
        acp: AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("acp addr"),
            ..AcpConfig::default()
        },
        ..ServerConfig::default()
    };
    let harness = RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await;
    let base = harness.rest_url.clone();

    let work = tempfile::tempdir().expect("tempdir");
    let ah_home = work.path().join("ah-home");
    std::fs::create_dir_all(&ah_home).expect("ah home");
    let key_file = work.path().join("server.apikey");
    std::fs::write(&key_file, &api_key).expect("key file");
    std::fs::write(
        ah_home.join("config.toml"),
        format!(
            "[servers.home]\nurl = \"{base}\"\nauth_mode = \"api_key\"\napi_key_file = \"{}\"\nenabled = true\n\n[enrollment]\nstate-dir = \"{}\"\n",
            key_file.display(),
            // This host's device id derives from the machine id; its fallback
            // file lives under the enrollment state directory, kept in the
            // test's own directory.
            work.path().join("enrollment-state").display()
        ),
    )
    .expect("catalog");
    let cli = Cli { ah_home };

    // Service token into a 0600 file; the value is not printed.
    let service_file = work.path().join("proxy-service-token");
    let out = cli.run(
        &mut log,
        &[
            "servers",
            "proxy",
            "--server",
            "home",
            "service-token",
            "mint",
            "--name",
            "proxy-1",
            "--output",
            service_file.to_str().expect("utf8"),
        ],
    );
    assert!(
        out.status.success(),
        "mint: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let service = std::fs::read_to_string(&service_file)
        .expect("service token")
        .trim()
        .to_string();
    assert!(service.starts_with("ahps_"));
    assert_eq!(mode(&service_file), 0o600);
    assert!(
        !String::from_utf8_lossy(&out.stdout).contains(&service),
        "not printed with --output"
    );
    // An existing file is never replaced.
    let again = cli.run(
        &mut log,
        &[
            "servers",
            "proxy",
            "--server",
            "home",
            "service-token",
            "mint",
            "--name",
            "proxy-2",
            "--output",
            service_file.to_str().expect("utf8"),
        ],
    );
    assert!(!again.status.success(), "an existing token file is refused");
    assert_eq!(
        std::fs::read_to_string(&service_file).expect("read").trim(),
        service
    );

    let http = reqwest::Client::new();
    let introspect = |token: String| {
        let http = http.clone();
        let base = base.clone();
        let service = service.clone();
        async move {
            let response = http
                .post(format!("{base}/api/v1/llm-proxy/tokens/introspect"))
                .header("authorization", format!("Bearer {service}"))
                .json(&json!({"token": token}))
                .send()
                .await
                .expect("introspect");
            assert_eq!(response.status().as_u16(), 200);
            response.json::<Value>().await.expect("introspection JSON")
        }
    };

    // Register a device into a token file, then once more with the token on
    // stdout (--json), selecting the server by URL.
    let device = uuid::Uuid::new_v4().simple().to_string();
    let device_file = work.path().join("device-token");
    let registered = cli.json(
        &mut log,
        &[
            "servers",
            "proxy",
            "--server",
            "home",
            "register",
            "--device-id",
            &device,
            "--label",
            "laptop",
            "--output",
            device_file.to_str().expect("utf8"),
        ],
    );
    assert!(
        registered.get("token").is_none(),
        "the value stays in the file"
    );
    assert_eq!(registered["device_id"], device.as_str());
    let first_token =
        std::fs::read_to_string(&device_file).expect("device token").trim().to_string();
    assert!(first_token.starts_with("ahpx_"));
    assert_eq!(mode(&device_file), 0o600);
    let second = cli.json(
        &mut log,
        &[
            "servers",
            "proxy",
            "--server",
            &base,
            "register",
            "--device-id",
            &device,
        ],
    );
    let second_token = second["token"].as_str().expect("token").to_string();
    for token in [&first_token, &second_token] {
        let answer = introspect(token.clone()).await;
        assert_eq!(answer["active"], true, "{answer}");
        assert_eq!(answer["device_id"], device.as_str());
    }

    // This host's own device id when none is given: 32 hex, stable.
    let own_a = cli.json(
        &mut log,
        &["servers", "proxy", "--server", "home", "register"],
    );
    let own_b = cli.json(
        &mut log,
        &["servers", "proxy", "--server", "home", "register"],
    );
    let own_device = own_a["device_id"].as_str().expect("device id").to_string();
    assert_eq!(own_device.len(), 32);
    assert!(own_device.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(own_b["device_id"], own_device.as_str());

    // List: never a value.
    let listed = cli.run(
        &mut log,
        &[
            "--json",
            "servers",
            "proxy",
            "--server",
            "home",
            "tokens",
            "list",
            "--device-id",
            &device,
        ],
    );
    assert!(listed.status.success());
    let listed_text = String::from_utf8_lossy(&listed.stdout).to_string();
    for token in [&first_token, &second_token, &service] {
        assert!(
            !listed_text.contains(token.as_str()),
            "a token value was listed"
        );
    }
    let listed: Value = serde_json::from_str(&listed_text).expect("list JSON");
    assert_eq!(listed["tokens"].as_array().expect("tokens").len(), 2);
    let table = cli.run(
        &mut log,
        &[
            "servers", "proxy", "--server", "home", "tokens", "list", "--kind", "service",
        ],
    );
    assert!(String::from_utf8_lossy(&table.stdout).contains("proxy-1"));

    // Account Limits AL17: `--scope account-limits:write` mints the token the
    // remote proxy reports limit windows with; the scope is listed, an
    // unknown scope is refused before the server is called, and only the
    // scoped token may post observations.
    let scoped = cli.json(
        &mut log,
        &[
            "servers",
            "proxy",
            "--server",
            "home",
            "service-token",
            "mint",
            "--name",
            "proxy-limits",
            "--scope",
            "account-limits:write",
        ],
    );
    let scoped_token = scoped["token"].as_str().expect("scoped token").to_string();
    let scoped_id = scoped["token_id"].as_str().expect("scoped token id").to_string();
    let services = cli.json(
        &mut log,
        &[
            "servers", "proxy", "--server", "home", "tokens", "list", "--kind", "service",
        ],
    );
    let scopes_of = |id: &str| -> Vec<Value> {
        services["tokens"]
            .as_array()
            .expect("tokens")
            .iter()
            .find(|token| token["token_id"] == id)
            .and_then(|token| token["scopes"].as_array().cloned())
            .unwrap_or_default()
    };
    assert_eq!(scopes_of(&scoped_id), vec![json!("account-limits:write")]);
    let unknown_scope = cli.run(
        &mut log,
        &[
            "servers",
            "proxy",
            "--server",
            "home",
            "service-token",
            "mint",
            "--name",
            "proxy-admin",
            "--scope",
            "admin",
        ],
    );
    assert!(
        !unknown_scope.status.success(),
        "an unknown scope is refused"
    );
    let empty_batch =
        json!({"sent_at_ms": chrono::Utc::now().timestamp_millis(), "observations": []});
    for (token, expected) in [(&scoped_token, 200), (&service, 403)] {
        let status = reqwest::Client::new()
            .post(format!("{base}/api/v1/account-limits/observations:batch"))
            .header("authorization", format!("Bearer {token}"))
            .json(&empty_batch)
            .send()
            .await
            .expect("post a batch")
            .status()
            .as_u16();
        assert_eq!(status, expected, "a batch with the service token");
    }

    // Revoke one token.
    let second_id = second["token_id"].as_str().expect("token id");
    let revoked = cli.json(
        &mut log,
        &[
            "servers", "proxy", "--server", "home", "tokens", "revoke", second_id,
        ],
    );
    assert_eq!(revoked["active"], false);
    assert_eq!(introspect(second_token.clone()).await["reason"], "revoked");
    assert_eq!(introspect(first_token.clone()).await["active"], true);

    // Revoke the device: its tokens stop and it cannot register until allowed.
    let state = cli.json(
        &mut log,
        &[
            "servers", "proxy", "--server", "home", "devices", "revoke", &device, "--reason",
            "lost",
        ],
    );
    assert_eq!(state["revoked"], true);
    assert_eq!(state["tokens_revoked"], 1);
    assert_eq!(introspect(first_token.clone()).await["reason"], "revoked");
    let refused = cli.run(
        &mut log,
        &[
            "servers",
            "proxy",
            "--server",
            "home",
            "register",
            "--device-id",
            &device,
        ],
    );
    assert!(
        !refused.status.success(),
        "a revoked device cannot register"
    );
    assert!(String::from_utf8_lossy(&refused.stderr).contains("llm_proxy_device_revoked"));
    cli.json(
        &mut log,
        &[
            "servers", "proxy", "--server", "home", "devices", "allow", &device,
        ],
    );
    let allowed = cli.json(
        &mut log,
        &[
            "servers",
            "proxy",
            "--server",
            "home",
            "register",
            "--device-id",
            &device,
        ],
    );
    assert_eq!(
        introspect(allowed["token"].as_str().expect("token").to_string()).await["active"],
        true
    );

    // Status: nothing registered yet, then the proxy's push.
    let missing = cli.run(
        &mut log,
        &["servers", "proxy", "--server", "home", "status"],
    );
    assert!(!missing.status.success(), "no registration yet");
    let sha = "ab".repeat(32);
    let pushed = http
        .put(format!("{base}/api/v1/llm-proxy/registration"))
        .header("authorization", format!("Bearer {service}"))
        .json(&json!({
            "url": "https://proxy.example.com:18443",
            "sha256": sha,
            "not_after": "2036-10-17T00:00:00Z",
            "rotated_at": "2026-10-17T00:00:00Z",
            "name_constraints": {"permitted_dns": ["api.anthropic.com"]}
        }))
        .send()
        .await
        .expect("push");
    assert_eq!(pushed.status().as_u16(), 200);
    let status = cli.json(
        &mut log,
        &["servers", "proxy", "--server", "home", "status"],
    );
    assert_eq!(status["sha256"], sha.as_str());
    assert_eq!(status["url"], "https://proxy.example.com:18443");

    // The custody fields of the proxy's store: JSON as pushed, and one
    // human line per held login (names and states only).
    let device = "0a1b2c3d4e5f60718293a4b5c6d7e8f9";
    let fingerprint = "cd".repeat(32);
    let pushed = http
        .put(format!("{base}/api/v1/llm-proxy/registration"))
        .header("authorization", format!("Bearer {service}"))
        .json(&json!({
            "url": "https://proxy.example.com:18443",
            "sha256": sha,
            "not_after": "2036-10-17T00:00:00Z",
            "rotated_at": "2026-10-17T00:00:00Z",
            "name_constraints": {"permitted_dns": ["api.anthropic.com"]},
            "vault_device": device,
            "vault_fingerprint": fingerprint,
            "held_accounts": [{
                "agent": "codex", "account": "work", "holder_device": device,
                "since": "2026-10-22T09:00:00Z", "state": "needs_login",
                "state_changed_at": "2026-10-22T10:00:00Z"
            }]
        }))
        .send()
        .await
        .expect("push custody");
    assert_eq!(pushed.status().as_u16(), 200);
    let status = cli.json(
        &mut log,
        &["servers", "proxy", "--server", "home", "status"],
    );
    assert_eq!(status["vault_device"], device);
    assert_eq!(status["vault_fingerprint"], fingerprint.as_str());
    assert_eq!(status["held_accounts"][0]["state"], "needs_login");
    let human = cli.run(
        &mut log,
        &["servers", "proxy", "--server", "home", "status"],
    );
    assert!(human.status.success());
    let text = String::from_utf8_lossy(&human.stdout);
    assert!(text.contains(&format!("vault_device: {device}")), "{text}");
    assert!(
        text.contains(&format!("vault:        {fingerprint}")),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "held:         codex:work on {device} since 2026-10-22T09:00:00+00:00"
        )),
        "{text}"
    );
    assert!(
        text.contains("needs_login (since 2026-10-22T10:00:00+00:00)"),
        "{text}"
    );

    // Without a credential the command refuses before calling the server.
    std::fs::write(
        cli.ah_home.join("config.toml"),
        "[servers.bare]\nurl = \"http://127.0.0.1:9\"\nauth_mode = \"header\"\nenabled = true\n",
    )
    .expect("catalog");
    let bare = cli.run(
        &mut log,
        &["servers", "proxy", "--server", "bare", "tokens", "list"],
    );
    assert!(!bare.status.success());
    assert!(String::from_utf8_lossy(&bare.stderr).contains("no credential"));
    harness.shutdown();
}
