// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS5 end-to-end tests: daemon authentication for data endpoints
//! (`specs/Sensitive-Data-Sources.md` § "Daemon authentication as
//! implemented (SDS5)").
//!
//! A real server (`Server::with_state` over `DefaultServerDependencies` and a
//! real SQLite database) is served on loopback TCP, together with its
//! token-only session listener, and driven with plain HTTP requests. The
//! history store holds a real encrypted transcript with an invented sentinel.
//!
//! Mock justification: the history master key comes from `FixedKeys`, a key
//! source holding a constant key, instead of the production loader, because
//! the loader would read or create a key in this host's real OS credential
//! store. The loader is tested on its own in `ah_local_db::chat_history_keys`;
//! what is under test here is who may read through the endpoints. UI
//! credentials are minted directly from the server's `UiAuth` store (the same
//! store the control socket mints into); the control socket's peer checks are
//! tested against a real daemon in `crates/ah-cli/tests/daemon_rest.rs`.
//! Every token and transcript here is an invented fixture.

use std::{collections::HashMap, sync::Arc, time::Duration};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{
    ChatHistoryKeySource, ChatHistoryResult, ChatRole, ChatTurn, CodingSessionIndexInput,
    EncryptedChatHistoryStore, SymmetricKey,
};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    SessionStatus,
};
use ah_rest_server::{
    Server, ServerConfig,
    data_auth::{LLM_CHAT_HISTORY_SOURCE, SESSION_HISTORY_SOURCE, UiAuth, UiCredentialKind},
    dependencies::DefaultServerDependencies,
    models::SessionStore,
    sdk_auth::SdkTokenIssuer,
};
use reqwest::{StatusCode, header};
use serde_json::Value;
use tokio::task::JoinHandle;

/// The invented transcript content every authorized read must return and
/// every refused read must not.
const SENTINEL: &str = "SDS5-SENTINEL-the-archive-key-is-ochre-heron-42";
const HISTORY_SESSION_ID: &str = "coding-sds5-fixture";

/// A key source holding a constant key. See the module documentation.
#[derive(Debug)]
struct FixedKeys;

impl ChatHistoryKeySource for FixedKeys {
    fn load_master_key(&self) -> ChatHistoryResult<SymmetricKey> {
        Ok(SymmetricKey::from_bytes([0x5D; 32]))
    }
}

struct RunningServer {
    base: String,
    session_base: String,
    ui_auth: Arc<UiAuth>,
    sdk_tokens: Arc<SdkTokenIssuer>,
    session_store: Arc<dyn SessionStore>,
    agent_session_id: String,
    handle: JoinHandle<()>,
    _temp: tempfile::TempDir,
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl RunningServer {
    fn transcript_url(&self) -> String {
        format!(
            "{}/api/v1/chat-history/sessions/{HISTORY_SESSION_ID}",
            self.base
        )
    }

    fn session_token(&self, sources: &[&str]) -> String {
        let sources: Vec<String> = sources.iter().map(|s| s.to_string()).collect();
        self.sdk_tokens
            .mint_session_capability_token(&self.agent_session_id, &sources)
            .expect("mint session token")
    }
}

async fn start_server() -> RunningServer {
    let temp = tempfile::tempdir().expect("tempdir");
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("addr"),
        database_path: temp.path().join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.path().join("recordings")),
        // SDS7: both history sources are offered to agent sessions, so a
        // granted token reads them (the default offers nothing).
        data_access_policy: ah_config_types::data_sources::DataAccessPolicy::default()
            .with_agent_policy(
                LLM_CHAT_HISTORY_SOURCE,
                ah_config_types::data_sources::SourceAgentPolicy::granted(),
            )
            .with_agent_policy(
                SESSION_HISTORY_SOURCE,
                ah_config_types::data_sources::SourceAgentPolicy::granted(),
            ),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("dependencies");
    let (mut state, _abort_handles) = deps.into_state_with_abort_handles();
    state.chat_history_keys = Arc::new(FixedKeys);

