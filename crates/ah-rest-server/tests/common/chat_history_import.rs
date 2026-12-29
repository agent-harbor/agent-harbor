// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hub's chat-history ingestion route, `POST /api/v1/chat-history/import`
//! (`specs/Hub-Synced-Session-Search.md` § "On-demand chat sync and
//! browser-automation chats (HSS6)", "The ingestion route"; HSS-AREQ10), run
//! the same way on a SQLite hub (`chat_history_import_route.rs`) and on a
//! single-owner PostgreSQL hub (`chat_history_import_route_pg.rs`).
//!
//! Each case is a function of the backend, so both files run the same
//! assertions:
//!
//! * [`imports_a_bundle_once`]: a dry run reports the decisions and writes
//!   nothing; the import inserts every chat (a human chat with a source
//!   capture, a page-scraped one, and a browser-automation chat of origin
//!   `agent_ask`), each searchable by a phrase of its text when the response
//!   returns; a second post of the same bundle answers `unchanged` for every
//!   chat and writes nothing.
//! * [`refuses_another_vaults_bundle`]: with the hub's vault configured to
//!   fail its unlock, another vault's bundle is `403 wrong-recipient` and a
//!   bundle signed by another vault's key `403 unknown-source`, not
//!   `vault-locked`, so the route never tried to unlock the vault for them; a
//!   bundle of the hub's own vault is then `503 vault-locked`; a hub with no
//!   vault answers `503 no-vault`; a changed signature byte is
//!   `403 bad-signature`, a body that is not a bundle `400 not-a-bundle`.
//!   Nothing is written by any of them.
//! * [`refuses_a_session_capability_token`]: a session capability token
//!   (granted both history sources), the GUI's UI token, a `session_import`
//!   token, no credential and a wrong API key are refused (`403`, `403`,
//!   `403`, `401`, `401`) and write nothing; the owner's API key and a token
//!   with the `chat_history_import` scope are admitted.
//! * [`is_scoped_to_the_tenant_and_member`]: on the hub's own store the rows
//!   land under tenant zero's member (SQLite) or the owner principal
//!   `single-user` (PostgreSQL); the store of another member and of another
//!   organization holds none of them (PostgreSQL), and a SQLite history
//!   refuses any other scope.
//! * [`refuses_an_oversized_body`]: a `Content-Length` over 80 MiB is
//!   `413 too-large` before any of the body is sent, and so is a chunked body
//!   that grows past it; nothing is written.
//! * [`limits_requests_per_credential`]: past the per-credential limit the
//!   route answers `429` with `Retry-After`, and nothing is written.
//!
//! The credential's `401` and `403` and the limit's `429` keep the body of
//! the middleware layer that answers them ([`Answer::expect_layer_body`]):
//! the authentication and rate-limit layers' problem document, or the tenant
//! middleware's `{"error", "message"}` for a credential it validates and
//! refuses (a wrong API key, an enrollment token without the scope).
//! * [`refuses_another_media_type`]: a request without `Content-Type`, or
//!   with any media type but `application/vnd.agent-harbor.ahh`, is
//!   `415 unsupported-media-type`, before its body is read, and writes
//!   nothing; the media type is matched without regard to case and with its
//!   parameters ignored.
//! * [`accepts_a_bundle_over_two_mib`]: a valid bundle larger than axum's
//!   default 2 MiB body limit is imported.
//! * [`keeps_500_for_a_store_failure`]: a store that genuinely fails is
//!   `500 store-error`, not `503`: a `history.sqlite` that is not a database
//!   (SQLite), the content store's table gone (PostgreSQL).
//! * [`records_the_uploader`]: the `200` body's `uploader` and the route's
//!   log line name who uploaded the bundle, for each kind of credential: an
//!   enrollment's `chat_history_import` token (its executor id), the owner's
//!   API key (the deployment owner `single-user`), a per-user API key (its
//!   user) and a login session exchanged for the owner's key
//!   (`POST /api/v1/auth/api-key/session`, its subject); the same
//!   credentials with the scheme word repeated are refused `401`; a refused
//!   bundle's log line names its uploader too.
//!
//! The multi-tenant `501` is a case of its own
//! ([`multi_tenant_answers_501_before_reading_the_body`]): it depends on the
//! deployment mode, not the backend, and runs on a multi-tenant server over
//! SQLite. So are the two `503`s of a history that cannot open yet, which
//! only a SQLite hub has (a PostgreSQL hub has no master key and no history
//! file to open): [`answers_503_while_the_index_opens`]
//! (`503 index-opening`, then the same bundle imported once the open
//! finishes) and [`answers_503_without_the_history_key`]
//! (`503 history-key-missing`). So is the `401` of a hub without REST
//! authentication ([`refuses_a_rest_credential_without_rest_auth`]), the
//! authentication layer's rule whatever the store: an `ApiKey` or `Bearer`
//! credential it cannot verify, and no credential, are refused although the
//! hub has a vault.
//!
//! # Mocks and stand-ins
//!
//! None of the store, the vault, the bundle or the route. A real
//! `ah-rest-server` over HTTP, on a real SQLite database (its real
//! SQLCipher `history.sqlite`) or a real PostgreSQL database in the
//! single-owner mode; real test vaults (`ah_vault::Vault`, created with a
//! test passphrase in a temporary directory, never the OS keystore); real
//! bundles written by the real export (`export_bundle_from`, over a real
//! device store, signed by the vault). The departures, each justified:
//!
//! * The SQLite hub's history master key comes from a fixed test key source
//!   (`FixedKeys`) instead of the OS keystore, which a test must not touch
//!   (`specs/Encrypted-Chat-History-Database.md` § "Keys in tests").
//! * A `browser-automation` chat (origin `agent_ask`) is put into its bundle
//!   with the real `BundleBuilder` from the real stored entry
//!   (`bundle_entry_from`), because export selects human chats only, and the
//!   writers that send such chats (the sync and the creation-time send) are
//!   not part of this step.
//! * The `ah` binary is not run: `ah chat-history sync`, which posts to this
//!   route, is a later step of HSS6. The requests are the ones the spec
//!   gives the route.
//! * The rate limit test lowers the limits
//!   (`ServerConfig::session_import_rate_limit`) so two requests reach them.
//! * The oversized-body cases write HTTP/1.1 by hand over TCP, so a test can
//!   announce a body it never sends and observe the answer before it would.
//! * The missing history key is a key source that fails (`MissingKeys`):
//!   the production loader's failure modes (a locked Keychain, an absent
//!   Secret Service) cannot be produced on demand on a test host, and what is
//!   under test is the route's answer to any loader failure, as in
//!   `handlers::chat_history`'s own `FailingKeys`.
//! * The history index "still opening" is the real background open, held at
//!   its start by a `test-support` hook
//!   (`SessionIndexService::hold_background_open`) until the test releases
//!   it. The real slow open is the first open after an upgrade, which
//!   migrates a large legacy history for minutes or hours; holding the real
//!   open reproduces its state without building such a history.
//! * The genuine store failure is a real one: a `history.sqlite` that is not
//!   a database, and on PostgreSQL the content store's `conversations` table
//!   renamed under the running hub.
//! * The route's log line is read from a capturing `tracing` subscriber this
//!   process installs once ([`captured_logs`]): the hub runs in the test's
//!   process, and its log is what an operator traces a bad bundle by.

#![allow(dead_code)]

