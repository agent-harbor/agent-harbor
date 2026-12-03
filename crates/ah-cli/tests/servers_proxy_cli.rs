// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print progress (Logging Guidelines).
#![allow(clippy::disallowed_methods)]
#![cfg(unix)]

//! `ah servers proxy ...` (remote LLM proxy milestone M3,
//! `milestones/2026-10-16-Remote-LLM-Proxy.milestones.org`) end to end: the
//! real `ah` binary against the real server.
//!
//! The same file covers where `ah servers` keeps a server's API key
//! (`specs/Remote-Mode.md` RMODE-AREQ1): `ah servers add --api-key` stores it
//! in `keys/<name>.apikey` beside the user configuration and never inline, for
//! a plain and for a symlinked configuration; an inline key already in the
//! configuration is migrated by the next command that loads the catalog and
//! still authenticates against the server; and a read-only (dotfiles-managed)
//! configuration is left untouched, with a warning.
//!
//! # Mocks
//!
//! None. The server is the real `ah-rest-server` running in-process on a
//! loopback port (`RestHarness`, real database) with an API key configured;
//! every command runs the real `ah` binary, which resolves a
//! `[servers.home]` catalog entry (URL + `api_key_file`) from its `AH_HOME`
//! config through the shared server resolution (`server_access`). The server's answers are
//! checked over real HTTP with the minted service token (introspection and
//! the registration push a proxy makes). Every configuration lives in a
//! temporary `AH_HOME` (with `HOME` and `XDG_CONFIG_HOME` pointed into it too),
//! never the developer's own.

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
            // `HOME` and the XDG directories in the test's own tree too, as
            // `IsolatedCli` does: `AH_HOME` alone leaves every reader of the
            // user's home (credentials, agent logins) on the developer's.
            .env("HOME", self.home())
            .env("XDG_CONFIG_HOME", self.home().join(".config"))
            .env("XDG_DATA_HOME", self.home().join(".local/share"))
            .env("XDG_STATE_HOME", self.home().join(".local/state"))
            .env_remove("AH_API_KEY")
            .env_remove("AH_USER_CONFIG_LOCATION")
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

    /// The test's own `HOME`, beside `AH_HOME` in the test's directory.
    fn home(&self) -> PathBuf {
        let home = self.ah_home.with_file_name("home");
        std::fs::create_dir_all(home.join(".config")).expect("home");
        home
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

// ── RMODE-AREQ1: the API key goes to the key store, never inline ─────────

/// A `Cli` whose `AH_HOME`, `HOME` and `XDG_CONFIG_HOME` all lie in `work`,
/// so no command reads or writes the developer's own configuration.
struct IsolatedCli {
    ah_home: PathBuf,
    home: PathBuf,
}

impl IsolatedCli {
    fn new(work: &Path) -> Self {
        let ah_home = work.join("ah-home");
        let home = work.join("home");
        std::fs::create_dir_all(&ah_home).expect("ah home");
        std::fs::create_dir_all(home.join(".config")).expect("home");
        Self { ah_home, home }
    }

    fn config(&self) -> PathBuf {
        self.ah_home.join("config.toml")
    }

    fn run(&self, log: &mut TestLog, args: &[&str]) -> Output {
        let output = Command::new(env!("CARGO_BIN_EXE_ah"))
            .args(args)
            .env("AH_HOME", &self.ah_home)
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env_remove("AH_API_KEY")
            .env_remove("AH_USER_CONFIG_LOCATION")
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
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// `ah servers add --api-key` into a plain configuration and into one that is
/// a dotfiles symlink: in both, the configuration holds no key and its entry
/// names `keys/<name>.apikey` beside the configuration path (the link's
/// directory, not the target's), which holds the key with mode 0600 in a
/// 0700 directory.
#[test]
fn servers_add_api_key_never_writes_the_key_inline() {
    let mut log = TestLog::new("servers_add_api_key_never_writes_the_key_inline");
    let key = format!("add-key-{}", uuid::Uuid::new_v4().simple());

    for symlinked in [false, true] {
        let work = tempfile::tempdir().expect("tempdir");
        let cli = IsolatedCli::new(work.path());
        let written = if symlinked {
            let dotfiles = work.path().join("dotfiles");
            std::fs::create_dir_all(&dotfiles).expect("dotfiles");
            let source = dotfiles.join("config.toml");
            std::fs::write(&source, "# tracked in git\n").expect("source");
            std::os::unix::fs::symlink(&source, cli.config()).expect("link");
            source
        } else {
            cli.config()
        };

        let out = cli.run(
            &mut log,
            &[
                "servers",
                "add",
                "home",
                "https://home.example.test",
                "--api-key",
                &key,
            ],
        );
        assert!(
            out.status.success(),
            "add ({symlinked}): {}",
            stderr_of(&out)
        );
        assert!(
            !String::from_utf8_lossy(&out.stdout).contains(&key),
            "the key is never printed"
        );

        let key_file = cli.ah_home.join("keys").join("home.apikey");
        let content = std::fs::read_to_string(&written).expect("config");
        assert!(
            !content.contains(&key),
            "inline key ({symlinked}): {content}"
        );
        let parsed: toml::Value = content.parse().expect("config TOML");
        let entry = &parsed["servers"]["home"];
        assert_eq!(entry["auth_mode"].as_str(), Some("api_key"));
        assert!(entry.get("api_key").is_none(), "{content}");
        assert_eq!(
            entry["api_key_file"].as_str(),
            Some(key_file.to_str().expect("utf8"))
        );
        assert_eq!(
            std::fs::read_to_string(&key_file).expect("key file"),
            format!("{key}\n")
        );
        assert_eq!(mode(&key_file), 0o600);
        assert_eq!(mode(&cli.ah_home.join("keys")), 0o700);
        if symlinked {
            assert!(
                std::fs::symlink_metadata(cli.config()).expect("link").file_type().is_symlink(),
                "the link survives"
            );
            assert!(content.contains("# tracked in git"));
            assert!(!work.path().join("dotfiles/keys").exists());
        }
    }
}

/// An inline key already in the user configuration is migrated by the first
/// command that loads the catalog — here `ah servers proxy --server home`,
/// which then authenticates with the key from the new file — with one notice
/// on stderr; the configuration holds no key afterwards, and a second command
/// migrates nothing and still authenticates.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_inline_server_key_is_migrated_and_still_authenticates() {
    let mut log = TestLog::new("an_inline_server_key_is_migrated_and_still_authenticates");
    let api_key = format!("inline-owner-key-{}", uuid::Uuid::new_v4().simple());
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
    let cli = IsolatedCli::new(work.path());
    std::fs::write(
        cli.config(),
        format!(
            "# hand-written\n[servers.home]\nurl = \"{base}\"\nauth_mode = \"api_key\"\napi_key = \"{api_key}\"\nenabled = true\n\n[enrollment]\nstate-dir = \"{}\"\n",
            work.path().join("enrollment-state").display()
        ),
    )
    .expect("catalog");
    let list = [
        "--json", "servers", "proxy", "--server", "home", "tokens", "list", "--kind", "service",
    ];

    let first = cli.run(&mut log, &list);
    assert!(
        first.status.success(),
        "authenticated list: {}",
        stderr_of(&first)
    );
    let notice = stderr_of(&first);
    assert!(
        notice.contains("moved the inline API key of [servers.home]"),
        "{notice}"
    );
    assert!(!notice.contains(&api_key), "a notice never quotes the key");
    let key_file = cli.ah_home.join("keys").join("home.apikey");
    let content = std::fs::read_to_string(cli.config()).expect("config");
    assert!(!content.contains(&api_key), "{content}");
    assert!(content.contains("# hand-written"), "{content}");
    assert!(
        content.contains(&format!("api_key_file = \"{}\"", key_file.display())),
        "{content}"
    );
    assert_eq!(
        std::fs::read_to_string(&key_file).expect("key file").trim(),
        api_key
    );
    assert_eq!(mode(&key_file), 0o600);

    let second = cli.run(&mut log, &list);
    assert!(
        second.status.success(),
        "second list: {}",
        stderr_of(&second)
    );
    assert!(
        !stderr_of(&second).contains("inline API key"),
        "idempotent: {}",
        stderr_of(&second)
    );
    assert_eq!(
        std::fs::read_to_string(cli.config()).expect("config"),
        content
    );

    // The same key, sent by the client, is what the server accepts: a wrong
    // one in the key file is refused, so the success above was the key's.
    std::fs::write(&key_file, "not-the-key\n").expect("overwrite key");
    let refused = cli.run(&mut log, &list);
    assert!(!refused.status.success(), "a wrong key must be refused");
}

/// A configuration that is a link to a read-only file (as Home Manager links
/// it into the Nix store) is never modified: `ah servers list` stores the key
/// in `keys/` beside the link, warns on stderr how to change the dotfiles
/// source, and still lists the server. The same happens on the next command,
/// and a key file holding a different key is never overwritten.
#[test]
fn a_read_only_dotfiles_config_keeps_its_inline_key_with_a_warning() {
    use std::os::unix::fs::PermissionsExt as _;
    let mut log = TestLog::new("a_read_only_dotfiles_config_keeps_its_inline_key_with_a_warning");
    let work = tempfile::tempdir().expect("tempdir");
    let cli = IsolatedCli::new(work.path());
    let store = work.path().join("store");
    std::fs::create_dir_all(&store).expect("store");
    let target = store.join("config.toml");
    let text = "[servers.home]\nurl = \"https://home.example.test\"\nauth_mode = \"api_key\"\napi_key = \"sk-readonly-inline\"\n\n[servers.peer]\nurl = \"https://peer.example.test\"\nauth_mode = \"api_key\"\napi_key = \"sk-peer-inline\"\n";
    std::fs::write(&target, text).expect("target");
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o444)).expect("chmod");
    std::os::unix::fs::symlink(&target, cli.config()).expect("link");
    let keys = cli.ah_home.join("keys");
    std::fs::create_dir_all(&keys).expect("keys");
    std::fs::write(keys.join("peer.apikey"), "sk-peer-other\n").expect("colliding key");

    for _ in 0..2 {
        let out = cli.run(&mut log, &["servers", "list"]);
        assert!(out.status.success(), "list: {}", stderr_of(&out));
        assert!(String::from_utf8_lossy(&out.stdout).contains("home"));
        let stderr = stderr_of(&out);
        assert!(
            stderr.contains("warning:") && stderr.contains("[servers.home]"),
            "{stderr}"
        );
        assert!(
            stderr.contains(&format!(
                "api_key_file = \"{}\"",
                keys.join("home.apikey").display()
            )),
            "{stderr}"
        );
        assert!(
            stderr.contains("[servers.peer]"),
            "collision warned: {stderr}"
        );
        assert!(!stderr.contains("sk-"), "no key material: {stderr}");
        assert_eq!(std::fs::read_to_string(&target).expect("target"), text);
        assert_eq!(
            std::fs::read_to_string(keys.join("home.apikey")).expect("key file"),
            "sk-readonly-inline\n"
        );
        assert_eq!(mode(&keys.join("home.apikey")), 0o600);
        assert_eq!(
            std::fs::read_to_string(keys.join("peer.apikey")).expect("peer"),
            "sk-peer-other\n"
        );
    }
    assert!(!store.join("keys").exists());
}