    let store = EncryptedChatHistoryStore::open_with_key_source(
        state.db.pool().clone(),
        state.chat_history_keys.clone(),
    )
    .await
    .expect("open history store");
    store
        .index_coding_session(&CodingSessionIndexInput {
            session_id: HISTORY_SESSION_ID.to_string(),
            task_id: Some("task-sds5-fixture".to_string()),
            agent_name: "claude-code".to_string(),
            model: None,
            title: "SDS5 fixture session".to_string(),
            working_dir: Some("/workspace/fixture".to_string()),
            ahr_path: None,
            created_at: "2026-10-20T08:00:00Z".to_string(),
            updated_at: "2026-10-20T08:01:00Z".to_string(),
            turns: vec![ChatTurn {
                turn_index: 0,
                role: ChatRole::User,
                content: SENTINEL.to_string(),
                created_at: Some("2026-10-20T08:00:00Z".to_string()),
                model: None,
                citations: Vec::new(),
            }],
        })
        .await
        .expect("index the fixture transcript");

    // A live agent session for the capability token to name.
    let agent_session_id = state
        .session_store
        .create_session(&sample_task_request())
        .await
        .expect("create session")
        .pop()
        .expect("session id");

    let ui_auth = Arc::clone(&state.ui_auth);
    let sdk_tokens = Arc::clone(&state.sdk_tokens);
    let session_store = Arc::clone(&state.session_store);
    let index_state = state.clone();
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base = format!("http://{}", bound.local_addr());
    let session_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind the session listener");
    let session_base = format!(
        "http://{}",
        session_listener.local_addr().expect("session listener addr")
    );
    let bound = bound.with_session_listener(session_listener);
    let handle = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let http = reqwest::Client::new();
    let healthz = format!("{base}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(response) = http.get(&healthz).send().await {
            if response.status().is_success() {
                break;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the server did not become healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // The session index opens in the background as the server starts, and a
    // data read before it is ready is answered `503` ("the session index is
    // still opening") by design (specs/Encrypted-Chat-History-Database.md,
    // "The migration never blocks the server", step 1). These tests are about
    // the reads, so they start once the store is ready.
    ah_rest_server::session_index::index_store_when_ready(&index_state, Duration::from_secs(60))
        .await
        .expect("the session index opens");

    RunningServer {
        base,
        session_base,
        ui_auth,
        sdk_tokens,
        session_store,
        agent_session_id,
        handle,
        _temp: temp,
    }
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client")
}

/// `(status, body text, problem type)` of a response.
async fn read(response: reqwest::Response) -> (StatusCode, String, Option<String>) {
    let status = response.status();
    let body = response.text().await.expect("body");
    let problem_type = serde_json::from_str::<Value>(&body)
        .ok()
        .and_then(|json| json["type"].as_str().map(str::to_string));
    (status, body, problem_type)
}

fn assert_refused(
    label: &str,
    (status, body, problem_type): &(StatusCode, String, Option<String>),
    expected_status: StatusCode,
    expected_problem: &str,
) {
    assert_eq!(*status, expected_status, "{label}: status");
    assert_eq!(
        problem_type.as_deref(),
        Some(format!("https://docs.example.com/errors/{expected_problem}").as_str()),
        "{label}: problem type"
    );
    assert!(
        !body.contains(SENTINEL),
        "{label}: the transcript must not leak"
    );
}

fn assert_transcript(label: &str, (status, body, _): &(StatusCode, String, Option<String>)) {
    assert_eq!(*status, StatusCode::OK, "{label}: status");
    assert!(
        body.contains(SENTINEL),
        "{label}: the transcript is returned"
    );
}

/// The milestone's verification test: a plain HTTP client on loopback gets
/// `401` for a transcript, and the same request with a GUI token returns it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_unauthenticated_loopback_transcript_request_is_refused() {
    let server = start_server().await;
    let http = client();

    for path in [
        format!("/api/v1/chat-history/sessions/{HISTORY_SESSION_ID}"),
        "/api/v1/chat-history/sessions".to_string(),
        "/api/v1/chat-history/sessions?q=ochre".to_string(),
        "/api/v1/chat-history/status".to_string(),
        "/api/v1/chat-history/facets".to_string(),
    ] {
        let refused =
            read(http.get(format!("{}{path}", server.base)).send().await.expect("request")).await;
        assert_refused(
            &path,
            &refused,
            StatusCode::UNAUTHORIZED,
            "data-auth-required",
        );
    }

    // An `ApiKey` or `Bearer` header proves nothing on a daemon without REST
    // authentication: the tenant middleware would ignore it.
    for scheme in ["ApiKey invented-key", "Bearer invented.jwt.value"] {
        let refused = read(
            http.get(server.transcript_url())
                .header(header::AUTHORIZATION, scheme)
                .send()
                .await
                .expect("request"),
        )
        .await;
        assert_refused(
            scheme,
            &refused,
            StatusCode::UNAUTHORIZED,
            "data-auth-required",
        );
    }

    let invalid = read(
        http.get(server.transcript_url())
            .header(header::AUTHORIZATION, "AhUiToken not-a-minted-token")
            .send()
            .await
            .expect("request"),
    )
    .await;
    assert_refused(
        "unminted GUI token",
        &invalid,
        StatusCode::UNAUTHORIZED,
        "data-auth-required",
    );

    let gui_token = server.ui_auth.mint(UiCredentialKind::GuiToken).expect("mint GUI token");
    let allowed = read(
        http.get(server.transcript_url())
            .header(header::AUTHORIZATION, format!("AhUiToken {gui_token}"))
            .send()
            .await
            .expect("request"),
    )
    .await;
    assert_transcript("GUI token", &allowed);
}

/// The WebUI's one-time login: the code is redeemed once for an `HttpOnly`,
/// `SameSite=Strict` session cookie that reads the transcript; the code then
/// stops working, and a forged cookie gets nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn webui_login_code_is_exchanged_once_for_an_httponly_samesite_strict_cookie() {
    let server = start_server().await;
    let http = client();
    let code = server.ui_auth.mint(UiCredentialKind::LoginCode).expect("mint login code");