use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use ah_local_db::chat_history::{
    BundleBuilder, BundleEntry, BundleExportFilter, BundleHeader, BundleTrust, ChatAeadCipher,
    ChatConversationPayload, ChatOrigin, ChatRole, ChatSourceCapture, ChatSurface, ChatTurn,
    EncryptedChatHistoryStore, bundle_entry_from, export_bundle_from,
};
use ah_local_db::history::{ChatSessionStore, PgContentStore};
use ah_local_db::{ChatHistoryKeySource, ChatHistoryResult, Database, HistoryScope, SymmetricKey};
use ah_rest_server::{
    DeploymentMode, Server, ServerConfig,
    config::SessionImportRateLimitConfig,
    data_auth::UiCredentialKind,
    dependencies::DefaultServerDependencies,
    handlers::chat_history_import::{CHAT_HISTORY_IMPORT_PATH, ChatHistoryVault},
    recording_upload_auth::{
        RECORDING_UPLOAD_TOKEN_TTL, RecordingUploadTokens, SessionImportGrant,
    },
    sdk_auth::SdkTokenIssuer,
};
use reqwest::{Client, StatusCode};
use serde_json::Value;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::task::JoinHandle;

pub const JWT_SECRET: &str = "chat-import-route-test-secret-do-not-use-in-production";
pub const OWNER_KEY: &str = "chat-import-route-owner-api-key";
/// A per-user API key (`[auth.api_keys]`), attributed to [`KEY_USER`].
pub const USER_KEY: &str = "chat-import-route-per-user-api-key";
/// The user [`USER_KEY`] attributes requests to.
pub const KEY_USER: &str = "fixture-key-user";
/// The test vaults' passphrase.
pub const PASS: &str = "chat import route test vault passphrase";
/// The device header of the requests (the sending device's id).
pub const DEVICE_HEADER: &str = "X-AH-Device-Id";
/// The route's body limit (80 MiB).
pub const BODY_LIMIT: u64 = 80 * 1024 * 1024;
/// The bundle media type.
pub const AHH_MEDIA_TYPE: &str = "application/vnd.agent-harbor.ahh";

/// The SQLite hub's history master key: a fixed test key (module docs).
/// Public for the suites that read a hub's history through its store
/// (`crates/ah-cli/tests/common/chat_history_hub_sync.rs`).
#[derive(Debug)]
pub struct FixedKeys;

impl ChatHistoryKeySource for FixedKeys {
    fn load_master_key(&self) -> ChatHistoryResult<SymmetricKey> {
        Ok(SymmetricKey::from_bytes([0x6B; 32]))
    }
}

// =============================================================================
// Vaults and bundles
// =============================================================================

/// A real vault in a temporary credentials directory, created with [`PASS`]
/// and left locked.
pub struct TestVault {
    dir: TempDir,
}

impl TestVault {
    pub fn create() -> Self {
        let dir = TempDir::new().expect("vault dir");
        let mut vault = ah_vault::Vault::open(dir.path());
        vault.create(PASS).expect("create the test vault");
        vault.lock();
        Self { dir }
    }

    pub fn dir(&self) -> &Path {
        self.dir.path()
    }

    /// The vault's identity public keys, from `umk.json` (no unlock).
    pub fn trust(&self) -> BundleTrust {
        let wrapped = ah_vault::Vault::open(self.dir.path()).read_wrapped().expect("umk.json");
        BundleTrust {
            x25519_public: wrapped.x25519_public,
            ed25519_public: wrapped.ed25519_public,
        }
    }

    /// The hub's view of this vault, unlocked with `passphrase` (a wrong one
    /// leaves it locked).
    pub fn hub_vault(&self, passphrase: &str) -> Arc<ChatHistoryVault> {
        Arc::new(ChatHistoryVault::new(
            self.dir.path().to_path_buf(),
            Some(passphrase.to_string()),
        ))
    }

    /// Sign `digest` with the vault's identity Ed25519 key.
    pub fn sign(&self, digest: &[u8; 32]) -> Result<[u8; 64], String> {
        let mut vault = ah_vault::Vault::open(self.dir.path());
        vault.unlock(PASS).map_err(|e| e.to_string())?;
        let signature = vault.sign_chat_history_bundle(digest).map_err(|e| e.to_string());
        vault.lock();
        signature
    }
}

/// The account of the invented chats (`specs/Chat-History-Sync-State.md`
/// §4.1: a ChatGPT `user.id`).
pub const ACCOUNT_KEY: &str = "id:user-Ch4tImp0rtRouteAccount01";

/// One invented chat, as a device's store keeps it. `phrase` is a word of
/// its answer, which a search on the hub must find.
pub fn chat(id: &str, phrase: &str, captured: bool) -> BundleEntry {
    let mut extra_metadata = std::collections::BTreeMap::new();
    extra_metadata.insert("session_kind".to_string(), "chat".to_string());
    BundleEntry {
        session_id: format!("chatgpt:{ACCOUNT_KEY}:{id}"),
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
                    content: format!("the answer mentions {phrase} once"),
                    created_at: None,
                    model: None,
                    citations: Vec::new(),
                },
            ],
            extra_metadata,
        },
        source: captured.then(|| ChatSourceCapture {
            provider: "chatgpt".to_string(),
            schema: "chatgpt.backend-api.conversation/v1".to_string(),
            captured_at: "2026-11-02T09:00:00.000Z".to_string(),
            body: format!("{{\"answer\":\"{phrase}\"}}"),
        }),
        account_key: Some(ACCOUNT_KEY.to_string()),
        account_email: Some("fixture.owner@example.test".to_string()),
        account_archived: false,
    }
}

/// A chat Agent Harbor's browser automation created (HSS6): origin
/// `agent_ask` with the session that asked, a provider conversation id, and
/// no recording path.
pub fn browser_chat(id: &str, phrase: &str) -> BundleEntry {
    let mut entry = chat(id, phrase, false);
    entry.origin = ChatOrigin::AgentAsk {
        in_agent_shell: true,
        incognito: false,
        ahr_session_id: Some("fixture-asking-session".to_string()),
        ahr_path: None,
    };
    entry
}

/// The phrases of the device's chats, one per chat of [`device_bundle`].
pub const PHRASES: [&str; 3] = ["quillwort", "marramgrass", "bladderwrack"];

/// A device of `vault` holding three chats: a captured human chat, a
/// page-scraped one and a browser-automation chat.
pub async fn device_store() -> (EncryptedChatHistoryStore, Vec<BundleEntry>) {
    let db = Database::open_in_memory().await.expect("device database");
    let store = EncryptedChatHistoryStore::open_with_master_key(
        db.pool().clone(),
        SymmetricKey::from_bytes([0x3C; 32]),
    )
    .await
    .expect("device store");
    let entries = vec![
        chat("conv-captured", PHRASES[0], true),
        chat("conv-scraped", PHRASES[1], false),
        browser_chat("conv-browser", PHRASES[2]),
    ];
    for entry in &entries {
        store
            .upsert_session(&entry.clone().into_upsert_request())
            .await
            .expect("seed the device store");
    }
    (store, entries)
}

/// The header of a bundle sealed to `recipient` and signed by `signer`.
fn header(recipient: &TestVault, signer: &TestVault, session_count: u32) -> BundleHeader {
    BundleHeader {
        source_device: ah_device_id::DeviceId::random().as_str().to_string(),
        recipient_device: String::new(),
        recipient_x25519_public: recipient.trust().x25519_public,
        signer_ed25519_public: signer.trust().ed25519_public,
        created_at_ms: chrono::Utc::now().timestamp_millis(),
        session_count,
    }
}

