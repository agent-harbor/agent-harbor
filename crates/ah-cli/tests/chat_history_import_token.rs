// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! HSS6: how a device obtains the chat-history import token, and the hub's
//! ingestion route accepting it (`specs/Hub-Synced-Session-Search.md` § "How
//! a device obtains the import token", "The ingestion route").
//!
//! One end-to-end test over a real hub and a real enrolled executor:
//!
//! * the hub is a real single-user `ah server start` process (SQLite, the
//!   owner's `AH_API_KEY`, a durable operator CA so its executor reconnects
//!   across a restart), with a history vault in its credential registry and
//!   its history key in a file (`[history] key-storage = "file"`);
//! * the executor is a real `ah server enrollment-agent` process enrolled
//!   with `ah login --bootstrap-token-file`, holding its SVID-authenticated
//!   fleet connection to the hub.
//!
//! It proves, in order:
//!
//! 1. the control verb (`{"verb": "chat-import-token"}`) on the daemon's
//!    owner-only (`0600`) control socket: the default enrollment's token, the
//!    named enrollment's, and an `Error` for an enrollment that does not
//!    exist; the answer's `Debug` never shows the token;
//! 2. issuance end to end: the token the daemon obtained over the fleet
//!    connection (`IssueChatHistoryImportToken`) is accepted by
//!    `POST /api/v1/chat-history/import`, which imports a bundle sealed to
//!    the hub's vault and names the executor as its `uploader`;
//! 3. the token is refused on other routes (the session list and the session
//!    import registration), and a `session_import` token (`import-token`) is
//!    refused on the chat-history route;
//! 4. the client-side resolver (`ah_cli::chat_history_hub_credentials`): a
//!    named hub with no configured credential and no hub named both resolve
//!    to the enrollment's token; a hub with a configured API key resolves to
//!    it (the uploader is then the owner); with no hub named and no
//!    enrollment daemon there is no hub;
//! 5. one re-ask on a refused token: the hub restarts with a rotated session
//!    secret, so the token the resolver holds no longer validates (`401`,
//!    checked directly), and the resolver's client asks the daemon again and
//!    imports.
//!
//! # Mocks and stand-ins
//!
//! None. The hub, the gateway, the enrollment daemon, the vault and the
//! bundle are the production code; the chats in the bundle are invented. The
//! bundle is built with the real `BundleBuilder` and signed by the hub's own
//! vault (the device and the hub are devices of one vault, HSS-AREQ10),
//! because `ah chat-history sync`, which seals and sends them, has tests of
//! its own (`chat_history_hub_sync`). The expired token is produced by rotating the hub's session
//! secret (`AH_JWT_SECRET`) across a restart, which invalidates every token
//! it issued exactly as expiry does, instead of waiting out the token's hour.
//!
//! Linux only: the hub keeps its history key in a file, which only Linux
//! allows (`ChatHistoryKeyStorage::File`); elsewhere it would need the OS
//! keystore, which a test must not touch.

#![cfg(target_os = "linux")]

#[path = "common/oss_hub_harness.rs"]
mod oss_hub_harness;

use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

use ah_cli::chat_history_hub_credentials::{
    ChatImportCredential, ChatImportTargetError, resolve_chat_import_target,
};
use ah_cli::enroll::control_protocol::{ControlRequest, ControlResponse, send_request};
use ah_cli::server_access::ServerAccessContext;
use ah_cli::server_catalog::CatalogRead;
use ah_local_db::chat_history::{
    BundleBuilder, BundleEntry, BundleHeader, ChatAeadCipher, ChatConversationPayload, ChatOrigin,
    ChatRole, ChatSurface, ChatTurn,
};
use oss_hub_harness::{ExecutorHost, Hub, TestLog, provision_operator_ca, wait_for_connection};
use reqwest::StatusCode;
use serde_json::{Value, json};