    // The code alone is not a credential.
    let refused = read(
        http.get(server.transcript_url())
            .header(header::AUTHORIZATION, format!("AhUiToken {code}"))
            .send()
            .await
            .expect("request"),
    )
    .await;
    assert_refused(
        "login code as a token",
        &refused,
        StatusCode::UNAUTHORIZED,
        "data-auth-required",
    );

    let login = http
        .get(format!("{}/api/v1/auth/ui-login?code={code}", server.base))
        .send()
        .await
        .expect("login");
    assert_eq!(login.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        login.headers().get(header::LOCATION).and_then(|v| v.to_str().ok()),
        Some("/")
    );
    assert_eq!(
        login.headers().get(header::CACHE_CONTROL).and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let set_cookie = login
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .expect("a session cookie is set")
        .to_string();
    let attributes: Vec<&str> = set_cookie.split(';').map(str::trim).collect();
    for required in ["HttpOnly", "SameSite=Strict", "Path=/"] {
        assert!(
            attributes.contains(&required),
            "the cookie lacks {required}"
        );
    }
    let cookie = attributes[0];
    assert!(cookie.starts_with("ah_ui_session="), "cookie name");

    let allowed = read(
        http.get(server.transcript_url())
            .header(header::COOKIE, cookie)
            .send()
            .await
            .expect("request"),
    )
    .await;
    assert_transcript("WebUI cookie", &allowed);

    // The WebUI's own fetches are `same-origin`; opening the URL directly is
    // `none`. Both read.
    for fetch_site in ["same-origin", "none"] {
        let allowed = read(
            http.get(server.transcript_url())
                .header(header::COOKIE, cookie)
                .header("sec-fetch-site", fetch_site)
                .send()
                .await
                .expect("request"),
        )
        .await;
        assert_transcript(fetch_site, &allowed);
    }

    // Cookies are not isolated by port, so a page on another loopback port
    // sends this cookie too; its requests are `same-site` (or `cross-site`)
    // and are refused.
    for fetch_site in ["same-site", "cross-site"] {
        let refused = read(
            http.get(server.transcript_url())
                .header(header::COOKIE, cookie)
                .header("sec-fetch-site", fetch_site)
                .send()
                .await
                .expect("request"),
        )
        .await;
        assert_refused(
            fetch_site,
            &refused,
            StatusCode::UNAUTHORIZED,
            "data-auth-required",
        );
    }

    // The cookie authenticates reads only.
    let refused = read(
        http.post(server.transcript_url())
            .header(header::COOKIE, cookie)
            .send()
            .await
            .expect("request"),
    )
    .await;
    assert_refused(
        "cookie on POST",
        &refused,
        StatusCode::UNAUTHORIZED,
        "data-auth-required",
    );

    let reused = http
        .get(format!("{}/api/v1/auth/ui-login?code={code}", server.base))
        .send()
        .await
        .expect("reuse");
    assert_eq!(
        reused.status(),
        StatusCode::UNAUTHORIZED,
        "a login code works once"
    );
    assert!(reused.headers().get(header::SET_COOKIE).is_none());

    let forged = read(
        http.get(server.transcript_url())
            .header(header::COOKIE, "ah_ui_session=invented-forged-session")
            .send()
            .await
            .expect("request"),
    )
    .await;
    assert_refused(
        "forged cookie",
        &forged,
        StatusCode::UNAUTHORIZED,
        "data-auth-required",
    );
}

/// A session capability token reads a data endpoint only when it lists every
/// source the endpoint serves and its session has not ended; it is no
/// credential anywhere else, and an SDK token is no data credential.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_capability_tokens_read_data_only_when_granted_and_live() {
    let server = start_server().await;
    let http = client();
    let get_with = |token: String| {
        http.get(server.transcript_url())
            .header(header::AUTHORIZATION, format!("AhSessionToken {token}"))
            .send()
    };