/// The device's chats as one bundle sealed to `recipient` and signed by
/// `signer`: the human chats written by the real export, then the
/// browser-automation chats read from the store as export reads its
/// sessions (`bundle_entry_from`) and appended with the real builder.
pub async fn device_bundle(
    store: &EncryptedChatHistoryStore,
    recipient: &TestVault,
    signer: &TestVault,
) -> Vec<u8> {
    // The real export, which selects human chats only.
    let exported = export_bundle_from(
        store,
        &BundleExportFilter::default(),
        header(recipient, signer, 0),
        |digest| signer.sign(digest),
    )
    .await
    .expect("export");
    assert_eq!(
        exported.session_count, 2,
        "export selects the two human chats"
    );
    // The same sessions in the same order, plus the browser chat.
    let mut ids = store.bundle_session_ids(&BundleExportFilter::default()).await.expect("ids");
    ids.push(browser_chat("conv-browser", PHRASES[2]).session_id);
    let mut entries = Vec::new();
    for id in &ids {
        entries.push(bundle_entry_from(store, id).await.expect("read").expect("stored"));
    }
    let mut builder =
        BundleBuilder::new(&header(recipient, signer, entries.len() as u32)).expect("builder");
    for entry in &entries {
        builder.push(entry).expect("push");
    }
    builder.finish(|digest| signer.sign(digest)).expect("sign")
}

// =============================================================================
// Hubs
// =============================================================================

/// Which hub a case runs against.
#[derive(Debug, Clone)]
pub enum Backend {
    /// A single-user hub over a SQLite file (its history in
    /// `history.sqlite`).
    Sqlite,
    /// A single-owner hub over a fresh PostgreSQL database (`url`).
    SingleOwnerPostgres(String),
}

/// A fresh PostgreSQL database owned by a fresh ordinary role, on the
/// cluster `DATABASE_URL` names (mandatory: without it a PostgreSQL case
/// fails rather than passing vacuously), as
/// `spend_admission_across_servers.rs` makes one.
pub struct OwnedPostgres {
    name: String,
    pub url: String,
}

impl OwnedPostgres {
    fn admin_url() -> String {
        let url = std::env::var("DATABASE_URL").expect(
            "DATABASE_URL must name the ephemeral PostgreSQL \
             (scripts/with-ephemeral-postgres.sh); refusing a vacuous pass",
        );
        assert!(
            url.starts_with("postgres"),
            "DATABASE_URL must be PostgreSQL"
        );
        url
    }

    async fn connect(url: &str) -> sqlx::AnyPool {
        sqlx::any::install_default_drivers();
        sqlx::any::AnyPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(Duration::from_secs(20))
            .connect(url)
            .await
            .unwrap_or_else(|error| panic!("connect to PostgreSQL: {error}"))
    }

    pub async fn create() -> Self {
        let admin_url = Self::admin_url();
        let name = format!("chatimp_{}", uuid::Uuid::new_v4().simple());
        let admin = Self::connect(&admin_url).await;
        for statement in [
            format!("CREATE ROLE {name} LOGIN NOSUPERUSER NOBYPASSRLS"),
            format!("CREATE DATABASE {name} OWNER {name}"),
        ] {
            sqlx::query(&statement).execute(&admin).await.expect(&statement);
        }
        admin.close().await;
        let authority = admin_url
            .split_once("://")
            .and_then(|(_, rest)| rest.split_once('@'))
            .and_then(|(_, rest)| rest.split_once('/'))
            .map(|(authority, _)| authority.to_string())
            .expect("DATABASE_URL has the shape postgres://user@host:port/db");
        Self {
            url: format!("postgres://{name}@{authority}/{name}"),
            name,
        }
    }

    pub async fn drop_it(&self) {
        let admin = Self::connect(&Self::admin_url()).await;
        let _ = sqlx::query(&format!(
            "DROP DATABASE IF EXISTS {} WITH (FORCE)",
            self.name
        ))
        .execute(&admin)
        .await;
        let _ = sqlx::query(&format!("DROP ROLE IF EXISTS {}", self.name)).execute(&admin).await;
        admin.close().await;
    }
}

/// How a hub is configured.
pub struct HubOptions {
    pub mode: DeploymentMode,
    /// The hub's vault; `None`: the hub has none.
    pub vault: Option<Arc<ChatHistoryVault>>,
    pub limits: SessionImportRateLimitConfig,
    /// The SQLite hub's history master key source; `None`: [`FixedKeys`].
    pub keys: Option<Arc<dyn ChatHistoryKeySource>>,
    /// Hold the SQLite hub's background open of its history index at its
    /// start until the test releases it ([`Hub::open_hold`]).
    pub hold_index_open: bool,
    /// Write `history.sqlite` as a file that is not a database before the
    /// SQLite hub starts, so every open of the history fails.
    pub corrupt_history: bool,
    /// Configure REST authentication (the owner's API key and the JWT
    /// secret); `false`: the hub has none, so it can verify no `ApiKey` or
    /// `Bearer` credential.
    pub rest_auth: bool,
}

impl HubOptions {
    pub fn single_user(vault: Option<Arc<ChatHistoryVault>>) -> Self {
        Self {
            mode: DeploymentMode::SingleUser,
            vault,
            limits: SessionImportRateLimitConfig::default(),
            keys: None,
            hold_index_open: false,
            corrupt_history: false,
            rest_auth: true,
        }
    }

    /// Whether the hub's history is expected to serve once it starts.
    fn history_serves(&self) -> bool {
        self.mode == DeploymentMode::SingleUser
            && self.keys.is_none()
            && !self.hold_index_open
            && !self.corrupt_history
            && self.rest_auth
    }
}

/// A key source that has no key, as a host whose OS keystore is locked or
/// absent (module documentation, "Mocks and stand-ins").
#[derive(Debug)]
pub struct MissingKeys;

impl ChatHistoryKeySource for MissingKeys {
    fn load_master_key(&self) -> ChatHistoryResult<SymmetricKey> {
        Err(ah_local_db::ChatHistoryError::KeyUnavailable(
            "fixture: the OS keystore holds no history key".to_string(),
        ))
    }
}