const SUITE: &str = "chat_history_import_token";
/// The hub's history vault's passphrase.
const PASS: &str = "hss6 chat import token test vault passphrase";
const ROUTE: &str = "/api/v1/chat-history/import";
const AHH_MEDIA_TYPE: &str = "application/vnd.agent-harbor.ahh";
/// How long the hub's history index may take to open on its first use.
const INDEX_OPEN_TIMEOUT: Duration = Duration::from_secs(120);

/// One invented chat of `id`.
fn chat(id: &str) -> BundleEntry {
    let account = "id:user-Hss6ChatImp0rtTok3nAcc01";
    BundleEntry {
        session_id: format!("chatgpt:{account}:{id}"),
        provider: "chatgpt".to_string(),
        profile_name: "fixture.owner@example.test".to_string(),
        provider_conversation_id: Some(id.to_string()),
        origin: ChatOrigin::Human {
            surface: ChatSurface::Backfill,
        },
        cipher: ChatAeadCipher::Aes256Gcm,
        created_at: "2026-11-01T08:00:00.000Z".to_string(),
        updated_at: "2026-11-02T08:00:00.000Z".to_string(),
        payload: ChatConversationPayload {
            title: format!("Fixture chat {id}"),
            provider_url: None,
            model: Some("gpt-fixture".to_string()),
            turns: vec![
                ChatTurn {
                    turn_index: 0,
                    role: ChatRole::User,
                    content: format!("question about {id}"),
                    created_at: None,
                    model: None,
                    citations: Vec::new(),
                },
                ChatTurn {
                    turn_index: 1,
                    role: ChatRole::Assistant,
                    content: "the answer mentions saltmarsh once".to_string(),
                    created_at: None,
                    model: None,
                    citations: Vec::new(),
                },
            ],
            extra_metadata: Default::default(),
        },
        source: None,
        account_key: Some(account.to_string()),
        account_email: Some("fixture.owner@example.test".to_string()),
        account_archived: false,
    }
}

/// `entries` as one bundle sealed to the vault in `credentials` and signed by
/// it.
fn bundle(credentials: &Path, entries: &[BundleEntry]) -> Vec<u8> {
    let wrapped = ah_vault::Vault::open(credentials).read_wrapped().expect("umk.json");
    let header = BundleHeader {
        source_device: ah_device_id::DeviceId::random().as_str().to_string(),
        recipient_device: String::new(),
        recipient_x25519_public: wrapped.x25519_public,
        signer_ed25519_public: wrapped.ed25519_public,
        created_at_ms: chrono::Utc::now().timestamp_millis(),
        session_count: u32::try_from(entries.len()).expect("count"),
    };
    let mut builder = BundleBuilder::new(&header).expect("builder");
    for entry in entries {
        builder.push(entry).expect("push");
    }
    builder
        .finish(|digest| {
            let mut vault = ah_vault::Vault::open(credentials);
            vault.unlock(PASS).map_err(|error| error.to_string())?;
            let signature = vault.sign_chat_history_bundle(digest).map_err(|e| e.to_string());
            vault.lock();
            signature
        })
        .expect("sign")
}

/// What the route answered.
#[derive(Debug)]
struct Answer {
    status: StatusCode,
    body: Value,
}

/// Read `response` into an [`Answer`].
async fn answer(response: reqwest::Response) -> Answer {
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    Answer {
        status,
        body: serde_json::from_str(&text).unwrap_or(Value::String(text)),
    }
}

/// `POST` `bundle` to the route with `authorization`, as a dry run when
/// `dry_run`.
async fn post(hub: &Hub, authorization: &str, bundle: &[u8], dry_run: bool) -> Answer {
    let query = if dry_run { "?dry_run=true" } else { "" };
    answer(
        reqwest::Client::new()
            .post(format!("{}{ROUTE}{query}", hub.rest_base()))
            .header("Authorization", authorization)
            .header("Content-Type", AHH_MEDIA_TYPE)
            .header("X-AH-Device-Id", ah_device_id::DeviceId::random().as_str())
            .body(bundle.to_vec())
            .send()
            .await
            .expect("post the bundle"),
    )
    .await
}