    let none = read(get_with(server.session_token(&[])).await.expect("request")).await;
    assert_refused(
        "no sources",
        &none,
        StatusCode::FORBIDDEN,
        "data-source-not-granted",
    );
    let one = read(
        get_with(server.session_token(&[LLM_CHAT_HISTORY_SOURCE]))
            .await
            .expect("request"),
    )
    .await;
    assert_refused(
        "one of two sources",
        &one,
        StatusCode::FORBIDDEN,
        "data-source-not-granted",
    );

    let both = [LLM_CHAT_HISTORY_SOURCE, SESSION_HISTORY_SOURCE];
    let granted = read(get_with(server.session_token(&both)).await.expect("request")).await;
    assert_transcript("granted session token", &granted);

    let foreign_issuer =
        SdkTokenIssuer::with_secret(b"invented-foreign-key-for-sds5-tests".to_vec());
    let sources: Vec<String> = both.iter().map(|s| s.to_string()).collect();
    let forged = foreign_issuer
        .mint_session_capability_token(&server.agent_session_id, &sources)
        .expect("mint");
    let forged = read(get_with(forged).await.expect("request")).await;
    assert_refused(
        "foreign key",
        &forged,
        StatusCode::UNAUTHORIZED,
        "data-auth-required",
    );

    let unknown_session = server
        .sdk_tokens
        .mint_session_capability_token("no-such-session", &sources)
        .expect("mint");
    let unknown = read(get_with(unknown_session).await.expect("request")).await;
    assert_refused(
        "unknown session",
        &unknown,
        StatusCode::UNAUTHORIZED,
        "data-auth-required",
    );

    let sdk = server.sdk_tokens.mint_manager_token("task-sds5-fixture").expect("mint");
    let (status, body, _) = read(
        http.get(server.transcript_url())
            .header(header::AUTHORIZATION, format!("AhSdkToken {sdk}"))
            .send()
            .await
            .expect("request"),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "an SDK token is no data credential"
    );
    assert!(!body.contains(SENTINEL));

    let (status, _, _) = read(
        http.get(format!("{}/api/v1/sessions", server.base))
            .header(
                header::AUTHORIZATION,
                format!("AhSessionToken {}", server.session_token(&both)),
            )
            .send()
            .await
            .expect("request"),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "a session token is accepted only on data endpoints"
    );

    // The token expires with its session.
    let mut internal = server
        .session_store
        .get_session(&server.agent_session_id)
        .await
        .expect("get session")
        .expect("session exists");
    internal.session.status = SessionStatus::Completed;
    server
        .session_store
        .update_session(&server.agent_session_id, &internal)
        .await
        .expect("complete session");
    let ended = read(get_with(server.session_token(&both)).await.expect("request")).await;
    assert_refused(
        "ended session",
        &ended,
        StatusCode::UNAUTHORIZED,
        "data-auth-required",
    );
}