/// A running hub.
pub struct Hub {
    pub base_url: String,
    pub client: Client,
    pub db: Arc<Database>,
    pub sdk_tokens: Arc<SdkTokenIssuer>,
    pub ui_auth: Arc<ah_rest_server::data_auth::UiAuth>,
    pub backend: Backend,
    /// The permits that release the held index open
    /// ([`HubOptions::hold_index_open`]).
    pub open_hold: Option<Arc<tokio::sync::Semaphore>>,
    handle: JoinHandle<()>,
    _tmp: TempDir,
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

/// Start a hub over `backend` with `options`, and wait until it serves its
/// history (on SQLite the session index's first open migrates it).
pub async fn start_hub(backend: Backend, options: HubOptions) -> Hub {
    let tmp = TempDir::new().expect("hub dir");
    let history_serves = options.history_serves();
    let rest_auth = options.rest_auth;
    let mut config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        recordings_dir: Some(tmp.path().join("recordings")),
        jwt_secret: rest_auth.then(|| JWT_SECRET.to_string()),
        api_key: rest_auth.then(|| OWNER_KEY.to_string()),
        api_keys: rest_auth.then(|| HashMap::from([(USER_KEY.to_string(), KEY_USER.to_string())])),
        session_import_rate_limit: options.limits,
        chat_history_vault: options.vault,
        ..ServerConfig::default()
    };
    let deps = match &backend {
        Backend::Sqlite => {
            config.deployment_mode = options.mode;
            config.database_path = tmp.path().join("hub.sqlite").to_string_lossy().to_string();
            if options.corrupt_history {
                std::fs::write(
                    tmp.path().join("history.sqlite"),
                    b"this file is not a SQLite database, encrypted or not".repeat(512),
                )
                .expect("write a corrupt history.sqlite");
            }
            DefaultServerDependencies::new_read_only(config.clone())
                .await
                .expect("hub dependencies over SQLite")
        }
        Backend::SingleOwnerPostgres(url) => {
            assert_eq!(options.mode, DeploymentMode::SingleUser);
            assert!(
                options.keys.is_none() && !options.hold_index_open && !options.corrupt_history,
                "a PostgreSQL hub has no master key and no history file to open"
            );
            config = config.with_single_owner_postgres(url).expect("single-owner mode");
            let per_host = tmp.path().join("per-host.sqlite").to_string_lossy().to_string();
            DefaultServerDependencies::new_read_only_single_owner_postgres(config.clone(), per_host)
                .await
                .expect("hub dependencies over PostgreSQL")
        }
    };
    let (mut state, _abort_handles) = deps.into_state_with_abort_handles();
    state.chat_history_keys = options.keys.clone().unwrap_or_else(|| Arc::new(FixedKeys));
    let open_hold = options.hold_index_open.then(|| state.session_index.hold_background_open());
    let db = Arc::clone(&state.db);
    let sdk_tokens = Arc::clone(&state.sdk_tokens);
    let ui_auth = Arc::clone(&state.ui_auth);
    let server = Box::pin(Server::with_state(config, state)).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base_url = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    let hub = Hub {
        base_url,
        client: Client::new(),
        db,
        sdk_tokens,
        ui_auth,
        backend,
        open_hold,
        handle,
        _tmp: tmp,
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let ready = match options.mode {
            // A multi-tenant hub serves no history to the owner's key, and a
            // hub whose history cannot open serves none yet.
            _ if !history_serves => hub
                .client
                .get(format!("{}/api/v1/healthz", hub.base_url))
                .send()
                .await
                .is_ok_and(|r| r.status().is_success()),
            _ => hub
                .client
                .get(format!("{}/api/v1/chat-history/status", hub.base_url))
                .header("Authorization", format!("ApiKey {OWNER_KEY}"))
                .send()
                .await
                .is_ok_and(|r| r.status().is_success()),
        };
        if ready {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the hub never served its history"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    hub
}

/// A credential a request presents.
#[derive(Debug, Clone)]
pub enum Cred {
    None,
    ApiKey(String),
    Bearer(String),
    Recording(String),
    Session(String),
    Ui(String),
}

impl Cred {
    pub fn owner() -> Self {
        Cred::ApiKey(OWNER_KEY.to_string())
    }

    fn header(&self) -> Option<String> {
        match self {
            Cred::None => None,
            Cred::ApiKey(key) => Some(format!("ApiKey {key}")),
            Cred::Bearer(token) => Some(format!("Bearer {token}")),
            Cred::Recording(token) => Some(format!("AhRecordingToken {token}")),
            Cred::Session(token) => Some(format!("AhSessionToken {token}")),
            Cred::Ui(token) => Some(format!("AhUiToken {token}")),
        }
    }
}

/// A token of the enrollment's signer with `scope` (`session_import` or
/// `chat_history_import`) for an executor of tenant zero.
pub fn enrollment_token(scope: &str) -> Cred {
    let tokens = RecordingUploadTokens::from_session_secret(JWT_SECRET);
    let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();
    let grant = SessionImportGrant {
        executor_id: "fixture-executor",
        org_id: &org,
        owner_user_id: None,
    };
    let token = match scope {
        "session_import" => tokens.mint_session_import(grant, RECORDING_UPLOAD_TOKEN_TTL),
        "chat_history_import" => tokens.mint_chat_history_import(grant, RECORDING_UPLOAD_TOKEN_TTL),
        other => panic!("no such scope {other}"),
    }
    .expect("mint");
    Cred::Recording(token)
}

/// The body shape of a middleware refusal
/// ([`Answer::expect_layer_body`]).
#[derive(Debug, Clone, Copy)]
pub enum Layer {
    /// The authentication (`crate::data_auth`) and rate-limit layers'
    /// problem document (RFC 9457 `type`, `title`, `status`, `detail`).
    Problem,
    /// The tenant middleware's `{"error": "unauthorized" | "forbidden",
    /// "message"}`, for a credential it validates and does not accept.
    Tenant,
}

/// What the route answered.
#[derive(Debug)]
pub struct Answer {
    pub status: StatusCode,
    pub retry_after: Option<String>,
    pub body: Value,
}

impl Answer {
    /// The import error code of a refusal (`{"error": {"code"}}`).
    pub fn code(&self) -> Option<&str> {
        self.body.pointer("/error/code").and_then(Value::as_str)
    }

    pub fn expect(&self, status: StatusCode, code: &str, what: &str) {
        assert_eq!(self.status, status, "{what}: {self:?}");
        assert_eq!(self.code(), Some(code), "{what}: {self:?}");
    }

    /// The refusal is a middleware layer's, with that layer's body, not the
    /// route's own `{"error": {"code"}}` (`specs/Hub-Synced-Session-Search.md`
    /// § "The ingestion route", "Errors").
    pub fn expect_layer_body(&self, layer: Layer, what: &str) {
        assert_eq!(self.code(), None, "{what}: {self:?}");
        match layer {
            Layer::Problem => {
                assert!(
                    self.body["type"].as_str().is_some() && self.body["title"].as_str().is_some(),
                    "{what}: a problem document: {self:?}"
                );
                assert_eq!(
                    self.body["status"].as_u64(),
                    Some(u64::from(self.status.as_u16())),
                    "{what}: {self:?}"
                );
            }
            Layer::Tenant => {
                let kind = match self.status {
                    StatusCode::UNAUTHORIZED => "unauthorized",
                    StatusCode::FORBIDDEN => "forbidden",
                    other => panic!("{what}: the tenant layer answers no {other}: {self:?}"),
                };
                assert_eq!(self.body["error"].as_str(), Some(kind), "{what}: {self:?}");
                assert!(self.body["message"].as_str().is_some(), "{what}: {self:?}");
            }
        }
    }
}

impl Hub {
    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base_url)
    }

    /// Post `body` to the route with `cred`, as a dry run when `dry_run`.
    pub async fn post(&self, body: &[u8], cred: &Cred, dry_run: bool) -> Answer {
        self.post_typed(body, cred, dry_run, Some(AHH_MEDIA_TYPE)).await
    }

    /// [`Self::post`] with the `Content-Type` `content_type`, or none.
    pub async fn post_typed(
        &self,
        body: &[u8],
        cred: &Cred,
        dry_run: bool,
        content_type: Option<&str>,
    ) -> Answer {
        let mut url = self.url(CHAT_HISTORY_IMPORT_PATH);
        if dry_run {
            url.push_str("?dry_run=true");
        }
        let mut request = self
            .client
            .post(url)
            .header(DEVICE_HEADER, ah_device_id::DeviceId::random().as_str())
            .body(body.to_vec());
        if let Some(content_type) = content_type {
            request = request.header("Content-Type", content_type);
        }
        if let Some(header) = cred.header() {
            request = request.header("Authorization", header);
        }
        let response = request.send().await.expect("post the bundle");
        let status = response.status();
        let retry_after = response
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let text = response.text().await.expect("answer body");
        let body = serde_json::from_str(&text).unwrap_or(Value::String(text));
        Answer {
            status,
            retry_after,
            body,
        }
    }

    /// The chats the owner's history holds (both origins), by session id,
    /// with their origin kind, read through `GET /api/v1/chat-history/sessions`.
    pub async fn chats(&self, query: Option<&str>) -> Vec<(String, String)> {
        let mut url = self.url("/api/v1/chat-history/sessions?kind=chat&origin=all&limit=500");
        if let Some(q) = query {
            url.push_str("&q=");
            url.push_str(q);
        }
        let response = self
            .client
            .get(url)
            .header("Authorization", format!("ApiKey {OWNER_KEY}"))
            .send()
            .await
            .expect("list the hub's chats");
        assert_eq!(response.status(), StatusCode::OK, "list the hub's chats");
        let body: Value = response.json().await.expect("listing");
        let mut chats: Vec<(String, String)> = body["items"]
            .as_array()
            .expect("items")
            .iter()
            .map(|item| {
                (
                    item["sessionId"].as_str().expect("sessionId").to_string(),
                    item["origin"]["kind"].as_str().expect("origin").to_string(),
                )
            })
            .collect();
        chats.sort();
        chats
    }