/// Wait until the hub's history index has opened (its first open migrates
/// the history and answers `503 index-opening` meanwhile): a dry run with
/// the owner's key answers anything else.
async fn wait_for_the_history(hub: &Hub, bundle: &[u8]) {
    let deadline = tokio::time::Instant::now() + INDEX_OPEN_TIMEOUT;
    loop {
        let probe = post(hub, &format!("ApiKey {}", hub.api_key), bundle, true).await;
        if probe.body.pointer("/error/code") != Some(&json!("index-opening")) {
            assert_eq!(probe.status, StatusCode::OK, "the hub's history: {probe:?}");
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the hub's history never opened: {probe:?}"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// The `chat-import-token` answer for `name`, or the daemon's error message.
async fn chat_import_token(socket: &Path, name: Option<&str>) -> Result<ControlResponse, String> {
    let request = ControlRequest::ChatImportToken {
        name: name.map(str::to_string),
    };
    match send_request(socket, &request).await.expect("the daemon answers") {
        answer @ ControlResponse::ChatImportToken { .. } => Ok(answer),
        ControlResponse::Error { message } => Err(message),
        other => panic!("an unexpected answer: {other:?}"),
    }
}

/// The token of a `chat-import-token` answer.
fn token_of(answer: &ControlResponse) -> String {
    match answer {
        ControlResponse::ChatImportToken { token, .. } => token.0.clone(),
        other => panic!("not a chat-import token: {other:?}"),
    }
}

/// The hub's process arguments: a durable operator CA, so the executor's SVID
/// survives a restart.
fn identity_args(dir: &Path) -> Vec<String> {
    let (cert, key) = (dir.join("fleet-ca.pem"), dir.join("fleet-ca.key"));
    if !cert.exists() {
        provision_operator_ca(&cert, &key).expect("operator CA");
    }
    vec![
        "--server-identity".to_string(),
        "files".to_string(),
        "--server-ca-cert".to_string(),
        cert.display().to_string(),
        "--server-ca-key".to_string(),
        key.display().to_string(),
    ]
}

/// The hub's environment: its vault's passphrase and the session secret
/// `secret` its enrollment tokens are signed under.
fn hub_env(secret: &str) -> Vec<(&'static str, OsString)> {
    vec![
        ("AH_VAULT_PASSPHRASE", OsString::from(PASS)),
        ("AH_JWT_SECRET", OsString::from(secret)),
    ]
}

/// A client configuration naming the hub `hub` at `url`, with `api_key`.
fn client_context(dir: &Path, url: &str, api_key: Option<&str>) -> ServerAccessContext {
    std::fs::create_dir_all(dir).expect("client dir");
    let path = dir.join("config.toml");
    let key = api_key.map(|key| format!("api_key = \"{key}\"\n")).unwrap_or_default();
    std::fs::write(
        &path,
        format!("[servers.hub]\nurl = \"{url}\"\nauth_mode = \"api_key\"\n{key}"),
    )
    .expect("client config");
    ServerAccessContext {
        user_config_path: path,
        credentials_dir: None,
        catalog_read: CatalogRead::ReadOnly,
    }
}

/// See the module documentation.
#[tokio::test(flavor = "multi_thread")]
async fn an_enrolled_device_sends_its_chats_with_the_chat_history_import_token() {
    let mut log = TestLog::create(SUITE, "chat_import_token").expect("log");
    // Under /tmp: the control socket's path must fit `SUN_LEN`.
    let root = tempfile::Builder::new().prefix("hss6-").tempdir_in("/tmp").expect("root");
    let root = std::fs::canonicalize(root.path()).map(|path| (root, path)).expect("root");
    let (_root_guard, root) = root;

    // The hub: a history vault in its credential registry, its history key
    // in a file.
    let hub = Hub::new(root.join("hub-home"), "hss6").expect("hub");
    let credentials = hub.ah_home.join("credentials");
    std::fs::create_dir_all(&credentials).expect("credentials dir");
    let mut vault = ah_vault::Vault::open(&credentials);
    vault.create(PASS).expect("create the hub's vault");
    vault.lock();
    std::fs::write(
        hub.ah_home.join("config.toml"),
        "[history]\nkey-storage = \"file\"\n",
    )
    .expect("hub config");
    let identity = identity_args(&root);
    let mut hub_process = hub
        .start_with_env(
            &[],
            &identity,
            &hub_env("hss6-secret-one"),
            &mut log,
            "hub start",
        )
        .await
        .expect("hub start");

    // The executor, enrolled with the hub.
    let executor = ExecutorHost::under(&root, "executor").expect("executor");
    let (bootstrap, executor_id) = hub.mint_token("hss6-executor").await.expect("mint");
    let token_file = root.join("executor.token");
    std::fs::write(&token_file, format!("{bootstrap}\n")).expect("token file");
    executor.enroll_install(&hub, &token_file, &log).expect("enroll");
    let _daemon = executor.spawn_daemon(&mut log, "executor", &[]).expect("daemon");
    let (_, epoch) = wait_for_connection(&hub.db_path, &executor_id, None, 0, &mut log)
        .await
        .expect("connected");
    let socket = executor.control_sock.clone();

    let first = bundle(&credentials, &[chat("hss6-conv-1")]);
    wait_for_the_history(&hub, &first).await;

    // 1. The control verb.
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&socket).expect("socket").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "the control socket is owner-only");
    }
    let default = chat_import_token(&socket, None).await.expect("the default enrollment's token");
    let token = token_of(&default);
    match &default {
        ControlResponse::ChatImportToken {
            enrollment,
            remote_server,
            expires_in_secs,
            ..
        } => {
            assert_eq!(enrollment, "hub");
            assert_eq!(
                remote_server.trim_end_matches('/'),
                hub.rest_base(),
                "the hub the token is valid on"
            );
            assert!(
                *expires_in_secs > 0 && *expires_in_secs <= 3_600,
                "{expires_in_secs}"
            );
        }
        other => panic!("{other:?}"),
    }
    assert!(
        !format!("{default:?}").contains(&token),
        "Debug never shows the token"
    );
    let named = chat_import_token(&socket, Some("hub")).await.expect("the named enrollment");
    assert!(!token_of(&named).is_empty());
    let missing = chat_import_token(&socket, Some("no-such-enrollment"))
        .await
        .expect_err("no such enrollment");
    assert!(missing.contains("not found"), "{missing}");

    // 2. The token is accepted by the route, and the uploader is the
    //    executor.
    let imported = post(&hub, &format!("AhRecordingToken {token}"), &first, false).await;
    assert_eq!(imported.status, StatusCode::OK, "{imported:?}");
    assert_eq!(imported.body["inserted"], 1, "{imported:?}");
    assert_eq!(
        imported.body["uploader"],
        json!({"kind": "enrollment", "executorId": executor_id}),
        "{imported:?}"
    );

    // 3. Refused on every other route; a session-import token is refused
    //    here.
    let client = reqwest::Client::new();
    let listed = client
        .get(format!("{}/api/v1/sessions", hub.rest_base()))
        .header("Authorization", format!("AhRecordingToken {token}"))
        .send()
        .await
        .expect("list sessions");
    assert_eq!(
        listed.status(),
        StatusCode::FORBIDDEN,
        "the session list refuses the chat-history import token"
    );
    let registered = client
        .post(format!("{}/api/v1/sessions/import", hub.rest_base()))
        .header("Authorization", format!("AhRecordingToken {token}"))
        .json(&json!({}))
        .send()
        .await
        .expect("register an import");
    assert_eq!(
        registered.status(),
        StatusCode::FORBIDDEN,
        "the session import refuses the chat-history import token"
    );
    let session_import = match send_request(&socket, &ControlRequest::ImportToken { name: None })
        .await
        .expect("the daemon answers")
    {
        ControlResponse::ImportToken { token, .. } => token.0,
        other => panic!("no session-import token: {other:?}"),
    };
    let refused = post(
        &hub,
        &format!("AhRecordingToken {session_import}"),
        &first,
        true,
    )
    .await;
    assert_eq!(
        refused.status,
        StatusCode::FORBIDDEN,
        "the chat-history route refuses a session-import token: {refused:?}"
    );

    // 4. The resolver.
    let unconfigured = client_context(&root.join("client-token"), &hub.rest_base(), None);
    let named = resolve_chat_import_target(Some("hub"), &unconfigured, &socket)
        .await
        .expect("a named hub without a configured credential");
    assert_eq!(
        named.credential,
        ChatImportCredential::Enrollment("hub".to_string())
    );
    let second = bundle(&credentials, &[chat("hss6-conv-2")]);
    let sent = answer(
        named
            .client
            .import_chat_history_bundle(
                second.clone(),
                Some(ah_device_id::DeviceId::random().as_str()),
                false,
            )
            .await
            .expect("send through the resolved client"),
    )
    .await;
    assert_eq!(sent.status, StatusCode::OK, "{sent:?}");
    assert_eq!(sent.body["inserted"], 1, "{sent:?}");
    assert_eq!(
        sent.body["uploader"],
        json!({"kind": "enrollment", "executorId": executor_id})
    );

    let default_hub = resolve_chat_import_target(None, &unconfigured, &socket)
        .await
        .expect("the default enrollment's hub");
    assert_eq!(
        default_hub.credential,
        ChatImportCredential::Enrollment("hub".to_string())
    );
    assert_eq!(default_hub.url.trim_end_matches('/'), hub.rest_base());

    let configured = client_context(
        &root.join("client-key"),
        &hub.rest_base(),
        Some(&hub.api_key),
    );
    let by_key = resolve_chat_import_target(Some("hub"), &configured, &socket)
        .await
        .expect("a hub with a configured API key");
    assert_eq!(by_key.credential, ChatImportCredential::Configured);
    let sent = answer(
        by_key
            .client
            .import_chat_history_bundle(second.clone(), None, true)
            .await
            .expect("send with the API key"),
    )
    .await;
    assert_eq!(sent.status, StatusCode::OK, "{sent:?}");
    assert_eq!(
        sent.body["uploader"],
        json!({"kind": "api-key", "principal": "single-user"})
    );

    let no_daemon = root.join("no-daemon.sock");
    match resolve_chat_import_target(None, &unconfigured, &no_daemon).await {
        Err(ChatImportTargetError::NoHub(_)) => {}
        other => panic!("no hub named and no enrollment: {other:?}"),
    }

    // 5. One re-ask: the hub restarts with a rotated session secret, so the
    //    token the resolved client holds is refused.
    hub_process.terminate(Duration::from_secs(60), &log).expect("the hub stops");
    let _hub_process = hub
        .start_with_env(
            &[],
            &identity,
            &hub_env("hss6-secret-two"),
            &mut log,
            "hub restart",
        )
        .await
        .expect("hub restart");
    wait_for_connection(&hub.db_path, &executor_id, None, epoch, &mut log)
        .await
        .expect("reconnected");
    let third = bundle(&credentials, &[chat("hss6-conv-3")]);
    wait_for_the_history(&hub, &third).await;
    let stale = post(&hub, &format!("AhRecordingToken {token}"), &third, true).await;
    assert_eq!(
        stale.status,
        StatusCode::UNAUTHORIZED,
        "a token of the previous secret is refused: {stale:?}"
    );
    let before = named.client.effective_auth().method;
    let renewed = answer(
        named
            .client
            .import_chat_history_bundle(third, None, false)
            .await
            .expect("send after the restart"),
    )
    .await;
    assert_eq!(
        renewed.status,
        StatusCode::OK,
        "the client asked the daemon again and sent: {renewed:?}; {}",
        log.context()
    );
    assert_eq!(renewed.body["inserted"], 1, "{renewed:?}");
    assert_ne!(
        named.client.effective_auth().method,
        before,
        "the refused token was replaced"
    );
}