/// The session listener, the only daemon port a sandbox reaches, refuses
/// every request that carries neither a session capability token nor an SDK
/// token, including the ones the main port serves without authentication.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_session_listener_admits_only_capability_and_sdk_tokens() {
    let server = start_server().await;
    let http = client();

    // Control: the main port still serves its non-data routes on the
    // tenant-zero path, which is why sandboxes must not reach it.
    let (status, _, _) =
        read(http.get(format!("{}/api/v1/sessions", server.base)).send().await.expect("main"))
            .await;
    assert_eq!(status, StatusCode::OK, "the main port's non-data route");

    for path in [
        "/api/v1/sessions",
        "/api/v1/healthz",
        "/api/v1/chat-history/status",
    ] {
        let refused = read(
            http.get(format!("{}{path}", server.session_base))
                .send()
                .await
                .expect("request"),
        )
        .await;
        assert_refused(
            path,
            &refused,
            StatusCode::UNAUTHORIZED,
            "data-auth-required",
        );
    }

    let gui_token = server.ui_auth.mint(UiCredentialKind::GuiToken).expect("mint");
    let refused = read(
        http.get(format!(
            "{}/api/v1/chat-history/sessions/{HISTORY_SESSION_ID}",
            server.session_base
        ))
        .header(header::AUTHORIZATION, format!("AhUiToken {gui_token}"))
        .send()
        .await
        .expect("request"),
    )
    .await;
    assert_refused(
        "GUI token on the session listener",
        &refused,
        StatusCode::UNAUTHORIZED,
        "data-auth-required",
    );

    let both = [LLM_CHAT_HISTORY_SOURCE, SESSION_HISTORY_SOURCE];
    let allowed = read(
        http.get(format!(
            "{}/api/v1/chat-history/sessions/{HISTORY_SESSION_ID}",
            server.session_base
        ))
        .header(
            header::AUTHORIZATION,
            format!("AhSessionToken {}", server.session_token(&both)),
        )
        .send()
        .await
        .expect("request"),
    )
    .await;
    assert_transcript("session token on the session listener", &allowed);

    let (status, _, _) = read(
        http.get(format!("{}/api/v1/sessions", server.session_base))
            .header(
                header::AUTHORIZATION,
                format!("AhSessionToken {}", server.session_token(&both)),
            )
            .send()
            .await
            .expect("request"),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "a session token is no general credential"
    );

    // The gate verifies every token it admits. A bare scheme names no token
    // (the SDK middleware recognises only `AhSdkToken <token>`, so a bare
    // `AhSdkToken` used to reach the tenant-zero path through the gate), and
    // a token signed by another key, or not a token at all, is refused there
    // too rather than by whichever inner layer happens to recognise it.
    let foreign = SdkTokenIssuer::with_secret(b"invented-foreign-key-for-sds5-tests".to_vec());
    let sources: Vec<String> = both.iter().map(|s| s.to_string()).collect();
    let foreign_session = foreign
        .mint_session_capability_token(&server.agent_session_id, &sources)
        .expect("mint");
    let foreign_sdk = foreign.mint_manager_token("task-not-created").expect("mint");
    for (label, path, authorization) in [
        (
            "bare SDK scheme",
            "/api/v1/sessions",
            "AhSdkToken".to_string(),
        ),
        (
            "bare session scheme",
            "/api/v1/chat-history/status",
            "AhSessionToken".to_string(),
        ),
        (
            "SDK token that is not a JWT",
            "/api/v1/sessions",
            "AhSdkToken invented-not-a-token".to_string(),
        ),
        (
            "foreign-key SDK token",
            "/api/v1/sessions",
            format!("AhSdkToken {foreign_sdk}"),
        ),
        (
            "foreign-key session token",
            "/api/v1/chat-history/status",
            format!("AhSessionToken {foreign_session}"),
        ),
    ] {
        let refused = read(
            http.get(format!("{}{path}", server.session_base))
                .header(header::AUTHORIZATION, authorization)
                .send()
                .await
                .expect("request"),
        )
        .await;
        assert_refused(
            label,
            &refused,
            StatusCode::UNAUTHORIZED,
            "data-auth-required",
        );
    }

    // An SDK token passes the gate and meets the SDK middleware, which
    // answers for its task (unknown here) rather than the gate's 401.
    let sdk = server.sdk_tokens.mint_manager_token("task-not-created").expect("mint");
    let (status, body, _) = read(
        http.get(format!("{}/api/v1/sdk", server.session_base))
            .header(header::AUTHORIZATION, format!("AhSdkToken {sdk}"))
            .send()
            .await
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(body.contains("task scope does not exist"), "{body}");
}

fn sample_task_request() -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "SDS5 fixture task".to_string(),
        repo: RepoConfig {
            mode: RepoMode::Git,
            url: None,
            branch: Some("rest-api-enhancements-and-editor-support".to_string()),
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: None,
        working_copy_mode: None,
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: Some("Claude Sonnet".to_string()),
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: HashMap::new(),
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        origin: None,
        sub_session_launch: None,
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    }
}