    /// The hub's chats, which must be none.
    pub async fn assert_nothing_written(&self, what: &str) {
        assert_eq!(
            self.chats(None).await,
            Vec::new(),
            "{what}: nothing is written"
        );
    }

    /// Send raw HTTP/1.1 `head` (without the blank line) and then `body`
    /// chunks, and read the answer's status line and body: the response may
    /// arrive before the body has been sent, in which case the rest is not
    /// sent. Gives up after 30 seconds.
    pub async fn raw(&self, head: &str, chunks: impl Iterator<Item = Vec<u8>>) -> (u16, Value) {
        let addr = self.base_url.trim_start_matches("http://");
        let mut stream = tokio::net::TcpStream::connect(addr).await.expect("connect");
        stream
            .write_all(format!("{head}\r\n\r\n").as_bytes())
            .await
            .expect("send the head");
        let (mut reader, mut writer) = stream.into_split();
        let read = tokio::spawn(async move {
            let mut buf = Vec::new();
            let mut chunk = [0u8; 8192];
            loop {
                let n = reader.read(&mut chunk).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&buf[..end]).to_ascii_lowercase();
                    let length = headers
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse::<usize>().ok());
                    if let Some(length) = length {
                        if buf.len() >= end + 4 + length {
                            break;
                        }
                    }
                }
            }
            buf
        });
        for chunk in chunks {
            if read.is_finished() || writer.write_all(&chunk).await.is_err() {
                break;
            }
        }
        let buf = tokio::time::timeout(Duration::from_secs(30), read)
            .await
            .expect("an answer within 30 s")
            .expect("reader");
        let text = String::from_utf8_lossy(&buf).to_string();
        let status = text
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or_else(|| panic!("no status line in {text:?}"));
        let body = text
            .split_once("\r\n\r\n")
            .map(|(_, body)| serde_json::from_str(body).unwrap_or(Value::String(body.into())))
            .unwrap_or(Value::Null);
        (status, body)
    }
}

// =============================================================================
// The cases
// =============================================================================

fn session_ids(entries: &[BundleEntry]) -> Vec<String> {
    let mut ids: Vec<String> = entries.iter().map(|e| e.session_id.clone()).collect();
    ids.sort();
    ids
}

fn origin_kinds(entries: &[BundleEntry]) -> Vec<(String, String)> {
    let mut chats: Vec<(String, String)> = entries
        .iter()
        .map(|e| {
            let kind = match e.origin {
                ChatOrigin::Human { .. } => "human",
                ChatOrigin::AgentAsk { .. } => "agent_ask",
            };
            (e.session_id.clone(), kind.to_string())
        })
        .collect();
    chats.sort();
    chats
}

/// See the module documentation.
pub async fn imports_a_bundle_once(backend: Backend) {
    let vault = TestVault::create();
    let hub = start_hub(
        backend,
        HubOptions::single_user(Some(vault.hub_vault(PASS))),
    )
    .await;
    let (device, entries) = device_store().await;
    let bundle = device_bundle(&device, &vault, &vault).await;

    let dry = hub.post(&bundle, &Cred::owner(), true).await;
    assert_eq!(dry.status, StatusCode::OK, "dry run: {dry:?}");
    assert_eq!(dry.body["dryRun"], true, "{dry:?}");
    assert_eq!(dry.body["inserted"], 3, "{dry:?}");
    assert!(
        dry.body.get("file").is_none(),
        "the route's report has no file"
    );
    hub.assert_nothing_written("a dry run").await;

    let first = hub.post(&bundle, &Cred::owner(), false).await;
    assert_eq!(first.status, StatusCode::OK, "import: {first:?}");
    assert_eq!(first.body["dryRun"], false);
    assert_eq!(first.body["sessionCount"], 3);
    assert_eq!(
        (
            first.body["inserted"].as_u64(),
            first.body["updated"].as_u64()
        ),
        (Some(3), Some(0)),
        "{first:?}"
    );
    assert_eq!(first.body["skipped"]["total"], 0);
    for key in ["sourceDevice", "createdAt", "recipientDevice"] {
        assert!(first.body.get(key).is_some(), "{key} in {first:?}");
    }
    let mut reported: Vec<String> = first.body["sessions"]
        .as_array()
        .expect("sessions")
        .iter()
        .map(|s| {
            assert_eq!(s["action"], "inserted", "{s}");
            s["sessionId"].as_str().expect("id").to_string()
        })
        .collect();
    reported.sort();
    assert_eq!(reported, session_ids(&entries));
    let stored = hub.chats(None).await;
    assert_eq!(
        stored,
        origin_kinds(&entries),
        "every chat, with its origin"
    );
    // Searchable when the response returns: each chat's phrase finds it.
    for (phrase, entry) in PHRASES.iter().zip(&entries) {
        let hits = hub.chats(Some(phrase)).await;
        assert_eq!(
            hits.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
            vec![entry.session_id.as_str()],
            "a search for {phrase}"
        );
    }

    let again = hub.post(&bundle, &Cred::owner(), false).await;
    assert_eq!(again.status, StatusCode::OK, "second import: {again:?}");
    assert_eq!(
        (
            again.body["inserted"].as_u64(),
            again.body["updated"].as_u64(),
            again.body["skipped"]["unchanged"].as_u64(),
        ),
        (Some(0), Some(0), Some(3)),
        "a second post writes nothing: {again:?}"
    );
    for session in again.body["sessions"].as_array().expect("sessions") {
        assert_eq!(session["action"], "skipped");
        assert_eq!(session["reason"], "unchanged");
    }
    assert_eq!(hub.chats(None).await, stored, "one entry per chat");
}

/// See the module documentation.
pub async fn refuses_another_vaults_bundle(backend: Backend) {
    let hub_vault = TestVault::create();
    let other = TestVault::create();
    let (device, _) = device_store().await;
    // The hub's vault does not unlock: the route answers each bundle of
    // another vault before it would try.
    let hub = start_hub(
        backend.clone(),
        HubOptions::single_user(Some(hub_vault.hub_vault("not the passphrase"))),
    )
    .await;

    let foreign = device_bundle(&device, &other, &other).await;
    hub.post(&foreign, &Cred::owner(), false).await.expect(
        StatusCode::FORBIDDEN,
        "wrong-recipient",
        "another vault's bundle",
    );
    let forged = device_bundle(&device, &hub_vault, &other).await;
    hub.post(&forged, &Cred::owner(), false).await.expect(
        StatusCode::FORBIDDEN,
        "unknown-source",
        "a bundle signed by another vault",
    );
    let own = device_bundle(&device, &hub_vault, &hub_vault).await;
    let mut tampered = own.clone();
    let last = tampered.len() - 1;
    tampered[last] ^= 0x01;
    hub.post(&tampered, &Cred::owner(), false).await.expect(
        StatusCode::FORBIDDEN,
        "bad-signature",
        "a changed signature",
    );
    hub.post(b"not a bundle at all", &Cred::owner(), false).await.expect(
        StatusCode::BAD_REQUEST,
        "not-a-bundle",
        "a body that is not a bundle",
    );
    hub.post(&own, &Cred::owner(), false).await.expect(
        StatusCode::SERVICE_UNAVAILABLE,
        "vault-locked",
        "the hub's own bundle while its vault is locked",
    );
    hub.post(&own, &Cred::owner(), true).await.expect(
        StatusCode::SERVICE_UNAVAILABLE,
        "vault-locked",
        "a dry run while the vault is locked",
    );
    hub.assert_nothing_written("refused bundles").await;
    drop(hub);

    let no_vault = start_hub(backend, HubOptions::single_user(None)).await;
    no_vault.post(&own, &Cred::owner(), false).await.expect(
        StatusCode::SERVICE_UNAVAILABLE,
        "no-vault",
        "a hub with no vault",
    );
    no_vault.assert_nothing_written("a hub with no vault").await;
}

/// See the module documentation.
pub async fn refuses_a_session_capability_token(backend: Backend) {
    let vault = TestVault::create();
    let hub = start_hub(
        backend,
        HubOptions::single_user(Some(vault.hub_vault(PASS))),
    )
    .await;
    let (device, entries) = device_store().await;
    let bundle = device_bundle(&device, &vault, &vault).await;

    let session = hub
        .sdk_tokens
        .mint_session_capability_token(
            "fixture-agent-session",
            &[
                "llm-chat-history".to_string(),
                "session-history".to_string(),
            ],
        )
        .expect("mint a session capability token");
    let ui = hub.ui_auth.mint(UiCredentialKind::GuiToken).expect("mint a GUI token");
    for (cred, status, layer, what) in [
        (
            Cred::Session(session),
            StatusCode::FORBIDDEN,
            Layer::Problem,
            "a session capability token granted both history sources",
        ),
        (
            Cred::Ui(ui),
            StatusCode::FORBIDDEN,
            Layer::Problem,
            "the GUI's UI token",
        ),
        (
            enrollment_token("session_import"),
            StatusCode::FORBIDDEN,
            Layer::Tenant,
            "an enrollment token without the chat_history_import scope",
        ),
        (
            Cred::None,
            StatusCode::UNAUTHORIZED,
            Layer::Problem,
            "no credential",
        ),
        (
            Cred::ApiKey("not-the-owner-key".to_string()),
            StatusCode::UNAUTHORIZED,
            Layer::Tenant,
            "a wrong API key",
        ),
    ] {
        let answer = hub.post(&bundle, &cred, false).await;
        assert_eq!(answer.status, status, "{what}: {answer:?}");
        answer.expect_layer_body(layer, what);
        hub.assert_nothing_written(what).await;
    }

    let scoped = hub.post(&bundle, &enrollment_token("chat_history_import"), false).await;
    assert_eq!(
        scoped.status,
        StatusCode::OK,
        "the scoped token: {scoped:?}"
    );
    assert_eq!(scoped.body["inserted"], 3, "{scoped:?}");
    let by_key = hub.post(&bundle, &Cred::owner(), false).await;
    assert_eq!(by_key.status, StatusCode::OK, "the API key: {by_key:?}");
    assert_eq!(by_key.body["skipped"]["unchanged"], 3, "{by_key:?}");
    assert_eq!(hub.chats(None).await, origin_kinds(&entries));
}

/// See the module documentation.
pub async fn is_scoped_to_the_tenant_and_member(backend: Backend) {
    let vault = TestVault::create();
    let hub = start_hub(
        backend.clone(),
        HubOptions::single_user(Some(vault.hub_vault(PASS))),
    )
    .await;
    let (device, entries) = device_store().await;
    let bundle = device_bundle(&device, &vault, &vault).await;
    let answer = hub.post(&bundle, &Cred::owner(), false).await;
    assert_eq!(answer.status, StatusCode::OK, "{answer:?}");
    assert_eq!(hub.chats(None).await, origin_kinds(&entries));

    let tenant_zero = HistoryScope::single_user().org_id().to_string();
    match &backend {
        Backend::SingleOwnerPostgres(_) => {
            // The owner principal `single-user` of tenant zero holds them.
            let owner = PgContentStore::new(
                (*hub.db).clone(),
                HistoryScope::new(&tenant_zero, "single-user").expect("scope"),
            )
            .expect("the owner's store");
            for entry in &entries {
                assert!(
                    owner.get_session(&entry.session_id).await.expect("get").is_some(),
                    "{} is the owner's",
                    entry.session_id
                );
            }
            for (org, member) in [
                (tenant_zero.as_str(), "fixture-other-member"),
                ("22222222-2222-4222-8222-222222222222", "single-user"),
                (
                    "22222222-2222-4222-8222-222222222222",
                    "fixture-other-member",
                ),
            ] {
                let store = PgContentStore::new(
                    (*hub.db).clone(),
                    HistoryScope::new(org, member).expect("scope"),
                )
                .expect("another scope's store");
                for entry in &entries {
                    assert!(
                        store.get_session(&entry.session_id).await.expect("get").is_none(),
                        "{org}/{member} does not see {}",
                        entry.session_id
                    );
                }
                assert_eq!(
                    store.bundle_session_ids(&BundleExportFilter::default()).await.expect("ids"),
                    Vec::<String>::new(),
                    "{org}/{member} holds no chat"
                );
            }
        }
        Backend::Sqlite => {
            // A SQLite history holds tenant zero's one member only: the store
            // refuses any other scope (FSA12).
            let store = EncryptedChatHistoryStore::open_with_key_source(
                hub.db.pool().clone(),
                Arc::new(FixedKeys),
            )
            .await
            .expect("the hub's store");
            for (org, member) in [
                (tenant_zero.as_str(), "fixture-other-member"),
                ("22222222-2222-4222-8222-222222222222", ""),
            ] {
                let refused =
                    store.clone().for_scope(HistoryScope::new(org, member).expect("scope")).await;
                assert!(refused.is_err(), "{org}/{member:?} is refused");
            }
        }
    }
}

/// See the module documentation.
pub async fn refuses_an_oversized_body(backend: Backend) {
    let vault = TestVault::create();
    let hub = start_hub(
        backend,
        HubOptions::single_user(Some(vault.hub_vault(PASS))),
    )
    .await;
    let head = |framing: &str| {
        format!(
            "POST {CHAT_HISTORY_IMPORT_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\n\
             Authorization: ApiKey {OWNER_KEY}\r\nContent-Type: {AHH_MEDIA_TYPE}\r\n\
             {framing}\r\nConnection: close"
        )
    };
    // Announced over the limit, never sent: answered before it is read.
    let (status, body) = hub
        .raw(
            &head(&format!("Content-Length: {}", BODY_LIMIT + 1)),
            std::iter::empty(),
        )
        .await;
    assert_eq!(status, 413, "{body}");
    assert_eq!(body.pointer("/error/code"), Some(&Value::from("too-large")));
    // Chunked, growing past the limit (1 MiB chunks of zeros).
    let chunk = vec![0u8; 1024 * 1024];
    let frames = (0..=(BODY_LIMIT / chunk.len() as u64))
        .map(move |_| {
            let mut frame = format!("{:x}\r\n", chunk.len()).into_bytes();
            frame.extend_from_slice(&chunk);
            frame.extend_from_slice(b"\r\n");
            frame
        })
        .chain(std::iter::once(b"0\r\n\r\n".to_vec()));
    let (status, body) = hub.raw(&head("Transfer-Encoding: chunked"), frames).await;
    assert_eq!(status, 413, "{body}");
    assert_eq!(body.pointer("/error/code"), Some(&Value::from("too-large")));
    hub.assert_nothing_written("oversized bodies").await;
}

/// See the module documentation.
pub async fn limits_requests_per_credential(backend: Backend) {
    let vault = TestVault::create();
    let mut options = HubOptions::single_user(Some(vault.hub_vault(PASS)));
    options.limits = SessionImportRateLimitConfig {
        register_per_window: 1,
        register_backstop_per_window: 1,
        ..SessionImportRateLimitConfig::default()
    };
    let hub = start_hub(backend, options).await;
    let (device, _) = device_store().await;
    let bundle = device_bundle(&device, &vault, &vault).await;
    let token = enrollment_token("chat_history_import");
    let first = hub.post(&bundle, &token, true).await;
    assert_eq!(first.status, StatusCode::OK, "{first:?}");
    let second = hub.post(&bundle, &token, false).await;
    assert_eq!(second.status, StatusCode::TOO_MANY_REQUESTS, "{second:?}");
    assert!(second.retry_after.is_some(), "Retry-After: {second:?}");
    second.expect_layer_body(Layer::Problem, "a limited request");
    hub.assert_nothing_written("a limited request").await;
}

/// See the module documentation: a multi-tenant server answers
/// `501 not-served` to any request, credential or not, before it reads the
/// body. The body is announced and never sent, so a route that read it
/// would never answer.
pub async fn multi_tenant_answers_501_before_reading_the_body() {
    let vault = TestVault::create();
    let hub = start_hub(
        Backend::Sqlite,
        HubOptions {
            mode: DeploymentMode::MultiTenant,
            ..HubOptions::single_user(Some(vault.hub_vault(PASS)))
        },
    )
    .await;
    for auth in ["", "Authorization: ApiKey not-a-key\r\n"] {
        let head = format!(
            "POST {CHAT_HISTORY_IMPORT_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}\
             Content-Type: {AHH_MEDIA_TYPE}\r\nContent-Length: 4096\r\nConnection: close"
        );
        let (status, body) = hub.raw(&head, std::iter::once(b"AHH1".to_vec())).await;
        assert_eq!(status, 501, "{auth:?}: {body}");
        assert_eq!(
            body.pointer("/error/code"),
            Some(&Value::from("not-served")),
            "{body}"
        );
    }
}

/// See the module documentation: a hub without REST authentication cannot
/// verify an `ApiKey` or `Bearer` credential, so it answers `401` to one, and
/// to no credential, although it has a vault the import would unlock; the
/// session-import routes admit such a request there, this route never does.
/// Runs on SQLite: the rule is the authentication layer's, not the store's.
pub async fn refuses_a_rest_credential_without_rest_auth() {
    let vault = TestVault::create();
    let hub = start_hub(
        Backend::Sqlite,
        HubOptions {
            rest_auth: false,
            ..HubOptions::single_user(Some(vault.hub_vault(PASS)))
        },
    )
    .await;
    let (device, _) = device_store().await;
    let bundle = device_bundle(&device, &vault, &vault).await;
    for (cred, what) in [
        (Cred::owner(), "an API key"),
        (Cred::Bearer("any-token".to_string()), "a Bearer token"),
        (Cred::None, "no credential"),
    ] {
        let answer = hub.post(&bundle, &cred, false).await;
        assert_eq!(
            answer.status,
            StatusCode::UNAUTHORIZED,
            "{what}: {answer:?}"
        );
        // The problem document is the authentication layer's answer: the
        // handler, which alone reads the body, opens the vault and writes,
        // answers only `{"error": {"code"}}`.
        answer.expect_layer_body(Layer::Problem, what);
    }
}

/// `entries` as one bundle sealed to `recipient` and signed by `signer`,
/// written with the real builder.
pub fn bundle_of(entries: &[BundleEntry], recipient: &TestVault, signer: &TestVault) -> Vec<u8> {
    let mut builder =
        BundleBuilder::new(&header(recipient, signer, entries.len() as u32)).expect("builder");
    for entry in entries {
        builder.push(entry).expect("push");
    }
    builder.finish(|digest| signer.sign(digest)).expect("sign")
}

/// See the module documentation.
pub async fn refuses_another_media_type(backend: Backend) {
    let vault = TestVault::create();
    let hub = start_hub(
        backend,
        HubOptions::single_user(Some(vault.hub_vault(PASS))),
    )
    .await;
    let (device, _) = device_store().await;
    let bundle = device_bundle(&device, &vault, &vault).await;
    for content_type in [
        None,
        Some("application/octet-stream"),
        Some("application/json"),
        Some("application/vnd.agent-harbor.ahh2"),
        Some("application/vnd.agent-harbor"),
        Some("text/plain; profile=application/vnd.agent-harbor.ahh"),
    ] {
        let answer = hub.post_typed(&bundle, &Cred::owner(), false, content_type).await;
        answer.expect(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "unsupported-media-type",
            &format!("Content-Type {content_type:?}"),
        );
        assert!(
            answer.body.pointer("/error/message").and_then(Value::as_str).is_some(),
            "a message: {answer:?}"
        );
    }
    hub.assert_nothing_written("bodies of another media type").await;

    // Refused before the body is read: it is announced and never sent, so a
    // route that read it would never answer.
    let (status, body) = hub
        .raw(
            &format!(
                "POST {CHAT_HISTORY_IMPORT_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\n\
                 Authorization: ApiKey {OWNER_KEY}\r\nContent-Type: application/json\r\n\
                 Content-Length: 4096\r\nConnection: close"
            ),
            std::iter::once(b"AHH1".to_vec()),
        )
        .await;
    assert_eq!(status, 415, "{body}");
    assert_eq!(
        body.pointer("/error/code"),
        Some(&Value::from("unsupported-media-type")),
        "{body}"
    );

    // The media type's essence is compared without regard to case, and its
    // parameters are ignored.
    let answer = hub
        .post_typed(
            &bundle,
            &Cred::owner(),
            true,
            Some("Application/VND.Agent-Harbor.AHH ; charset=binary"),
        )
        .await;
    assert_eq!(answer.status, StatusCode::OK, "{answer:?}");
    assert_eq!(answer.body["inserted"], 3, "{answer:?}");
    hub.assert_nothing_written("a dry run").await;
}

/// See the module documentation.
pub async fn accepts_a_bundle_over_two_mib(backend: Backend) {
    let vault = TestVault::create();
    let hub = start_hub(
        backend,
        HubOptions::single_user(Some(vault.hub_vault(PASS))),
    )
    .await;
    // Hex of random bytes compresses to about half, so 8 MiB of it seals to
    // well over axum's default 2 MiB body limit.
    let mut answer = String::with_capacity(8 * 1024 * 1024 + 64);
    while answer.len() < 8 * 1024 * 1024 {
        answer.push_str(&uuid::Uuid::new_v4().simple().to_string());
    }
    let mut entry = chat("conv-large", "sphagnum", false);
    entry.payload.turns[1].content = format!("the answer mentions sphagnum once {answer}");
    let bundle = bundle_of(std::slice::from_ref(&entry), &vault, &vault);
    assert!(
        bundle.len() > 3 * 1024 * 1024,
        "the bundle is {} bytes, over 2 MiB",
        bundle.len()
    );
    let imported = hub.post(&bundle, &Cred::owner(), false).await;
    assert_eq!(imported.status, StatusCode::OK, "{imported:?}");
    assert_eq!(imported.body["inserted"], 1, "{imported:?}");
    assert_eq!(
        hub.chats(None).await,
        vec![(entry.session_id.clone(), "human".to_string())]
    );
}

/// Post `bundle` until the hub stops answering `503 index-opening`, and
/// return the first other answer. The window is the history index's
/// background open plus, when that open fails, its back-off of a few
/// seconds; an open that fails on a corrupt `history.sqlite` takes about
/// ten seconds on a loaded host, so the bound is generous.
async fn post_past_opening(hub: &Hub, bundle: &[u8]) -> Answer {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
    loop {
        let answer = hub.post(bundle, &Cred::owner(), false).await;
        if answer.code() != Some("index-opening") {
            return answer;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the hub still answers index-opening: {answer:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// See the module documentation (SQLite only: a PostgreSQL hub has no
/// master key and no history file to open).
pub async fn answers_503_while_the_index_opens() {
    let vault = TestVault::create();
    let mut options = HubOptions::single_user(Some(vault.hub_vault(PASS)));
    options.hold_index_open = true;
    let hub = start_hub(Backend::Sqlite, options).await;
    let (device, _) = device_store().await;
    let bundle = device_bundle(&device, &vault, &vault).await;
    for dry_run in [false, true] {
        let answer = hub.post(&bundle, &Cred::owner(), dry_run).await;
        answer.expect(
            StatusCode::SERVICE_UNAVAILABLE,
            "index-opening",
            "a bundle while the history index opens",
        );
    }
    // Release the open: the same bundle is then imported, once.
    hub.open_hold.as_ref().expect("held").add_permits(1);
    let answer = post_past_opening(&hub, &bundle).await;
    assert_eq!(answer.status, StatusCode::OK, "{answer:?}");
    assert_eq!(answer.body["inserted"], 3, "{answer:?}");
}

/// See the module documentation (SQLite only, as above).
pub async fn answers_503_without_the_history_key() {
    let vault = TestVault::create();
    let mut options = HubOptions::single_user(Some(vault.hub_vault(PASS)));
    options.keys = Some(Arc::new(MissingKeys));
    let hub = start_hub(Backend::Sqlite, options).await;
    let (device, _) = device_store().await;
    let bundle = device_bundle(&device, &vault, &vault).await;
    let answer = post_past_opening(&hub, &bundle).await;
    answer.expect(
        StatusCode::SERVICE_UNAVAILABLE,
        "history-key-missing",
        "a hub without its history key",
    );
    // And so on every later request while the key stays missing.
    hub.post(&bundle, &Cred::owner(), true).await.expect(
        StatusCode::SERVICE_UNAVAILABLE,
        "history-key-missing",
        "a dry run on a hub without its history key",
    );
}

/// See the module documentation.
pub async fn keeps_500_for_a_store_failure(backend: Backend) {
    let vault = TestVault::create();
    let (device, _) = device_store().await;
    let bundle = device_bundle(&device, &vault, &vault).await;
    match &backend {
        Backend::Sqlite => {
            let mut options = HubOptions::single_user(Some(vault.hub_vault(PASS)));
            options.corrupt_history = true;
            let hub = start_hub(backend.clone(), options).await;
            // The failed background open backs off for a few seconds
            // ("not ready"); the request's own open then fails.
            let answer = post_past_opening(&hub, &bundle).await;
            answer.expect(
                StatusCode::INTERNAL_SERVER_ERROR,
                "store-error",
                "a history.sqlite that is not a database",
            );
        }
        Backend::SingleOwnerPostgres(url) => {
            let hub = start_hub(
                backend.clone(),
                HubOptions::single_user(Some(vault.hub_vault(PASS))),
            )
            .await;
            // The content store's table goes away under the hub.
            let owner = OwnedPostgres::connect(url).await;
            sqlx::query("ALTER TABLE conversations RENAME TO conversations_moved_away")
                .execute(&owner)
                .await
                .expect("move the content store's table away");
            owner.close().await;
            hub.post(&bundle, &Cred::owner(), false).await.expect(
                StatusCode::INTERNAL_SERVER_ERROR,
                "store-error",
                "a content store whose table is gone",
            );
        }
    }
}

// =============================================================================
// The uploader
// =============================================================================

/// A buffer the capturing subscriber writes the process's log lines to.
#[derive(Clone, Default)]
pub struct CapturedLogs(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for CapturedLogs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("log buffer").extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturedLogs {
    type Writer = CapturedLogs;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

impl CapturedLogs {
    /// The log lines written so far that contain every one of `needles`.
    pub fn lines_with(&self, needles: &[&str]) -> Vec<String> {
        String::from_utf8_lossy(&self.0.lock().expect("log buffer"))
            .lines()
            .filter(|line| needles.iter().all(|needle| line.contains(needle)))
            .map(str::to_string)
            .collect()
    }
}

/// The process's log, captured by a global subscriber installed on first use
/// (module documentation, "Mocks and stand-ins"). Global, not per thread:
/// the hub logs from the runtime's worker threads.
pub fn captured_logs() -> CapturedLogs {
    static CAPTURED: std::sync::OnceLock<CapturedLogs> = std::sync::OnceLock::new();
    CAPTURED
        .get_or_init(|| {
            let logs = CapturedLogs::default();
            let subscriber = tracing_subscriber::fmt()
                .with_writer(logs.clone())
                .with_ansi(false)
                .with_max_level(tracing::Level::INFO)
                .finish();
            tracing::subscriber::set_global_default(subscriber)
                .expect("the test process's only subscriber");
            logs
        })
        .clone()
}

/// See the module documentation.
pub async fn records_the_uploader(backend: Backend) {
    let logs = captured_logs();
    let vault = TestVault::create();
    let hub = start_hub(
        backend,
        HubOptions::single_user(Some(vault.hub_vault(PASS))),
    )
    .await;
    let (device, _) = device_store().await;
    let bundle = device_bundle(&device, &vault, &vault).await;

    // A login session, as `ah login` obtains one for the owner's key.
    let exchanged = hub
        .client
        .post(hub.url("/api/v1/auth/api-key/session"))
        .header("Authorization", format!("ApiKey {OWNER_KEY}"))
        .send()
        .await
        .expect("exchange the owner's key for a session");
    assert_eq!(exchanged.status(), StatusCode::OK, "the session exchange");
    let session: Value = exchanged.json().await.expect("the session");
    let access_token = session["access_token"].as_str().expect("an access token").to_string();

    for (cred, expected, logged) in [
        (
            enrollment_token("chat_history_import"),
            serde_json::json!({"kind": "enrollment", "executorId": "fixture-executor"}),
            "uploader=enrollment executor fixture-executor",
        ),
        (
            Cred::owner(),
            serde_json::json!({"kind": "api-key", "principal": "single-user"}),
            "uploader=api-key single-user",
        ),
        (
            Cred::ApiKey(USER_KEY.to_string()),
            serde_json::json!({"kind": "api-key", "principal": KEY_USER}),
            "uploader=api-key fixture-key-user",
        ),
        (
            Cred::Bearer(access_token.clone()),
            serde_json::json!({"kind": "login-session", "principal": "single-user"}),
            "uploader=login-session single-user",
        ),
    ] {
        let answer = hub.post(&bundle, &cred, true).await;
        assert_eq!(answer.status, StatusCode::OK, "{logged}: {answer:?}");
        assert_eq!(answer.body["uploader"], expected, "{logged}: {answer:?}");
        assert!(
            !logs.lines_with(&["chat_history_import", logged]).is_empty(),
            "the import's log line names the uploader ({logged})"
        );
    }

    // The scheme word repeated: the header is not one scheme word, one
    // space and a credential, so the hub refuses it `401` and attributes
    // nothing (the credential inside is the one accepted above).
    for (cred, what) in [
        (Cred::ApiKey(format!("ApiKey {USER_KEY}")), "ApiKey ApiKey"),
        (
            Cred::Bearer(format!("Bearer {access_token}")),
            "Bearer Bearer",
        ),
    ] {
        let answer = hub.post(&bundle, &cred, true).await;
        assert_eq!(
            answer.status,
            StatusCode::UNAUTHORIZED,
            "{what}: a repeated scheme word is refused: {answer:?}"
        );
    }

    // A refused bundle is traced to its uploader too: the hub's log names
    // who sent it.
    let mut forged = bundle.clone();
    let last = forged.len() - 1;
    forged[last] ^= 0x01;
    let refused = hub.post(&forged, &enrollment_token("chat_history_import"), false).await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{refused:?}");
    assert!(
        !logs
            .lines_with(&[
                "chat_history_import_refused",
                "uploader=enrollment executor fixture-executor",
                "bad-signature",
            ])
            .is_empty(),
        "the refusal's log line names the uploader"
    );
    hub.assert_nothing_written("dry runs and a refused bundle").await;
}
