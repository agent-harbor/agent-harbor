// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet-Session-Archive FSA5: the server's full-content session index and
//! session search (`specs/Fleet-Session-Archive.md` §4,
//! `specs/Federated-Session-Search.md` §3.3 and §5).
//!
//! Every test but the last drives a real `ah-rest-server`, started by the
//! test on a real SQLite database file and a real recordings directory, with
//! indexing on upload turned on. Imported sessions reach it through the real
//! import path: a synthetic Claude Code transcript is converted by the import
//! pipeline (`ah_cli::session_import::convert_native_session`, FSA3),
//! registered with `POST /api/v1/sessions/import` and uploaded through
//! `recording/append` and `recording/finalize` (FSA4), as an executor's
//! `ah session import --upload` will. Live sessions upload through the same
//! recording routes without a registration.
//!
//! * A PR URL that appears only in a tool result finds its session; a
//!   sentence of a PR body, passed to `gh pr create` in a tool call, finds the
//!   session that created the PR ahead of sessions that merely listed PRs;
//!   the hits carry the origin fields, and no `imported` kind (FSA10).
//! * A live session's text is found after an append, before any finalize.
//! * A direct session's and a continuation's hits report no filesystem
//!   snapshots, and neither is under recording generations; a hit reports
//!   snapshots once its session has a head snapshot or a timeline snapshot
//!   (FSA10: the property comes from the session's snapshot state).
//! * Repeated appends and finalizes never index an event twice.
//! * A re-import resets the session's index entry.
//! * On a multi-tenant server, another tenant finds nothing of the session
//!   and cannot excerpt it, and the personal chat history routes
//!   (`/api/v1/chat-history/*`, `/api/v1/history/*`) refuse a member of a
//!   server over SQLite with `403` (FSA12: SQLite holds tenant zero's one
//!   member only; a server over PostgreSQL serves members from its content
//!   store, `ah-rest-server --test chat_history_tenant_scope_pg`), while
//!   `POST /api/v1/history/sync` stays daemon-only (`501`).
//! * The CLI (`ah search --sessions`, table and JSON, and
//!   `ah session show --around`) prints what the server found, run as the
//!   real `ah` binary in an isolated environment.
//! * HSS3 (`specs/CLI/search.md`, `specs/Hub-Synced-Session-Search.md` "The
//!   CLI (HSS3)"), with the same binary: a query with a language error or
//!   an operator the hub does not serve is refused before the hub is asked
//!   (exit 2; a caret under the operator, or the error objects in JSON and
//!   JSONL; an exclusion `-word` among them), against a port where nothing listens so that a request that
//!   was sent would fail with exit 1 instead; `--help-query` lists every
//!   catalogue key and example; against a real server, `--agent` and its
//!   operator (`agent:`, `@`, `?agent:`) send the same request and find the
//!   same hits, every output form carries its documented fields and the
//!   resume command of each hit, `--count` and `--ids-only` print what they
//!   say, and the exit status is 0 with hits and 3 without, for the search
//!   and for `ah session show --around`; an unquoted PR URL (FSA5's
//!   acceptance case) is a text term the CLI sends and that finds its
//!   session.
//! * On a single-user server without REST authentication (the loopback
//!   daemon's default) the search and the excerpt are `session-history` data
//!   endpoints (`specs/Sensitive-Data-Sources.md` § "Daemon authentication as
//!   implemented (SDS5)"): an unauthenticated caller and an unverifiable
//!   `ApiKey` are refused, a UI token and a session token listing the source
//!   are admitted, a token without it is refused, every read is charged to
//!   the principal's budget and audited, and a credential in a session's
//!   text is masked in hits and excerpts.
//! * On Linux, the real `ah` binary runs `ah search --sessions` and `ah
//!   session show --around` against a real daemon it starts in a namespace of
//!   its own (`common/private_daemon.rs`), minting a connection-bound GUI
//!   token over the daemon's real control socket, while a plain request to
//!   the same daemon is refused.
//!
//! The last test runs the index operations on PostgreSQL (`DATABASE_URL`,
//! the ephemeral cluster the test recipes provide; its absence fails the
//! test rather than skipping it), through the index a PostgreSQL server
//! uses, the history content store's (`PgSessionIndex`), so the PostgreSQL
//! migration and SQL are exercised: tenant-scoped search, append without
//! double indexing, the backlog query, the excerpt, a rebuild in place, and
//! the sealed index's tables gone.
//!
//! # Mocks
//!
//! One: the chat history master key comes from a fixed in-test key source
//! (`FixedKeys`) instead of the OS credential store. The index is sealed
//! under that key; a test must neither read nor provision a key in the
//! developer's keychain, and the key loader has its own tests
//! (`ah_local_db::chat_history_keys`). Multi-tenant uploads use
//! `session_import` tokens minted with the server's own signer (the
//! gateway's issuing function is tested in `recording_upload_auth`), and
//! searches use JWTs signed with the server's secret, as FSA4's suite does.
//! On the server without REST authentication, UI credentials are minted
//! directly from the server's `UiAuth` store and session tokens from its
//! issuer, the stores the control socket and the executor mint into (the
//! control socket's own minting is exercised by the real-daemon test). The
//! real daemon of the last CLI test keeps its history key in a key file the
//! test writes, since the test must not touch the host's credential store;
//! the session bus is absent from its environment, so the loader finds no
//! Secret Service. All transcripts, keys and credentials are synthetic.

use ah_process_output::ReliableOutput;
#[path = "common/failure_log.rs"]
mod failure_log;
#[path = "common/private_daemon.rs"]
mod private_daemon;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;
use std::time::Duration;

use ah_cli::session_file_cmd::SessionFileAgent;
use ah_cli::session_import::{ConvertedSession, ImportOptions, convert_native_session};
use ah_config_types::data_sources::{
    DataAccessPolicy, HumanAccess, LLM_CHAT_HISTORY_SOURCE, ReadBudget, SESSION_HISTORY_SOURCE,
    SourceAccessPolicy, SourceAgentPolicy,
};
use ah_local_db::chat_history::{
    ChatAeadCipher, ChatConversationPayload, ChatOrigin, ChatRole, ChatSessionAccount, ChatSurface,
    ChatTurn, UpsertChatSessionRequest,
};
use ah_local_db::history::SessionIndexStore;
use ah_local_db::{
    ChatHistoryKeySource, ChatHistoryResult, Database, EncryptedChatHistoryStore, IndexedTurnKind,
    PoolConfig, PostgresConfig, SessionIndexAppend, SessionIndexAppendOutcome,
    SessionIndexBacklogScope, SessionIndexDocument, SessionIndexEntry, SessionIndexMetadata,
    SessionIndexQuery, SslMode, SymmetricKey, TenantContext,
};
use ah_recorder::format::{RecAgentEvent, Record};
use ah_rest_api_contract::{
    DIRECT_SESSION_ORIGIN_HEADER, RECORDING_GENERATION_HEADER, SessionEvent, SessionToolStatus,
    SessionToolUseEvent,
};
use ah_rest_server::{
    DeploymentMode, Server, ServerConfig,
    data_auth::{UiAuth, UiCredentialKind},
    dependencies::DefaultServerDependencies,
    recording_upload_auth::{
        RECORDING_UPLOAD_TOKEN_TTL, RecordingUploadTokens, SessionImportGrant,
    },
    sdk_auth::SdkTokenIssuer,
};
use failure_log::FailureLog;
use jsonwebtoken::{EncodingKey, Header, encode};
use reqwest::{Client, StatusCode};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::{net::TcpListener, task::JoinHandle};

const SUITE: &str = "session_search_server";
const AHR_FRAMES_CONTENT_TYPE: &str = "application/vnd.ah.ahr-frames";
const TEST_JWT_SECRET: &str = "fsa5-test-secret-key-for-jwt-signing-not-for-production";
const OWNER_KEY: &str = "fsa5-owner-api-key";
const ORG_A: &str = "aaaaaaaa-0000-4000-8000-0000000000a5";
const ORG_B: &str = "bbbbbbbb-0000-4000-8000-0000000000b5";
const ORIGIN_HOST: &str = "fsa5-synthetic-host";

/// The sentence of the synthetic PR body.
const PR_BODY_SENTENCE: &str =
    "The ledger flush now retries with jittered backoff after a lease conflict.";
/// The PR the creating session opened, and the listings show.
const CREATED_PR_URL: &str = "https://github.com/example-org/ledger/pull/4242";
/// A PR URL that appears in one session's tool output and nowhere else.
const TOOL_ONLY_PR_URL: &str = "https://github.com/example-org/ledger-tools/pull/9917";

// =============================================================================
// Harness
// =============================================================================

/// The fixed master key of the test servers (see the module docs).
#[derive(Debug)]
struct FixedKeys;

impl ChatHistoryKeySource for FixedKeys {
    fn load_master_key(&self) -> ChatHistoryResult<SymmetricKey> {
        Ok(SymmetricKey::from_bytes([0x5a; 32]))
    }
}

struct Harness {
    base_url: String,
    db: Arc<Database>,
    handle: JoinHandle<()>,
    client: Client,
    tmp: TempDir,
    ui_auth: Arc<UiAuth>,
    sdk_tokens: Arc<SdkTokenIssuer>,
    /// The SDS3 migration lock, held by the test while it stands in for a
    /// migration that is still running (see [`spawn_server_during_migration`]).
    migration_lock: Option<std::fs::File>,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

/// A real server on a SQLite file with a recordings directory, the test
/// session secret, an owner API key and indexing on upload.
async fn spawn_server(mode: DeploymentMode) -> Harness {
    spawn_server_with(mode, true, DataAccessPolicy::default()).await
}

/// [`spawn_server`], with REST authentication (the session secret and the
/// owner API key) only when `rest_auth`, and the data-access `policy`.
async fn spawn_server_with(
    mode: DeploymentMode,
    rest_auth: bool,
    policy: DataAccessPolicy,
) -> Harness {
    spawn_server_inner(mode, rest_auth, policy, false).await
}

/// A server whose first start finds legacy chat history in `daemon.sqlite`
/// to migrate, with the migration still running: the test holds
/// `history.sqlite.migrate.lock`, which the migration takes first, until it
/// takes [`Harness::migration_lock`] away. This is what the first start
/// after an upgrade looks like for as long as the copy runs.
async fn spawn_server_during_migration() -> Harness {
    spawn_server_inner(
        DeploymentMode::SingleUser,
        true,
        DataAccessPolicy::default(),
        true,
    )
    .await
}

async fn spawn_server_inner(
    mode: DeploymentMode,
    rest_auth: bool,
    policy: DataAccessPolicy,
    during_migration: bool,
) -> Harness {
    let tmp = TempDir::new().expect("tempdir");
    let recordings_dir = tmp.path().join("recordings");
    std::fs::create_dir_all(&recordings_dir).expect("recordings dir");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let config = ServerConfig {
        bind_addr: addr,
        database_path: tmp.path().join("server.sqlite").to_string_lossy().into_owned(),
        recordings_dir: Some(recordings_dir),
        deployment_mode: mode,
        jwt_secret: rest_auth.then(|| TEST_JWT_SECRET.to_string()),
        api_key: rest_auth.then(|| OWNER_KEY.to_string()),
        api_keys: rest_auth.then(HashMap::new),
        index_recordings_on_upload: true,
        data_access_policy: policy,
        ..Default::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("server deps");
    let (mut state, mut abort_handles) = deps.into_state_with_abort_handles();
    state.chat_history_keys = Arc::new(FixedKeys);
    let db = state.db.clone();
    let migration_lock = if during_migration {
        seed_legacy_history(&db).await;
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(tmp.path().join("history.sqlite.migrate.lock"))
            .expect("the migration lock file");
        lock.lock().expect("hold the migration lock");
        Some(lock)
    } else {
        None
    };
    let ui_auth = Arc::clone(&state.ui_auth);
    let sdk_tokens = Arc::clone(&state.sdk_tokens);
    let server = Server::with_state(config, state).await.expect("server");
    let server = server.bind_with_listener(listener).await.expect("listener");
    let base_url = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        server.serve().await.expect("serve");
        for abort in abort_handles.drain(..) {
            abort.abort();
        }
    });
    let client = Client::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while client
        .get(format!("{base_url}/api/v1/healthz"))
        .send()
        .await
        .map(|r| !r.status().is_success())
        .unwrap_or(true)
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "server never healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Harness {
        base_url,
        db,
        handle,
        client,
        tmp,
        ui_auth,
        sdk_tokens,
        migration_lock,
    }
}

/// Put one chat session into the legacy SDS8 `chat_sessions` of `db`, so the
/// first open of the index has a migration to run.
async fn seed_legacy_history(db: &Database) {
    let store = EncryptedChatHistoryStore::open_with_master_key(
        db.pool().clone(),
        SymmetricKey::from_bytes([0x5a; 32]),
    )
    .await
    .expect("open the legacy store");
    let turn = |turn_index: u32, role, content: &str| ChatTurn {
        turn_index,
        role,
        content: content.to_string(),
        created_at: None,
        model: None,
        citations: Vec::new(),
    };
    store
        .upsert_session(&UpsertChatSessionRequest {
            session_id: "claude:default:legacy-1".to_string(),
            provider: "claude".to_string(),
            profile_name: "default".to_string(),
            provider_conversation_id: Some("legacy-1".to_string()),
            origin: ChatOrigin::Human {
                surface: ChatSurface::Backfill,
            },
            cipher: ChatAeadCipher::Aes256Gcm,
            created_at: "2026-10-01T08:00:00.000Z".to_string(),
            updated_at: "2026-10-01T09:00:00.000Z".to_string(),
            payload: ChatConversationPayload {
                title: "Invented legacy conversation".to_string(),
                provider_url: None,
                model: None,
                turns: vec![
                    turn(0, ChatRole::User, "an invented question"),
                    turn(1, ChatRole::Assistant, "an invented answer"),
                ],
                extra_metadata: BTreeMap::new(),
            },
            source: None,
            account: Some(ChatSessionAccount {
                account_key: "archived:1".to_string(),
                label: None,
            }),
        })
        .await
        .expect("seed the legacy history");
}

#[derive(Clone)]
enum Auth {
    ApiKey(&'static str),
    Jwt(String),
    Token(String),
    /// The Electron GUI's (or the CLI's) UI token.
    Ui(String),
    /// A launched session's capability token.
    Session(String),
    /// No `Authorization` header.
    None,
}

impl Auth {
    fn apply(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match self {
            Auth::ApiKey(key) => request.header("Authorization", format!("ApiKey {key}")),
            Auth::Jwt(token) => request.header("Authorization", format!("Bearer {token}")),
            Auth::Token(token) => {
                request.header("Authorization", format!("AhRecordingToken {token}"))
            }
            Auth::Ui(token) => request.header("Authorization", format!("AhUiToken {token}")),
            Auth::Session(token) => {
                request.header("Authorization", format!("AhSessionToken {token}"))
            }
            Auth::None => request,
        }
    }
}

#[derive(Serialize)]
struct JwtClaims {
    sub: String,
    exp: usize,
    org_id: Option<String>,
    project_id: Option<String>,
    roles: Vec<String>,
}

/// A user of `org_id`.
fn jwt(org_id: &str) -> Auth {
    let claims = JwtClaims {
        sub: "fsa5-user".to_string(),
        exp: (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
        org_id: Some(org_id.to_string()),
        project_id: None,
        roles: vec!["owner".to_string()],
    };
    Auth::Jwt(
        encode(
            &Header::default(),
            &claims,
            &EncodingKey::from_secret(TEST_JWT_SECRET.as_bytes()),
        )
        .expect("jwt"),
    )
}

/// An executor's `session_import` token in `org_id`.
fn import_token(executor_id: &str, org_id: &str) -> Auth {
    Auth::Token(
        RecordingUploadTokens::from_session_secret(TEST_JWT_SECRET)
            .mint_session_import(
                SessionImportGrant {
                    executor_id,
                    org_id,
                    owner_user_id: Some("fsa5-user"),
                },
                RECORDING_UPLOAD_TOKEN_TTL,
            )
            .expect("mint"),
    )
}

// =============================================================================
// Synthetic transcripts
// =============================================================================

/// One Claude Code record of the session `session`, recorded in `cwd`.
fn claude_record(session: &str, cwd: &str, fields: Value) -> String {
    let mut record = json!({
        "parentUuid": null, "isSidechain": false, "userType": "external",
        "cwd": cwd, "sessionId": session, "version": "9.9.5", "gitBranch": "fsa5-branch",
    });
    for (key, value) in fields.as_object().expect("object") {
        record[key] = value.clone();
    }
    record.to_string()
}

/// A user turn, then an assistant turn calling Bash with `command`, then the
/// call's `output`, then a closing assistant text.
fn tool_session(session: &str, cwd: &str, ask: &str, command: &str, output: &str) -> Vec<String> {
    vec![
        claude_record(
            session,
            cwd,
            json!({"type": "user", "uuid": "u1", "timestamp": "2026-10-01T10:00:00.000Z",
                   "message": {"role": "user", "content": ask}}),
        ),
        claude_record(
            session,
            cwd,
            json!({"type": "assistant", "uuid": "a1", "parentUuid": "u1",
            "timestamp": "2026-10-01T10:00:01.000Z",
            "message": {"role": "assistant", "model": "claude-synthetic-5", "content": [
                {"type": "text", "text": "Running it."},
                {"type": "tool_use", "id": "toolu_1", "name": "Bash",
                 "input": {"command": command}},
            ]}}),
        ),
        claude_record(
            session,
            cwd,
            json!({"type": "user", "uuid": "u2", "parentUuid": "a1",
            "timestamp": "2026-10-01T10:00:02.000Z",
            "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_1",
                 "content": [{"type": "text", "text": output}], "is_error": false},
            ]}}),
        ),
        claude_record(
            session,
            cwd,
            json!({"type": "assistant", "uuid": "a2", "parentUuid": "u2",
                   "timestamp": "2026-10-01T10:00:03.000Z",
                   "message": {"role": "assistant", "model": "claude-synthetic-5",
                               "content": [{"type": "text", "text": "Done."}]}}),
        ),
    ]
}

/// The session that opened the PR: its body is in the `gh pr create` call.
fn creating_session(session: &str) -> Vec<String> {
    tool_session(
        session,
        "/synthetic/ledger",
        "Open a pull request for the ledger flush retry.",
        &format!(
            "gh pr create --repo example-org/ledger --title \"Retry the ledger flush\" \
             --body \"$(cat <<'EOF'\n## Summary\n{PR_BODY_SENTENCE}\nEOF\n)\""
        ),
        CREATED_PR_URL,
    )
}

/// A session that listed open PRs, the created one among them: the body is
/// only in the tool output.
fn listing_session(session: &str, cwd: &str) -> Vec<String> {
    let listing = json!([
        {"number": 4242, "title": "Retry the ledger flush", "url": CREATED_PR_URL,
         "body": format!("## Summary\n{PR_BODY_SENTENCE}")},
        {"number": 4243, "title": "Unrelated", "url": "https://github.com/example-org/ledger/pull/4243",
         "body": "Nothing to see."},
    ]);
    tool_session(
        session,
        cwd,
        "Which pull requests are open?",
        "gh pr list --repo example-org/ledger --json number,title,url,body",
        &listing.to_string(),
    )
}

fn write_lines(path: &Path, lines: &[String]) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("fixture dir");
    std::fs::write(path, lines.join("\n") + "\n").expect("write fixture");
}

/// `<root>/projects/-synthetic/<session>.jsonl` holding `lines`.
fn fixture(root: &Path, session: &str, lines: &[String]) -> PathBuf {
    let path = root.join("projects/-synthetic").join(format!("{session}.jsonl"));
    write_lines(&path, lines);
    path
}

// =============================================================================
// Import and upload
// =============================================================================

/// What a registration answered.
struct Imported {
    session_id: String,
    generation: u64,
    origin_node: String,
    last_seq: u32,
    native_session_id: String,
}

/// The registration body of a converted session.
fn registration(converted: &ConvertedSession, native: &Path, device_id: Option<&str>) -> Value {
    let bytes = std::fs::read(native).expect("read native");
    let covered = &bytes[..usize::try_from(converted.stats.covered_bytes).expect("covered")];
    let provenance = &converted.provenance;
    let mut body = json!({
        "agent": "claude-code",
        "native_session_id": provenance.native_session_id,
        "origin_host": provenance.origin_host,
        "native_path": provenance.native_path.to_string_lossy(),
        "agent_version": provenance.agent_version,
        "model": provenance.model,
        "cwd": provenance.cwd,
        "converter_version": provenance.converter_version,
        "native_len": covered.len(),
        "native_sha256": hex::encode(Sha256::digest(covered)),
        "prefix_stable": converted.prefix_stable,
    });
    if let Some(device_id) = device_id {
        body["device_id"] = json!(device_id);
    }
    body
}

/// Length-prefixed AHR frames of `records`.
fn frame_body(records: &[Record]) -> Vec<u8> {
    let mut out = Vec::new();
    for record in records {
        let mut bytes = Vec::new();
        record.write_to(&mut bytes).expect("encode record");
        out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(&bytes);
    }
    out
}

/// Append `records` (whose last sequence is `last_seq`) to a session's
/// recording, naming `generation` for an imported session.
async fn append(
    h: &Harness,
    auth: &Auth,
    session_id: &str,
    generation: Option<u64>,
    records: &[Record],
    last_seq: u32,
) -> (StatusCode, Value) {
    append_at(
        &h.client,
        &h.base_url,
        auth,
        session_id,
        generation,
        records,
        last_seq,
    )
    .await
}

/// [`append`] to the server at `base_url`.
async fn append_at(
    client: &Client,
    base_url: &str,
    auth: &Auth,
    session_id: &str,
    generation: Option<u64>,
    records: &[Record],
    last_seq: u32,
) -> (StatusCode, Value) {
    let mut request = auth
        .apply(client.post(format!(
            "{base_url}/api/v1/sessions/{session_id}/recording/append"
        )))
        .header("Content-Type", AHR_FRAMES_CONTENT_TYPE)
        .header("X-AH-Last-Event-Seq", last_seq.to_string())
        .header("X-AH-Frame-Count", records.len().to_string());
    if let Some(generation) = generation {
        request = request.header(RECORDING_GENERATION_HEADER, generation.to_string());
    }
    let response = request.body(frame_body(records)).send().await.expect("append request");
    let status = response.status();
    (
        status,
        response.json::<Value>().await.unwrap_or(Value::Null),
    )
}

async fn finalize(
    h: &Harness,
    auth: &Auth,
    session_id: &str,
    generation: Option<u64>,
    seq: u32,
) -> StatusCode {
    let mut request = auth.apply(h.client.post(format!(
        "{}/api/v1/sessions/{session_id}/recording/finalize",
        h.base_url
    )));
    if let Some(generation) = generation {
        request = request.header(RECORDING_GENERATION_HEADER, generation.to_string());
    }
    request
        .json(&json!({"final_event_seq": seq}))
        .send()
        .await
        .expect("finalize request")
        .status()
}

/// Convert the native file at `native`, register it and upload its frames in
/// two batches, then finalize: the import path end to end.
async fn import(
    h: &Harness,
    log: &mut FailureLog,
    auth: &Auth,
    device_id: Option<&str>,
    native: &Path,
) -> Imported {
    let converted = convert_native_session(
        native,
        &ImportOptions {
            source_agent: Some(SessionFileAgent::ClaudeCode),
            origin_host: Some(ORIGIN_HOST.to_string()),
        },
    )
    .await
    .expect("convert the synthetic transcript");
    let body = registration(&converted, native, device_id);
    let response = auth
        .apply(h.client.post(format!("{}/api/v1/sessions/import", h.base_url)))
        .json(&body)
        .send()
        .await
        .expect("register request");
    let status = response.status();
    let registered: Value = response.json().await.unwrap_or(Value::Null);
    log.note(&format!(
        "register {}: {status} {registered}",
        native.display()
    ));
    assert_eq!(status, StatusCode::OK, "register: {registered}");
    let imported = Imported {
        session_id: registered["session_id"].as_str().expect("session_id").to_string(),
        generation: registered["recording_generation"].as_u64().expect("generation"),
        origin_node: registered["origin_node"].as_str().expect("origin_node").to_string(),
        last_seq: converted.frames.last().map_or(0, |frame| frame.seq),
        native_session_id: converted.provenance.native_session_id.clone(),
    };
    upload(h, log, auth, &imported, &converted).await;
    imported
}

/// Upload a conversion's frames (in two batches) and finalize.
async fn upload(
    h: &Harness,
    log: &mut FailureLog,
    auth: &Auth,
    imported: &Imported,
    converted: &ConvertedSession,
) {
    let records: Vec<Record> = converted
        .frames
        .iter()
        .map(|frame| {
            Record::AgentEvent(RecAgentEvent::new(
                frame.timestamp_ns,
                frame.seq,
                frame.kind_tag,
                frame.payload.clone(),
            ))
        })
        .collect();
    let split = records.len() / 2;
    for (batch, last) in [
        (
            &records[..split],
            converted.frames[..split].last().map(|f| f.seq),
        ),
        (&records[split..], converted.frames.last().map(|f| f.seq)),
    ] {
        let Some(last) = last else { continue };
        let (status, ack) = append(
            h,
            auth,
            &imported.session_id,
            Some(imported.generation),
            batch,
            last,
        )
        .await;
        log.note(&format!("append to {last}: {status} {ack}"));
        assert_eq!(status, StatusCode::OK, "append: {ack}");
    }
    let status = finalize(
        h,
        auth,
        &imported.session_id,
        Some(imported.generation),
        imported.last_seq,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "finalize");
}

/// `SessionEvent` frames of a live session, numbered from `first`.
fn live_records(first: u32, events: &[SessionEvent]) -> Vec<Record> {
    events
        .iter()
        .enumerate()
        .map(|(i, event)| {
            let seq = first + u32::try_from(i).expect("seq");
            Record::AgentEvent(RecAgentEvent::new(
                1_760_000_000_000_000_000 + u64::from(seq) * 1_000_000,
                seq,
                ah_recorder::format::session_event_kind_tag(event),
                serde_json::to_vec(event).expect("payload"),
            ))
        })
        .collect()
}

fn user(text: &str) -> SessionEvent {
    SessionEvent::user_input(text.to_string(), "text", None, None, 1_760_000_000_000)
}

fn assistant(text: &str) -> SessionEvent {
    SessionEvent::thought(text.to_string(), None, 1_760_000_000_000)
}

fn tool_call(name: &str, args: Value) -> SessionEvent {
    SessionEvent::ToolUse(SessionToolUseEvent {
        tool_name: name.as_bytes().to_vec(),
        tool_args: serde_json::to_vec(&args).expect("args"),
        tool_execution_id: b"call-1".to_vec(),
        status: SessionToolStatus::Started,
        timestamp: 1_760_000_000_000,
    })
}

// =============================================================================
// Search
// =============================================================================

async fn search(h: &Harness, auth: &Auth, query: &str) -> (StatusCode, Value) {
    let response = auth
        .apply(h.client.get(format!("{}/api/v1/search/sessions", h.base_url)))
        .query(&[("q", query)])
        .send()
        .await
        .expect("search request");
    let status = response.status();
    (
        status,
        response.json::<Value>().await.unwrap_or(Value::Null),
    )
}

/// The session ids of a search's hits, best first.
fn hit_ids(body: &Value) -> Vec<String> {
    body["hits"]
        .as_array()
        .unwrap_or_else(|| panic!("hits in {body}"))
        .iter()
        .map(|hit| hit["session_id"].as_str().expect("session_id").to_string())
        .collect()
}

fn hit<'a>(body: &'a Value, session_id: &str) -> &'a Value {
    body["hits"]
        .as_array()
        .expect("hits")
        .iter()
        .find(|hit| hit["session_id"] == session_id)
        .unwrap_or_else(|| panic!("no hit for {session_id} in {body}"))
}

/// How often `marker` occurs in the session's index entry, read from the
/// store with the server's key.
async fn occurrences_in_entry(h: &Harness, org_id: &str, session_id: &str, marker: &str) -> usize {
    // The server's index store: `history.sqlite` beside a SQLite
    // `daemon.sqlite` (SDS3), the SDS8 store on PostgreSQL.
    let store = ah_local_db::history::open_history_backend(
        EncryptedChatHistoryStore::open_for_session_index(h.db.pool().clone(), Arc::new(FixedKeys))
            .await
            .expect("open the index"),
    )
    .await
    .expect("open the index store")
    .into_index();
    let mut tx = h.db.begin_tenant_tx(org_id).await.expect("tx");
    let entry = store
        .session_index_entry(tx.as_mut(), org_id, session_id)
        .await
        .expect("read the entry")
        .unwrap_or_else(|| panic!("no index entry for {session_id}"));
    tx.commit().await.expect("commit");
    entry
        .payload
        .turns
        .iter()
        .map(|turn| turn.content.matches(marker).count())
        .sum()
}

/// [`occurrences_in_entry`] once the session's entry holds `marker`, or
/// after 20 seconds: a live append is acknowledged before its frames reach
/// the index (Hub Hot-Path Performance HHP-M5, I8: a session's flusher adds
/// them after a debounce window, `ah_rest_server::session_index::APPEND_DEBOUNCE`),
/// so a test that reads the entry without searching waits for it.
async fn occurrences_once_indexed(
    h: &Harness,
    org_id: &str,
    session_id: &str,
    marker: &str,
) -> usize {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        if entry_exists(h, org_id, session_id).await {
            let found = occurrences_in_entry(h, org_id, session_id, marker).await;
            if found > 0 || tokio::time::Instant::now() >= deadline {
                return found;
            }
        } else if tokio::time::Instant::now() >= deadline {
            return occurrences_in_entry(h, org_id, session_id, marker).await;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Whether the session has an index entry.
async fn entry_exists(h: &Harness, org_id: &str, session_id: &str) -> bool {
    let store = ah_local_db::history::open_history_backend(
        EncryptedChatHistoryStore::open_for_session_index(h.db.pool().clone(), Arc::new(FixedKeys))
            .await
            .expect("open the index"),
    )
    .await
    .expect("open the index store")
    .into_index();
    let mut tx = h.db.begin_tenant_tx(org_id).await.expect("tx");
    let entry = store
        .session_index_entry(tx.as_mut(), org_id, session_id)
        .await
        .expect("read the entry");
    tx.commit().await.expect("commit");
    entry.is_some()
}

fn default_org() -> String {
    TenantContext::default().org_id().as_str().to_string()
}

// =============================================================================
// Tests
// =============================================================================

/// A PR URL that appears only in a tool result finds its session; a sentence
/// of a PR body passed to `gh pr create` finds the session that created the
/// PR ahead of the sessions that merely listed it; and an imported session's
/// hit carries its provenance (origin host, native id and path), no
/// `imported` kind (FSA10), and no filesystem snapshots.
#[tokio::test(flavor = "multi_thread")]
async fn pr_urls_and_pr_bodies_find_their_sessions_and_the_creator_ranks_first() {
    let mut log = FailureLog::new(SUITE, "pr-url-and-body");
    let h = spawn_server(DeploymentMode::SingleUser).await;
    let owner = Auth::ApiKey(OWNER_KEY);
    let device = ah_device_id::DeviceId::random();
    let root = h.tmp.path().join("native");

    // Two listings are imported before the creating session, so neither the
    // insertion order nor recency puts the creator first.
    let lister_a = import(
        &h,
        &mut log,
        &owner,
        Some(device.as_str()),
        &fixture(
            &root,
            "a1a1a1a1-0000-4000-8000-000000000001",
            &listing_session("a1a1a1a1-0000-4000-8000-000000000001", "/synthetic/triage"),
        ),
    )
    .await;
    let lister_b = import(
        &h,
        &mut log,
        &owner,
        Some(device.as_str()),
        &fixture(
            &root,
            "b2b2b2b2-0000-4000-8000-000000000002",
            &listing_session("b2b2b2b2-0000-4000-8000-000000000002", "/synthetic/review"),
        ),
    )
    .await;
    let creator_path = fixture(
        &root,
        "c3c3c3c3-0000-4000-8000-000000000003",
        &creating_session("c3c3c3c3-0000-4000-8000-000000000003"),
    );
    let creator = import(&h, &mut log, &owner, Some(device.as_str()), &creator_path).await;
    let tool_only = import(
        &h,
        &mut log,
        &owner,
        Some(device.as_str()),
        &fixture(
            &root,
            "d4d4d4d4-0000-4000-8000-000000000004",
            &tool_session(
                "d4d4d4d4-0000-4000-8000-000000000004",
                "/synthetic/tools",
                "Check the tooling build.",
                "gh run view --log",
                &format!("build passed; see {TOOL_ONLY_PR_URL} for the change"),
            ),
        ),
    )
    .await;

    // The URL in a tool result.
    let (status, body) = search(&h, &owner, TOOL_ONLY_PR_URL).await;
    log.note(&format!("url search: {status} {body}"));
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(hit_ids(&body), vec![tool_only.session_id.clone()], "{body}");
    let found = hit(&body, &tool_only.session_id);
    assert_eq!(found["session_kind"], "agent_harbor");
    assert!(found.get("imported").is_none(), "{found}");
    assert_eq!(found["origin_node"], tool_only.origin_node.as_str());
    assert_eq!(
        found["native_session_id"],
        tool_only.native_session_id.as_str()
    );
    assert_eq!(found["node_hostname"], ORIGIN_HOST);
    assert!(
        found["native_file_path"]
            .as_str()
            .is_some_and(|path| path.ends_with("d4d4d4d4-0000-4000-8000-000000000004.jsonl")),
        "{found}"
    );
    assert_eq!(found["working_directory"], "/synthetic/tools");
    assert_eq!(found["agent_type"], "claude-code");
    assert_eq!(found["has_filesystem_snapshots"], false);
    assert_eq!(found["matched_in"], "tool_result");
    assert!(
        found["matched_snippet"].as_str().is_some_and(|s| s.contains(TOOL_ONLY_PR_URL)),
        "{found}"
    );

    // The PR body: the creator first, the listings after it.
    let (status, body) = search(&h, &owner, PR_BODY_SENTENCE).await;
    log.note(&format!("body search: {status} {body}"));
    assert_eq!(status, StatusCode::OK, "{body}");
    let ids = hit_ids(&body);
    assert_eq!(
        ids.first(),
        Some(&creator.session_id),
        "the creator ranks first: {body}"
    );
    for lister in [&lister_a, &lister_b] {
        assert!(
            ids.contains(&lister.session_id),
            "a listing is found too: {body}"
        );
    }
    assert_eq!(ids.len(), 3, "{body}");
    let creator_hit = hit(&body, &creator.session_id);
    assert_eq!(creator_hit["matched_in"], "pull_request_call");
    for lister in [&lister_a, &lister_b] {
        let listed = hit(&body, &lister.session_id);
        assert_eq!(listed["matched_in"], "tool_result", "{listed}");
        assert!(
            creator_hit["score"].as_f64() > listed["score"].as_f64(),
            "{creator_hit} vs {listed}"
        );
    }

    // The created PR's URL is in the creator's tool output and in both
    // listings; all three are found.
    let (_, body) = search(&h, &owner, CREATED_PR_URL).await;
    assert_eq!(hit_ids(&body).len(), 3, "{body}");

    // A streamed search delivers the same hits, then the server's progress
    // and the end (Federated-Session-Search.md §3.1).
    let response = owner
        .apply(h.client.get(format!("{}/api/v1/search/sessions", h.base_url)))
        .query(&[("q", PR_BODY_SENTENCE), ("stream", "true")])
        .header("Accept", "text/event-stream")
        .send()
        .await
        .expect("streamed search");
    assert_eq!(
        response.headers()["content-type"].to_str().expect("content type"),
        "text/event-stream"
    );
    let text = response.text().await.expect("stream body");
    log.note(&format!("stream: {text}"));
    assert_eq!(text.matches("event: hit\n").count(), 3, "{text}");
    assert!(
        text.contains("event: progress\n") && text.contains("event: done\n"),
        "{text}"
    );
    let first_hit = text.split("event: hit\ndata: ").nth(1).expect("a hit");
    assert!(first_hit.contains(&creator.session_id), "{text}");

    // A query is required.
    let (status, _) = search(&h, &owner, "  ").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

/// A live session's text is found right after its append, before any
/// finalize; a later append's text too, and its hit is not imported.
#[tokio::test(flavor = "multi_thread")]
async fn a_live_sessions_text_is_found_after_an_append() {
    let mut log = FailureLog::new(SUITE, "live-append");
    let h = spawn_server(DeploymentMode::SingleUser).await;
    let owner = Auth::ApiKey(OWNER_KEY);
    ah_local_db::test_insert_minimal_session_row(h.db.pool(), "fsa5-live-1", &default_org())
        .await
        .expect("live session row");

    let first = live_records(
        1,
        &[
            user("Please rebalance the quokka shards before noon."),
            assistant("Rebalancing the quokka shards now."),
        ],
    );
    let (status, ack) = append(&h, &owner, "fsa5-live-1", None, &first, 2).await;
    assert_eq!(
        (status, ack["acknowledged_seq"].clone()),
        (StatusCode::OK, json!(2)),
        "{ack}"
    );
    let (status, body) = search(&h, &owner, "rebalance the quokka shards").await;
    log.note(&format!("after the first append: {status} {body}"));
    assert_eq!(hit_ids(&body), vec!["fsa5-live-1".to_string()], "{body}");
    let found = hit(&body, "fsa5-live-1");
    assert!(found.get("imported").is_none(), "{found}");
    assert_eq!(found["origin_node"], "local");
    // The row has no snapshot of any kind (FSA10: derived from the session's
    // snapshot state, not from its having been recorded live).
    assert_eq!(found["has_filesystem_snapshots"], false);
    assert!(found.get("native_session_id").is_none(), "{found}");

    let second = live_records(
        3,
        &[tool_call(
            "Bash",
            json!({"command": "echo the marmot ledger is balanced"}),
        )],
    );
    let (status, _) = append(&h, &owner, "fsa5-live-1", None, &second, 3).await;
    assert_eq!(status, StatusCode::OK);
    let (_, body) = search(&h, &owner, "marmot ledger").await;
    log.note(&format!("after the second append: {body}"));
    assert_eq!(hit_ids(&body), vec!["fsa5-live-1".to_string()], "{body}");
    assert_eq!(hit(&body, "fsa5-live-1")["matched_in"], "tool_call");
}

/// FSA10: a direct session (registered by its machine's daemon) and a
/// continuation (registered after it ran) carry null snapshot ids, so their
/// hits report no filesystem snapshots; before FSA10 every hit that was not
/// imported claimed them. Neither is under recording generations: both
/// upload through the live append path without the generation header. The
/// positive controls show the value follows the session's snapshot state: a
/// head snapshot id on the continuation's row, and a timeline snapshot of
/// the direct session in `fs_snapshots`, each turn its hit's value to
/// `true`.
#[tokio::test(flavor = "multi_thread")]
async fn direct_and_continuation_sessions_report_no_filesystem_snapshots() {
    let mut log = FailureLog::new(SUITE, "fsa10-snapshots");
    let h = spawn_server(DeploymentMode::SingleUser).await;
    let owner = Auth::ApiKey(OWNER_KEY);
    let tenant = TenantContext::default();

    // The continuation continues a session the server holds.
    ah_local_db::test_insert_minimal_session_row(h.db.pool(), "fsa10-source", &default_org())
        .await
        .expect("source session row");
    let response = owner
        .apply(h.client.post(format!(
            "{}/api/v1/sessions/fsa10-source/continuations",
            h.base_url
        )))
        .json(&json!({"agent": "claude-code", "outcome": "completed"}))
        .send()
        .await
        .expect("register the continuation");
    let status = response.status();
    let registered: Value = response.json().await.unwrap_or(Value::Null);
    log.note(&format!("continuation: {status} {registered}"));
    assert_eq!(status, StatusCode::OK, "{registered}");
    let continuation =
        registered["session_id"].as_str().expect("the continuation's id").to_string();
    let records = live_records(
        1,
        &[
            user("Continue sorting the pangolin inventory."),
            assistant("Sorting the pangolin inventory."),
        ],
    );
    let (status, ack) = append(&h, &owner, &continuation, None, &records, 2).await;
    assert_eq!(status, StatusCode::OK, "no generation needed: {ack}");

    // The direct session, registered and uploaded by its origin.
    let device = "fsa10-direct-device";
    let direct = "fsa10-direct-1";
    let response = owner
        .apply(h.client.put(format!("{}/api/v1/sessions/{direct}/direct", h.base_url)))
        .header(DIRECT_SESSION_ORIGIN_HEADER, device)
        .json(&json!({"status": "running", "agent": "claude-code"}))
        .send()
        .await
        .expect("register the direct session");
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    log.note(&format!("direct registration: {status} {body}"));
    assert!(status.is_success(), "{status} {body}");
    let records = live_records(
        1,
        &[
            user("Count the okapi sightings."),
            assistant("Counting the okapi sightings."),
        ],
    );
    let response = owner
        .apply(h.client.post(format!(
            "{}/api/v1/sessions/{direct}/recording/append",
            h.base_url
        )))
        .header(DIRECT_SESSION_ORIGIN_HEADER, device)
        .header("Content-Type", AHR_FRAMES_CONTENT_TYPE)
        .header("X-AH-Last-Event-Seq", "2")
        .header("X-AH-Frame-Count", records.len().to_string())
        .body(frame_body(&records))
        .send()
        .await
        .expect("append to the direct session");
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    log.note(&format!("direct append: {status} {body}"));
    assert_eq!(status, StatusCode::OK, "no generation needed: {body}");

    let snapshots_of = |query: &'static str, session: String| {
        let h = &h;
        let owner = owner.clone();
        async move {
            let (status, body) = search(h, &owner, query).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(hit_ids(&body), vec![session.clone()], "{body}");
            let found = hit(&body, &session);
            assert!(found.get("imported").is_none(), "{found}");
            assert!(found.get("native_session_id").is_none(), "{found}");
            found["has_filesystem_snapshots"].clone()
        }
    };
    assert_eq!(
        snapshots_of("pangolin inventory", continuation.clone()).await,
        false,
        "a continuation has no snapshots"
    );
    assert_eq!(
        snapshots_of("okapi sightings", direct.to_string()).await,
        false,
        "a direct session has no snapshots"
    );
    for session in [continuation.as_str(), direct] {
        assert_eq!(
            ah_local_db::SessionStore::new(h.db.pool(), &tenant)
                .recording_generation(session)
                .await
                .expect("read the generation"),
            None,
            "{session} is not under recording generations"
        );
    }

    // Positive controls: the snapshot state, not the kind, decides.
    sqlx::query("UPDATE sessions SET head_snapshot_id = 'fsa10-head' WHERE id = ?")
        .bind(&continuation)
        .execute(h.db.pool())
        .await
        .expect("give the continuation a head snapshot");
    ah_local_db::FsSnapshotStore::new(h.db.as_ref(), &tenant)
        .insert(&ah_local_db::FsSnapshotRecord {
            id: 0,
            session_id: direct.to_string(),
            ts: "2026-11-07T00:00:00Z".to_string(),
            provider: "fsa10-test".to_string(),
            ref_: Some("fsa10-snapshot".to_string()),
            path: None,
            parent_id: None,
            metadata: None,
        })
        .await
        .expect("record a timeline snapshot of the direct session");
    assert_eq!(
        snapshots_of("pangolin inventory", continuation.clone()).await,
        true
    );
    assert_eq!(
        snapshots_of("okapi sightings", direct.to_string()).await,
        true
    );
}

/// Retransmitted appends, overlapping batches and repeated finalizes never
/// index an event twice, for a live and an imported session.
#[tokio::test(flavor = "multi_thread")]
async fn repeated_appends_and_finalizes_never_index_an_event_twice() {
    let mut log = FailureLog::new(SUITE, "no-double-indexing");
    let h = spawn_server(DeploymentMode::SingleUser).await;
    let owner = Auth::ApiKey(OWNER_KEY);
    let org = default_org();
    ah_local_db::test_insert_minimal_session_row(h.db.pool(), "fsa5-live-2", &org)
        .await
        .expect("live session row");
    // The first user message is the session's title as well (it has no
    // prompt), so the markers are in the later events.
    let events = [
        user("Start the ocelot task."),
        assistant("UNIQUE-OCELOT-2 second"),
        assistant("UNIQUE-OCELOT-3 third"),
        assistant("UNIQUE-OCELOT-4 fourth"),
    ];
    let all = live_records(1, &events);

    // Frames 1-2, the same batch again (a retransmit), then 1-4 overlapping.
    for (records, last) in [(&all[..2], 2), (&all[..2], 2), (&all[..], 4)] {
        let (status, ack) = append(&h, &owner, "fsa5-live-2", None, records, last).await;
        log.note(&format!("append to {last}: {status} {ack}"));
        assert_eq!(status, StatusCode::OK, "{ack}");
    }
    for marker in ["UNIQUE-OCELOT-2", "UNIQUE-OCELOT-3", "UNIQUE-OCELOT-4"] {
        assert_eq!(
            occurrences_once_indexed(&h, &org, "fsa5-live-2", marker).await,
            1,
            "{marker} after the appends"
        );
    }
    // Finalize twice (the second is the idempotent repeat), then search,
    // which may rebuild a stale entry: still once each.
    for _ in 0..2 {
        assert_eq!(
            finalize(&h, &owner, "fsa5-live-2", None, 4).await,
            StatusCode::OK
        );
    }
    let (_, body) = search(&h, &owner, "UNIQUE-OCELOT-3").await;
    assert_eq!(hit_ids(&body), vec!["fsa5-live-2".to_string()], "{body}");
    for marker in ["UNIQUE-OCELOT-2", "UNIQUE-OCELOT-3", "UNIQUE-OCELOT-4"] {
        assert_eq!(
            occurrences_in_entry(&h, &org, "fsa5-live-2", marker).await,
            1,
            "{marker} after the finalizes"
        );
    }

    // An imported session, finalized a second time after its upload.
    let device = ah_device_id::DeviceId::random();
    let native = fixture(
        &h.tmp.path().join("native"),
        "e5e5e5e5-0000-4000-8000-000000000005",
        &tool_session(
            "e5e5e5e5-0000-4000-8000-000000000005",
            "/synthetic/twice",
            "UNIQUE-PANGOLIN ask",
            "echo UNIQUE-PANGOLIN-CMD",
            "UNIQUE-PANGOLIN-OUT",
        ),
    );
    let imported = import(&h, &mut log, &owner, Some(device.as_str()), &native).await;
    let status = finalize(
        &h,
        &owner,
        &imported.session_id,
        Some(imported.generation),
        imported.last_seq,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, body) = search(&h, &owner, "UNIQUE-PANGOLIN-OUT").await;
    assert_eq!(hit_ids(&body), vec![imported.session_id.clone()], "{body}");
    for marker in ["UNIQUE-PANGOLIN-CMD", "UNIQUE-PANGOLIN-OUT"] {
        assert_eq!(
            occurrences_in_entry(&h, &org, &imported.session_id, marker).await,
            1,
            "{marker}"
        );
    }
}

/// A re-import resets the session's index entry: the old recording's text is
/// gone as soon as the re-import truncates it, and the new upload's text is
/// found.
#[tokio::test(flavor = "multi_thread")]
async fn a_reimport_resets_the_sessions_index_entry() {
    let mut log = FailureLog::new(SUITE, "reimport");
    let h = spawn_server(DeploymentMode::SingleUser).await;
    let owner = Auth::ApiKey(OWNER_KEY);
    let device = ah_device_id::DeviceId::random();
    let session = "f6f6f6f6-0000-4000-8000-000000000006";
    let native = fixture(
        &h.tmp.path().join("native"),
        session,
        &tool_session(
            session,
            "/synthetic/v1",
            "the OLD-WOMBAT plan",
            "echo OLD-WOMBAT",
            "old",
        ),
    );
    let first = import(&h, &mut log, &owner, Some(device.as_str()), &native).await;
    let (_, body) = search(&h, &owner, "OLD-WOMBAT").await;
    assert_eq!(hit_ids(&body), vec![first.session_id.clone()], "{body}");

    // The native file was rewritten (not a grown prefix): the registration's
    // prefix check, the first stored-length bytes of the new file, no longer
    // matches, so the server re-imports.
    let stored_len = std::fs::read(&native).expect("v1").len();
    write_lines(
        &native,
        &tool_session(
            session,
            "/synthetic/v2",
            "the NEW-NUMBAT plan",
            "echo NEW-NUMBAT",
            "new",
        ),
    );
    let converted = convert_native_session(
        &native,
        &ImportOptions {
            source_agent: Some(SessionFileAgent::ClaudeCode),
            origin_host: Some(ORIGIN_HOST.to_string()),
        },
    )
    .await
    .expect("convert v2");
    let mut body = registration(&converted, &native, Some(device.as_str()));
    let new_bytes = std::fs::read(&native).expect("v2");
    body["native_prefix"] = json!({
        "len": stored_len,
        "sha256": hex::encode(Sha256::digest(&new_bytes[..stored_len.min(new_bytes.len())])),
    });
    let response = owner
        .apply(h.client.post(format!("{}/api/v1/sessions/import", h.base_url)))
        .json(&body)
        .send()
        .await
        .expect("re-register");
    let registered: Value = response.json().await.expect("registration");
    log.note(&format!("re-registration: {registered}"));
    assert_eq!(registered["action"], "reimport", "{registered}");
    assert_eq!(registered["session_id"], first.session_id.as_str());

    // Truncated: the old text is gone before anything is uploaded again.
    let (_, body) = search(&h, &owner, "OLD-WOMBAT").await;
    assert!(
        hit_ids(&body).is_empty(),
        "the old recording's text: {body}"
    );

    let second = Imported {
        session_id: first.session_id.clone(),
        generation: registered["recording_generation"].as_u64().expect("generation"),
        origin_node: first.origin_node.clone(),
        last_seq: converted.frames.last().map_or(0, |frame| frame.seq),
        native_session_id: first.native_session_id.clone(),
    };
    upload(&h, &mut log, &owner, &second, &converted).await;
    let (_, body) = search(&h, &owner, "NEW-NUMBAT").await;
    assert_eq!(hit_ids(&body), vec![first.session_id.clone()], "{body}");
    assert_eq!(
        hit(&body, &first.session_id)["working_directory"],
        "/synthetic/v2"
    );
    let (_, body) = search(&h, &owner, "OLD-WOMBAT").await;
    assert!(hit_ids(&body).is_empty(), "after the new upload: {body}");
}

/// On a multi-tenant server a tenant finds only its own sessions: another
/// tenant's search for the same text finds nothing, its excerpt request is
/// refused, and the personal chat history routes refuse a member `403` on
/// this SQLite-backed server (no route answers `501` any more but the
/// adapters' sync). Every admitted
/// search and excerpt is audited in the caller's organization's chain under
/// the JWT user's tenant-scoped pseudonym (FSA11), which proves the real
/// middleware stack attributes the read to the authenticated user.
#[tokio::test(flavor = "multi_thread")]
async fn search_is_scoped_to_the_callers_tenant() {
    let mut log = FailureLog::new(SUITE, "tenant-isolation");
    let h = spawn_server(DeploymentMode::MultiTenant).await;
    let root = h.tmp.path().join("native");
    let in_a = import(
        &h,
        &mut log,
        &import_token("exec-a", ORG_A),
        None,
        &fixture(
            &root,
            "a7a7a7a7-0000-4000-8000-000000000007",
            &tool_session(
                "a7a7a7a7-0000-4000-8000-000000000007",
                "/synthetic/tenant-a",
                "rotate the TENANT-SECRET-CAPYBARA keys",
                "echo rotating",
                "rotated",
            ),
        ),
    )
    .await;
    let in_b = import(
        &h,
        &mut log,
        &import_token("exec-b", ORG_B),
        None,
        &fixture(
            &root,
            "b8b8b8b8-0000-4000-8000-000000000008",
            &tool_session(
                "b8b8b8b8-0000-4000-8000-000000000008",
                "/synthetic/tenant-b",
                "an unrelated TENANT-B-HERON task",
                "echo heron",
                "done",
            ),
        ),
    )
    .await;

    let (status, body) = search(&h, &jwt(ORG_A), "TENANT-SECRET-CAPYBARA").await;
    log.note(&format!("org A: {status} {body}"));
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(hit_ids(&body), vec![in_a.session_id.clone()], "{body}");
    assert_eq!(hit(&body, &in_a.session_id)["origin_node"], "exec-a");

    let (status, body) = search(&h, &jwt(ORG_B), "TENANT-SECRET-CAPYBARA").await;
    log.note(&format!("org B: {status} {body}"));
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        hit_ids(&body).is_empty(),
        "org B finds org A's session: {body}"
    );
    let (_, body) = search(&h, &jwt(ORG_B), "TENANT-B-HERON").await;
    assert_eq!(hit_ids(&body), vec![in_b.session_id.clone()], "{body}");
    let (_, body) = search(&h, &jwt(ORG_A), "TENANT-B-HERON").await;
    assert!(
        hit_ids(&body).is_empty(),
        "org A finds org B's session: {body}"
    );

    // An excerpt of another tenant's session is refused like any other
    // session route; the owner's own excerpt works.
    let excerpt = |auth: Auth, id: String| {
        let client = h.client.clone();
        let url = format!("{}/api/v1/sessions/{id}/excerpt", h.base_url);
        async move {
            auth.apply(client.get(url))
                .query(&[("around", "TENANT-SECRET-CAPYBARA")])
                .send()
                .await
                .expect("excerpt request")
        }
    };
    let foreign = excerpt(jwt(ORG_B), in_a.session_id.clone()).await;
    assert!(
        matches!(
            foreign.status(),
            StatusCode::NOT_FOUND | StatusCode::FORBIDDEN
        ),
        "org B's excerpt of org A's session: {}",
        foreign.status()
    );
    let own = excerpt(jwt(ORG_A), in_a.session_id.clone()).await;
    assert_eq!(own.status(), StatusCode::OK);
    let own: Value = own.json().await.expect("excerpt");
    // The user message, and the metadata turn: the session has no prompt, so
    // its first user message is its title.
    assert_eq!(own["total_matches"], 2, "{own}");
    let kinds: Vec<&str> = own["windows"]
        .as_array()
        .expect("windows")
        .iter()
        .filter_map(|window| {
            window["turns"].as_array()?.iter().find(|turn| turn["matched"] == true)?["kind"]
                .as_str()
        })
        .collect();
    assert_eq!(kinds, vec!["metadata", "user_message"], "{own}");

    // FSA12 (Encrypted-Chat-History-Database.md "Tenant-scoped history",
    // "Routes"): the personal chat history routes serve a multi-tenant
    // server's members from the PostgreSQL content store; this server is
    // over SQLite, which holds tenant zero's one member only, so every route
    // refuses org A's member `403` (`EncryptedChatHistoryStore::for_scope`)
    // and none reaches the index entries of any tenant. Asked as org A, about
    // org A's own session and text, so the `403` is the scope refusal and not
    // a tenant filter. The routes' tenant and member scoping on PostgreSQL is
    // `ah-rest-server --test chat_history_tenant_scope_pg`.
    let id_a = in_a.session_id.as_str();
    for path in [
        "/api/v1/chat-history/status".to_string(),
        "/api/v1/chat-history/sessions".to_string(),
        "/api/v1/chat-history/sessions?q=TENANT-SECRET-CAPYBARA".to_string(),
        "/api/v1/chat-history/sessions?kind=coding".to_string(),
        format!("/api/v1/chat-history/sessions/{id_a}"),
        "/api/v1/chat-history/facets".to_string(),
        "/api/v1/history/sources".to_string(),
        "/api/v1/history/conversations".to_string(),
        "/api/v1/history/search?q=TENANT-SECRET-CAPYBARA".to_string(),
        format!("/api/v1/history/conversations/{id_a}"),
        format!("/api/v1/history/conversations/{id_a}/thread?message=1"),
    ] {
        let response = jwt(ORG_A)
            .apply(h.client.get(format!("{}{path}", h.base_url)))
            .send()
            .await
            .expect("personal history request");
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        log.note(&format!("GET {path}: {status} {body}"));
        assert_eq!(status, StatusCode::FORBIDDEN, "GET {path}: {body}");
        assert!(
            !body.contains("CAPYBARA") && !body.contains("rotating"),
            "GET {path} leaks session text: {body}"
        );
    }
    // The adapters' sync stays daemon-only: the route refuses a multi-tenant
    // server itself (`501`), and a REST credential earlier still (`403`, the
    // route's human-UI rule), so what is asserted is that nothing syncs.
    let response = jwt(ORG_A)
        .apply(h.client.post(format!("{}/api/v1/history/sync", h.base_url)))
        .json(&json!({}))
        .send()
        .await
        .expect("history sync request");
    let status = response.status();
    log.note(&format!("POST /api/v1/history/sync: {status}"));
    assert!(
        !status.is_success(),
        "the history sync is never served on a multi-tenant server: {status}"
    );

    // No unauthenticated search on a multi-tenant server.
    let response = h
        .client
        .get(format!("{}/api/v1/search/sessions", h.base_url))
        .query(&[("q", "TENANT-SECRET-CAPYBARA")])
        .send()
        .await
        .expect("anonymous search");
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    // FSA11: org A's chain holds its two searches and its excerpt, org B's
    // its two searches (the refused foreign excerpt served nothing and
    // charged nothing), each under the JWT user's pseudonym in that org.
    let decisions = ah_local_db::PolicyDecisionLogStore::new(&h.db);
    for (org, reads) in [(ORG_A, 3), (ORG_B, 2)] {
        let rows: Vec<_> = decisions
            .list_for_tenant(org)
            .await
            .expect("the organization's chain")
            .into_iter()
            .filter(|row| row.verb == "data-source.read")
            .collect();
        log.note(&format!("{org}: {} read records", rows.len()));
        assert_eq!(rows.len(), reads, "{org}'s read records");
        let user =
            ah_local_db::policy_decision_log::hash_actor(org, "rest-credential:user:fsa5-user");
        for row in &rows {
            assert_eq!(row.actor_id_hash, user, "{org}: the JWT user's pseudonym");
            let detail = row.detail.as_deref().unwrap_or_default();
            assert!(
                !detail.contains("fsa5-user") && !detail.contains("CAPYBARA"),
                "{detail}"
            );
        }
        decisions.verify_chain(org).await.expect("verify").expect("the chain is intact");
    }
}

/// `ah search --sessions --format json|table` and `ah session show --around`
/// against the server, run as the real `ah` binary in an isolated
/// environment.
#[tokio::test(flavor = "multi_thread")]
async fn the_cli_prints_the_servers_hits_and_an_excerpt() {
    let mut log = FailureLog::new(SUITE, "cli");
    let h = spawn_server(DeploymentMode::SingleUser).await;
    let owner = Auth::ApiKey(OWNER_KEY);
    let device = ah_device_id::DeviceId::random();
    let creator = import(
        &h,
        &mut log,
        &owner,
        Some(device.as_str()),
        &fixture(
            &h.tmp.path().join("native"),
            "c9c9c9c9-0000-4000-8000-000000000009",
            &creating_session("c9c9c9c9-0000-4000-8000-000000000009"),
        ),
    )
    .await;
    let env = CliEnv::new();
    let server = h.base_url.clone();
    let common = ["--server", server.as_str(), "--api-key", OWNER_KEY];

    let mut args = vec!["search", "--sessions", "--format", "json"];
    args.extend(common);
    args.push(PR_BODY_SENTENCE);
    let output = env.ah(&mut log, "search-json", &args).await;
    assert!(output.status.success(), "{}", combined(&output));
    let body: Value = serde_json::from_slice(&output.stdout).expect("JSON output");
    assert_eq!(hit_ids(&body), vec![creator.session_id.clone()], "{body}");
    let found = hit(&body, &creator.session_id);
    assert!(found.get("imported").is_none(), "{found}");
    assert!(found["native_session_id"].is_string(), "{found}");
    assert_eq!(
        found["origin_server"],
        server.as_str(),
        "the CLI names the server it asked"
    );

    let mut args = vec!["search", "--sessions", "--format", "table"];
    args.extend(common);
    args.push(PR_BODY_SENTENCE);
    let output = env.ah(&mut log, "search-table", &args).await;
    assert!(output.status.success(), "{}", combined(&output));
    let table = String::from_utf8_lossy(&output.stdout);
    let mut lines = table.lines();
    let header = lines.next().expect("header");
    for column in [
        "SCORE", "SESSION", "AGENT", "KIND", "ORIGIN", "UPDATED", "TITLE",
    ] {
        assert!(header.contains(column), "{table}");
    }
    let row = lines.next().expect("a row");
    assert!(
        row.contains(&creator.session_id) && row.contains("claude-code"),
        "{table}"
    );
    assert!(row.contains(" harbor "), "{table}");
    assert!(
        !table.contains(" imported ") && !table.contains(" recorded "),
        "no imported/recorded kind: {table}"
    );
    assert!(
        table.contains(&format!("native: {ORIGIN_HOST}:"))
            && table.contains("(native id c9c9c9c9-0000-4000-8000-000000000009)"),
        "the provenance line: {table}"
    );
    assert!(
        table.contains("matched in pull_request_call:") && table.contains("jittered backoff"),
        "{table}"
    );

    let mut args = vec!["session", "show"];
    args.extend(common);
    args.extend([
        creator.session_id.as_str(),
        "--around",
        "jittered backoff",
        "--context",
        "1",
    ]);
    let output = env.ah(&mut log, "show-around", &args).await;
    assert!(output.status.success(), "{}", combined(&output));
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        text.contains("1 match(es) for \"jittered backoff\""),
        "{text}"
    );
    let matched: Vec<&str> = text.lines().filter(|line| line.starts_with('>')).collect();
    assert!(
        matched
            .iter()
            .any(|line| line.contains("tool call (creates") || line.contains("pull_request_call")),
        "{text}"
    );
    assert!(
        matched.iter().any(|line| line.contains(PR_BODY_SENTENCE)),
        "{text}"
    );
    // One turn of context on each side: the assistant text before the call
    // and the call's output after it.
    assert!(
        text.contains("Running it.") && text.contains(CREATED_PR_URL),
        "{text}"
    );

    let mut args = vec!["--json", "session", "show"];
    args.extend(common);
    args.extend([creator.session_id.as_str(), "--around", "jittered backoff"]);
    let output = env.ah(&mut log, "show-around-json", &args).await;
    assert!(output.status.success(), "{}", combined(&output));
    let excerpt: Value = serde_json::from_slice(&output.stdout).expect("JSON excerpt");
    assert_eq!(excerpt["session_id"], creator.session_id.as_str());
    assert_eq!(excerpt["windows"][0]["tier"], "created", "{excerpt}");

    // Without `--around`, `show` shows the session as before, and
    // `--context` alone is refused.
    let mut args = vec!["--json", "session", "show"];
    args.extend(common);
    args.push(creator.session_id.as_str());
    let output = env.ah(&mut log, "show", &args).await;
    assert!(output.status.success(), "{}", combined(&output));
    let view: Value = serde_json::from_slice(&output.stdout).expect("JSON session");
    assert_eq!(view["id"], creator.session_id.as_str(), "{view}");
    let mut args = vec!["session", "show"];
    args.extend(common);
    args.extend([creator.session_id.as_str(), "--context", "1"]);
    let output = env.ah(&mut log, "show-context-alone", &args).await;
    assert!(!output.status.success(), "{}", combined(&output));
}

// =============================================================================
// HSS3: the CLI reads the session-search language
// =============================================================================

/// The exit status of a run (`None` when a signal ended it).
fn exit_code(output: &Output) -> Option<i32> {
    output.status.code()
}

/// A URL where nothing listens: a query the CLI sends fails there with
/// exit 1, so exit 2 proves that a refused query was never sent.
fn closed_server() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("local addr").port();
    drop(listener);
    format!("http://127.0.0.1:{port}")
}

/// `ah search --sessions` refuses a query with a language error, or with an
/// operator the hub does not serve, before it asks the hub: exit 2, the
/// caret under the operator for people, the error object for JSON and
/// JSONL. A valid query is sent (to a server that is not there: exit 1,
/// reported as JSON under `--format json`).
#[tokio::test(flavor = "multi_thread")]
async fn the_cli_refuses_a_bad_query_before_asking_the_hub() {
    let mut log = FailureLog::new(SUITE, "cli-refused-query");
    let env = CliEnv::new();
    let server = closed_server();
    let search = |extra: &[&str]| {
        let mut args = vec![
            "search",
            "--sessions",
            "--server",
            server.as_str(),
            "--api-key",
            OWNER_KEY,
        ];
        args.extend_from_slice(extra);
        args.into_iter().map(str::to_string).collect::<Vec<_>>()
    };

    // People: a caret under each operator at fault, on stderr.
    let args = search(&["retry", "fix.*test", "colour:red"]);
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = env.ah(&mut log, "refused-table", &argv).await;
    assert_eq!(exit_code(&output), Some(2), "{}", combined(&output));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.stdout.is_empty(), "{}", combined(&output));
    assert!(
        stderr.contains("regex_unsupported: ") && stderr.contains("unknown_key: "),
        "{stderr}"
    );
    assert!(
        stderr.contains("  retry fix.*test colour:red\n        ~~~^~~~~~\n"),
        "{stderr}"
    );
    assert!(
        stderr.contains("\n                  ^~~~~~~~~~\n"),
        "{stderr}"
    );
    assert!(stderr.contains("the hub was not asked"), "{stderr}");

    // JSON: the error objects, positions in characters.
    let args = search(&["--format", "json", "héllo", "ab*", "title:", "?ti"]);
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = env.ah(&mut log, "refused-json", &argv).await;
    assert_eq!(exit_code(&output), Some(2), "{}", combined(&output));
    let body: Value = serde_json::from_slice(&output.stdout).expect("JSON error document");
    assert_eq!(body["schema_version"], 1, "{body}");
    assert_eq!(body["query"], "héllo ab* title: ?ti", "{body}");
    assert_eq!(
        body["errors"],
        json!([
            {
                "code": "prefix_too_short", "operator": "*", "position": 8,
                "start": 6, "end": 9,
                "message": "A prefix search needs at least 3 letters or digits before the *"
            },
            {
                "code": "not_served", "operator": "title:", "position": 10,
                "start": 10, "end": 16,
                "message": body["errors"][1]["message"].clone()
            },
            {
                "code": "incomplete_key", "operator": "?ti", "position": 17,
                "start": 17, "end": 20,
                "message": body["errors"][2]["message"].clone()
            }
        ]),
        "{body}"
    );
    assert!(
        body["errors"][1]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("not served by this hub yet"),
        "{body}"
    );

    // JSONL: the same object on one line, as an `error` record.
    let args = search(&["--format", "jsonl", "--agent", "codex,claude-code", "retry"]);
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = env.ah(&mut log, "refused-jsonl", &argv).await;
    assert_eq!(exit_code(&output), Some(2), "{}", combined(&output));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    let record: Value = serde_json::from_str(stdout.trim()).expect("JSONL error record");
    assert_eq!(record["record"], "error", "{record}");
    assert_eq!(record["query"], "retry agent:codex,claude-code", "{record}");
    assert_eq!(record["errors"][0]["code"], "not_served", "{record}");
    assert_eq!(record["errors"][0]["operator"], "agent:", "{record}");
    assert_eq!(record["errors"][0]["position"], 6, "{record}");

    // `sort:` (an order, not a filter) is refused like any operator the hub
    // does not serve: the CLI never sorts the hits itself.
    let args = search(&["--format", "json", "retry", "sort:recent"]);
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = env.ah(&mut log, "refused-sort", &argv).await;
    assert_eq!(exit_code(&output), Some(2), "{}", combined(&output));
    let body: Value = serde_json::from_slice(&output.stdout).expect("JSON error document");
    assert_eq!(body["errors"][0]["code"], "not_served", "{body}");
    assert_eq!(body["errors"][0]["operator"], "sort:", "{body}");
    assert_eq!(body["errors"][0]["position"], 6, "{body}");

    // An exclusion is refused, never sent: today's hub reads `q` as plain
    // words and would search for the very word `-draft` excludes. Exit 2
    // against the closed port proves the hub was not asked.
    let args = search(&["--format", "json", "retry", "-draft"]);
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = env.ah(&mut log, "refused-exclusion", &argv).await;
    assert_eq!(exit_code(&output), Some(2), "{}", combined(&output));
    let body: Value = serde_json::from_slice(&output.stdout).expect("JSON error document");
    assert_eq!(body["query"], "retry -draft", "{body}");
    assert_eq!(body["errors"].as_array().map(Vec::len), Some(1), "{body}");
    assert_eq!(body["errors"][0]["code"], "not_served", "{body}");
    assert_eq!(body["errors"][0]["operator"], "-", "{body}");
    assert_eq!(body["errors"][0]["position"], 6, "{body}");
    assert_eq!(body["errors"][0]["start"], 6, "{body}");
    assert_eq!(body["errors"][0]["end"], 12, "{body}");

    // A valid query is sent: the absent server fails it with exit 1, and
    // JSON reports the failure as an error object without a position.
    let args = search(&["--format", "json", "retry"]);
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = env.ah(&mut log, "sent-json", &argv).await;
    assert_eq!(exit_code(&output), Some(1), "{}", combined(&output));
    let body: Value = serde_json::from_slice(&output.stdout).expect("JSON error document");
    assert_eq!(body["errors"][0]["code"], "request_failed", "{body}");
    assert!(body["errors"][0].get("position").is_none(), "{body}");
    let args = search(&["retry"]);
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = env.ah(&mut log, "sent-table", &argv).await;
    assert_eq!(exit_code(&output), Some(1), "{}", combined(&output));

    // `--around` reads the same language: words only.
    let output = env
        .ah(
            &mut log,
            "around-refused",
            &[
                "session",
                "show",
                "--server",
                server.as_str(),
                "--api-key",
                OWNER_KEY,
                "some-session",
                "--around",
                "backoff agent:codex",
            ],
        )
        .await;
    assert_eq!(exit_code(&output), Some(2), "{}", combined(&output));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("not_served: ") && stderr.contains("  backoff agent:codex\n          ^"),
        "{stderr}"
    );
}

/// FSA5's acceptance case through the HSS3 CLI path: the PR URL that
/// appears only in one session's tool result (the session and URL of
/// `pr_urls_and_pr_bodies_find_their_sessions_and_the_creator_ranks_first`),
/// given unquoted, is a URL term of the language, sent to the hub as text in
/// `q`, and finds that session, as a table and as JSON. Beside it, a
/// session that merely mentions other PRs is not found.
#[tokio::test(flavor = "multi_thread")]
async fn the_cli_finds_a_session_by_an_unquoted_pr_url() {
    let mut log = FailureLog::new(SUITE, "cli-pr-url");
    let h = spawn_server(DeploymentMode::SingleUser).await;
    let owner = Auth::ApiKey(OWNER_KEY);
    let device = ah_device_id::DeviceId::random();
    let root = h.tmp.path().join("native");
    let lister = "a1a1a1a1-0000-4000-8000-000000000001";
    import(
        &h,
        &mut log,
        &owner,
        Some(device.as_str()),
        &fixture(&root, lister, &listing_session(lister, "/synthetic/triage")),
    )
    .await;
    let tool_id = "d4d4d4d4-0000-4000-8000-000000000004";
    let tool_only = import(
        &h,
        &mut log,
        &owner,
        Some(device.as_str()),
        &fixture(
            &root,
            tool_id,
            &tool_session(
                tool_id,
                "/synthetic/tools",
                "Check the tooling build.",
                "gh run view --log",
                &format!("build passed; see {TOOL_ONLY_PR_URL} for the change"),
            ),
        ),
    )
    .await;
    let env = CliEnv::new();
    let server = h.base_url.clone();
    let common = ["--server", server.as_str(), "--api-key", OWNER_KEY];

    let mut args = vec!["search", "--sessions", "--format", "json"];
    args.extend(common);
    args.push(TOOL_ONLY_PR_URL);
    let output = env.ah(&mut log, "url-json", &args).await;
    assert_eq!(output.status.code(), Some(0), "{}", combined(&output));
    let body: Value = serde_json::from_slice(&output.stdout).expect("JSON output");
    assert_eq!(body["query"], TOOL_ONLY_PR_URL, "{body}");
    assert_eq!(body["request"]["q"], TOOL_ONLY_PR_URL, "{body}");
    assert_eq!(body["request"]["agent"], Value::Null, "{body}");
    assert_eq!(hit_ids(&body), vec![tool_only.session_id.clone()], "{body}");

    let mut args = vec!["search", "--sessions"];
    args.extend(common);
    args.push(TOOL_ONLY_PR_URL);
    let output = env.ah(&mut log, "url-table", &args).await;
    assert_eq!(output.status.code(), Some(0), "{}", combined(&output));
    let table = String::from_utf8_lossy(&output.stdout);
    assert!(table.contains(&tool_only.session_id), "{table}");
    assert!(
        table.lines().nth(1).is_some_and(|row| row.contains(&tool_only.session_id)),
        "{table}"
    );
}

/// `ah search --help-query` prints every key of the catalogue with its
/// description, the sigils, the examples and what the hub serves today,
/// without a query and without asking anything.
#[tokio::test(flavor = "multi_thread")]
async fn the_cli_prints_the_query_language_from_the_catalogue() {
    let mut log = FailureLog::new(SUITE, "cli-help-query");
    let env = CliEnv::new();
    let output = env.ah(&mut log, "help-query", &["search", "--help-query"]).await;
    assert_eq!(exit_code(&output), Some(0), "{}", combined(&output));
    let help = String::from_utf8_lossy(&output.stdout);
    for spec in &ah_search_query::catalogue().keys {
        assert!(
            help.lines().any(
                |line| line.trim_start().starts_with(&format!("{}:", spec.key))
                    && line.contains(&spec.description)
            ),
            "{} missing: {help}",
            spec.key
        );
    }
    for example in ah_search_query::help::EXAMPLES {
        assert!(help.contains(example.query), "{}: {help}", example.query);
    }
    assert!(
        help.contains("@value is agent:value, #value is branch:value"),
        "{help}"
    );
    assert!(
        help.contains("SERVED BY THE HUB TODAY") && help.contains("agent: with one value"),
        "{help}"
    );
    assert!(
        help.contains("-term          excludes")
            && help.contains("An exclusion (-word) is refused"),
        "{help}"
    );
    assert!(
        help.contains("Exit status: 0 hits, 3 no hits, 2 refused query, 1 failed request"),
        "{help}"
    );
}

/// Against a real server holding an imported Claude Code session: `--agent`
/// and its operator (`agent:`, `@`, `?agent:`) send the same request and
/// find the same hits; every output form carries its documented fields; the
/// exit status tells hits (0) from none (3); `--count` and `--ids-only`;
/// each hit and the excerpt name the command that continues the session.
#[tokio::test(flavor = "multi_thread")]
async fn the_cli_search_flags_outputs_and_exit_statuses() {
    let mut log = FailureLog::new(SUITE, "cli-hss3");
    let h = spawn_server(DeploymentMode::SingleUser).await;
    let owner = Auth::ApiKey(OWNER_KEY);
    let device = ah_device_id::DeviceId::random();
    let native_id = "d3d3d3d3-0000-4000-8000-000000000003";
    let creator = import(
        &h,
        &mut log,
        &owner,
        Some(device.as_str()),
        &fixture(
            &h.tmp.path().join("native"),
            native_id,
            &creating_session(native_id),
        ),
    )
    .await;
    let env = CliEnv::new();
    let server = h.base_url.clone();
    let words = "jittered backoff lease conflict";
    let resume = format!(
        "ah session resume --server {server} {} --agent claude-code",
        creator.session_id
    );
    let search = |extra: &[&str]| {
        let mut args = vec![
            "search",
            "--sessions",
            "--server",
            server.as_str(),
            "--api-key",
            OWNER_KEY,
        ];
        args.extend_from_slice(extra);
        args.into_iter().map(str::to_string).collect::<Vec<_>>()
    };
    async fn json_of(
        env: &CliEnv,
        log: &mut FailureLog,
        label: &str,
        args: &[String],
        status: i32,
    ) -> Value {
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        let output = env.ah(log, label, &argv).await;
        assert_eq!(exit_code(&output), Some(status), "{}", combined(&output));
        serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|e| panic!("{label}: {e}: {}", combined(&output)))
    }

    // The flag and every spelling of the operator: one request, one answer.
    let by_flag = json_of(
        &env,
        &mut log,
        "flag",
        &search(&["--format", "json", "--agent", "claude-code", words]),
        0,
    )
    .await;
    assert_eq!(
        by_flag["request"],
        json!({"q": words, "agent": "claude-code", "limit": 10, "server": server}),
        "{by_flag}"
    );
    assert_eq!(
        by_flag["query"],
        format!("{words} agent:claude-code"),
        "{by_flag}"
    );
    assert_eq!(
        hit_ids(&by_flag),
        vec![creator.session_id.clone()],
        "{by_flag}"
    );
    for (label, query) in [
        ("operator", format!("{words} agent:claude-code")),
        ("operator-first", format!("agent:claude-code {words}")),
        ("sigil", format!("@claude-code {words}")),
        ("question", format!("?agent:claude-code {words}")),
    ] {
        let body = json_of(
            &env,
            &mut log,
            label,
            &search(&["--format", "json", &query]),
            0,
        )
        .await;
        assert_eq!(body["request"], by_flag["request"], "{label}: {body}");
        assert_eq!(hit_ids(&body), hit_ids(&by_flag), "{label}: {body}");
    }
    // The hub applies the agent: another agent finds nothing (exit 3).
    let none = json_of(
        &env,
        &mut log,
        "other-agent",
        &search(&["--format", "json", "--agent", "codex", words]),
        3,
    )
    .await;
    assert_eq!(none["request"]["agent"], "codex", "{none}");
    assert_eq!(none["total_hits"], 0, "{none}");
    assert_eq!(none["hits"], json!([]), "{none}");

    // `--format json`: the documented fields.
    assert_eq!(by_flag["schema_version"], 1, "{by_flag}");
    for field in [
        "total_hits",
        "truncated",
        "elapsed_ms",
        "index_features",
        "unserved",
        "suggestions",
    ] {
        assert!(by_flag.get(field).is_some(), "{field}: {by_flag}");
    }
    assert_eq!(by_flag["total_hits"], 1, "{by_flag}");
    let found = hit(&by_flag, &creator.session_id);
    for field in [
        "session_kind",
        "session_id",
        "title",
        "origin_node",
        "origin_server",
        "agent_type",
        "created_at",
        "updated_at",
        "matched_snippet",
        "score",
        "has_filesystem_snapshots",
        "native_session_id",
        "matched_in",
    ] {
        assert!(found.get(field).is_some(), "{field}: {found}");
    }
    assert_eq!(found["session_kind"], "agent_harbor", "{found}");
    assert_eq!(found["agent_type"], "claude-code", "{found}");
    assert_eq!(found["origin_server"], server.as_str(), "{found}");
    assert_eq!(found["native_session_id"], native_id, "{found}");
    assert_eq!(found["resume_command"], resume.as_str(), "{found}");

    // `--format jsonl`: a `hit` record per hit, then the `summary`.
    let args = search(&["--format", "jsonl", words]);
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = env.ah(&mut log, "jsonl", &argv).await;
    assert_eq!(exit_code(&output), Some(0), "{}", combined(&output));
    let records: Vec<Value> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).expect("one JSON object per line"))
        .collect();
    assert_eq!(records.len(), 2, "{records:?}");
    assert_eq!(records[0]["record"], "hit", "{records:?}");
    assert_eq!(records[0]["schema_version"], 1, "{records:?}");
    assert_eq!(
        records[0]["session_id"],
        creator.session_id.as_str(),
        "{records:?}"
    );
    assert_eq!(records[0]["resume_command"], resume.as_str(), "{records:?}");
    assert_eq!(records[1]["record"], "summary", "{records:?}");
    assert_eq!(records[1]["total_hits"], 1, "{records:?}");
    assert_eq!(records[1]["request"]["q"], words, "{records:?}");
    assert!(records[1].get("hits").is_none(), "{records:?}");

    // The table names the resume command under the hit.
    let args = search(&[words]);
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = env.ah(&mut log, "table", &argv).await;
    assert_eq!(exit_code(&output), Some(0), "{}", combined(&output));
    let table = String::from_utf8_lossy(&output.stdout);
    assert!(
        table.contains(&format!("       resume: {resume}\n")),
        "{table}"
    );

    // `--count` and `--ids-only`, as text and as JSON; none is exit 3.
    let count = |extra: &[&str]| search(extra);
    for (label, args, status, stdout) in [
        ("count", count(&["--count", words]), 0, "1\n".to_string()),
        (
            "count-none",
            count(&["--count", "wombatnotthere"]),
            3,
            "0\n".to_string(),
        ),
        (
            "ids",
            count(&["--ids-only", words]),
            0,
            format!("{}\n", creator.session_id),
        ),
        (
            "ids-none",
            count(&["--ids-only", "wombatnotthere"]),
            3,
            String::new(),
        ),
    ] {
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        let output = env.ah(&mut log, label, &argv).await;
        assert_eq!(
            exit_code(&output),
            Some(status),
            "{label}: {}",
            combined(&output)
        );
        assert_eq!(String::from_utf8_lossy(&output.stdout), stdout, "{label}");
    }
    let body = json_of(
        &env,
        &mut log,
        "count-json",
        &search(&["--count", "--format", "json", words]),
        0,
    )
    .await;
    assert_eq!(
        body,
        json!({"schema_version": 1, "count": 1, "truncated": false})
    );
    let body = json_of(
        &env,
        &mut log,
        "ids-json",
        &search(&["--ids-only", "--format", "json", words]),
        0,
    )
    .await;
    assert_eq!(
        body,
        json!({"schema_version": 1, "ids": [creator.session_id], "truncated": false})
    );
    let body = json_of(
        &env,
        &mut log,
        "none-json",
        &search(&["--format", "json", "wombatnotthere"]),
        3,
    )
    .await;
    assert_eq!(body["total_hits"], 0, "{body}");
    let args = search(&["wombatnotthere"]);
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = env.ah(&mut log, "none-table", &argv).await;
    assert_eq!(exit_code(&output), Some(3), "{}", combined(&output));
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("No sessions match"),
        "{}",
        combined(&output)
    );
    // `--count` with `--ids-only` is a misuse of the flags (clap: exit 2).
    let args = search(&["--count", "--ids-only", words]);
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = env.ah(&mut log, "count-and-ids", &argv).await;
    assert_eq!(exit_code(&output), Some(2), "{}", combined(&output));

    // The excerpt: the command that continues the session, and exit 3 when
    // nothing in the session matches.
    let show = |around: &str, json: bool| {
        let mut args: Vec<String> = Vec::new();
        if json {
            args.push("--json".to_string());
        }
        args.extend(
            [
                "session",
                "show",
                "--server",
                server.as_str(),
                "--api-key",
                OWNER_KEY,
            ]
            .map(str::to_string),
        );
        args.extend([
            creator.session_id.clone(),
            "--around".to_string(),
            around.to_string(),
        ]);
        args
    };
    let args = show("jittered backoff", false);
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = env.ah(&mut log, "around", &argv).await;
    assert_eq!(exit_code(&output), Some(0), "{}", combined(&output));
    assert!(
        String::from_utf8_lossy(&output.stdout)
            .contains(&format!("\nContinue this session: {resume}\n")),
        "{}",
        combined(&output)
    );
    let excerpt = json_of(
        &env,
        &mut log,
        "around-json",
        &show("jittered backoff", true),
        0,
    )
    .await;
    assert_eq!(excerpt["resume_command"], resume.as_str(), "{excerpt}");
    assert_eq!(
        excerpt["session_id"],
        creator.session_id.as_str(),
        "{excerpt}"
    );
    let args = show("wombatnotthere", false);
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = env.ah(&mut log, "around-none", &argv).await;
    assert_eq!(exit_code(&output), Some(3), "{}", combined(&output));
}

// =============================================================================
// The session search as a data endpoint (SDS5, SDS6)
// =============================================================================

/// A synthetic GitHub token in a recorded session's text, and the placeholder
/// masking replaces it with (`crate::data_access::masking` in the server).
const FIXTURE_SECRET: &str = "ghp_F5a5Z9y8X7w6V5u4T3s2R1q0P9o8N7m6L5k4";
const MASKED_SECRET: &str = "[masked: github-token …L5k4]";
/// The phrase the data-endpoint tests search for; only the turn holding the
/// secret contains it.
const WOMBAT_PHRASE: &str = "wombat release";

/// The recorded session of the data-endpoint tests: a user turn holding
/// [`FIXTURE_SECRET`] next to [`WOMBAT_PHRASE`], and an unrelated reply.
fn wombat_records() -> Vec<Record> {
    live_records(
        1,
        &[
            user(&format!(
                "Deploy the {WOMBAT_PHRASE} with the token {FIXTURE_SECRET} please."
            )),
            assistant("Deploying it now."),
        ],
    )
}

/// The policy of the data-endpoint test: `session-history` open to a human
/// without a step-up, masked, with a budget of one transcript per hour (so a
/// second excerpt is refused), and offered to agent sessions (SDS7).
fn session_history_policy() -> DataAccessPolicy {
    DataAccessPolicy::default()
        .with_source(
            SESSION_HISTORY_SOURCE,
            SourceAccessPolicy {
                human_access: HumanAccess::Open,
                masking: true,
                read_budget: ReadBudget {
                    sessions_per_hour: 1,
                    snippets_per_hour: 100,
                    bytes_per_hour: 16 * 1024 * 1024,
                },
            },
        )
        .with_agent_policy(SESSION_HISTORY_SOURCE, SourceAgentPolicy::granted())
}

/// `GET` `path_and_query` on `base_url` with `auth`: the status, the JSON
/// body (or `Null`), the raw body and the `WWW-Authenticate` header.
async fn get_at(
    client: &Client,
    base_url: &str,
    auth: &Auth,
    path_and_query: &str,
) -> (StatusCode, Value, String, Option<String>) {
    let response = auth
        .apply(client.get(format!("{base_url}{path_and_query}")))
        .send()
        .await
        .expect("request");
    let status = response.status();
    let challenge = response
        .headers()
        .get(reqwest::header::WWW_AUTHENTICATE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let text = response.text().await.expect("body");
    let json = serde_json::from_str(&text).unwrap_or(Value::Null);
    (status, json, text, challenge)
}

/// The last segment of a problem document's `type`.
fn problem(body: &Value) -> &str {
    body["type"]
        .as_str()
        .and_then(|kind| kind.rsplit('/').next())
        .unwrap_or_default()
}

fn wombat_search_path() -> String {
    "/api/v1/search/sessions?q=wombat+release".to_string()
}

fn wombat_excerpt_path(session_id: &str) -> String {
    format!("/api/v1/sessions/{session_id}/excerpt?around=wombat+release&context=1")
}

/// Assert that a read was refused as unauthenticated, with the data-endpoint
/// challenge, and leaked nothing of the session.
fn assert_data_auth_required(
    label: &str,
    (status, body, text, challenge): &(StatusCode, Value, String, Option<String>),
) {
    assert_eq!(*status, StatusCode::UNAUTHORIZED, "{label}: {text}");
    assert_eq!(problem(body), "data-auth-required", "{label}: {text}");
    assert!(
        challenge.as_deref().is_some_and(|c| c.contains("AhUiToken")),
        "{label}: {challenge:?}"
    );
    assert!(
        !text.contains("wombat") && !text.contains(FIXTURE_SECRET),
        "{label}: {text}"
    );
}

/// Assert that a successful read carries the masked secret and not the
/// secret itself.
fn assert_masked(label: &str, text: &str) {
    assert!(!text.contains(FIXTURE_SECRET), "{label}: {text}");
    assert!(text.contains(MASKED_SECRET), "{label}: {text}");
}

/// On a single-user server without REST authentication, the session search
/// and the excerpt are `session-history` data endpoints: an unauthenticated
/// caller, and an `ApiKey` the server cannot verify, are refused; a UI token
/// and a session token listing `session-history` read, masked; a token that
/// does not list it is refused; the excerpt is charged as a transcript, so
/// the second one over a budget of one is refused; and every read and
/// refusal is in the verified audit log, which holds no content.
#[tokio::test(flavor = "multi_thread")]
async fn the_search_and_excerpt_are_session_history_data_endpoints_on_a_single_user_daemon() {
    let mut log = FailureLog::new(SUITE, "data-endpoint");
    let h = spawn_server_with(DeploymentMode::SingleUser, false, session_history_policy()).await;
    let org = default_org();
    let recorded = "fsa5-data-1";
    let agent = "fsa5-agent-1";
    for id in [recorded, agent] {
        ah_local_db::test_insert_minimal_session_row(h.db.pool(), id, &org)
            .await
            .expect("session row");
    }
    // The recording routes are not data endpoints: they keep the loopback
    // daemon's unauthenticated path.
    let (status, ack) = append(&h, &Auth::None, recorded, None, &wombat_records(), 2).await;
    assert_eq!(status, StatusCode::OK, "{ack}");

    let base = h.base_url.as_str();
    for (label, auth) in [
        ("unauthenticated", Auth::None),
        ("unverifiable ApiKey", Auth::ApiKey(OWNER_KEY)),
    ] {
        let refused = get_at(&h.client, base, &auth, &wombat_search_path()).await;
        log.note(&format!("{label} search: {} {}", refused.0, refused.2));
        assert_data_auth_required(&format!("{label} search"), &refused);
        let refused = get_at(&h.client, base, &auth, &wombat_excerpt_path(recorded)).await;
        log.note(&format!("{label} excerpt: {} {}", refused.0, refused.2));
        assert_data_auth_required(&format!("{label} excerpt"), &refused);
    }

    // A human's UI token reads, masked.
    let ui = Auth::Ui(h.ui_auth.mint(UiCredentialKind::GuiToken).expect("mint GUI token"));
    let (status, body, text, _) = get_at(&h.client, base, &ui, &wombat_search_path()).await;
    log.note(&format!("UI search: {status} {text}"));
    assert_eq!(status, StatusCode::OK, "{text}");
    assert_eq!(hit_ids(&body), vec![recorded.to_string()], "{text}");
    assert_masked("UI search", &text);
    let (status, body, text, _) =
        get_at(&h.client, base, &ui, &wombat_excerpt_path(recorded)).await;
    log.note(&format!("UI excerpt: {status} {text}"));
    assert_eq!(status, StatusCode::OK, "{text}");
    assert_eq!(body["total_matches"], 1, "{text}");
    assert_masked("UI excerpt", &text);
    // The excerpt was charged as one transcript: a second one is over the
    // human's budget of one and needs a step-up.
    let (status, body, text, _) =
        get_at(&h.client, base, &ui, &wombat_excerpt_path(recorded)).await;
    log.note(&format!("UI excerpt over budget: {status} {text}"));
    assert_eq!(status, StatusCode::FORBIDDEN, "{text}");
    assert_eq!(problem(&body), "step-up-required", "{text}");
    assert!(!text.contains("wombat"), "{text}");

    // An agent session's token reads only when it lists the source.
    let token = |sources: &[&str]| {
        let sources: Vec<String> = sources.iter().map(|s| s.to_string()).collect();
        Auth::Session(
            h.sdk_tokens
                .mint_session_capability_token(agent, &sources)
                .expect("mint session token"),
        )
    };
    let granted = token(&[SESSION_HISTORY_SOURCE]);
    let (status, body, text, _) = get_at(&h.client, base, &granted, &wombat_search_path()).await;
    log.note(&format!("session search: {status} {text}"));
    assert_eq!(status, StatusCode::OK, "{text}");
    assert_eq!(hit_ids(&body), vec![recorded.to_string()], "{text}");
    assert_masked("session search", &text);
    let (status, _, text, _) =
        get_at(&h.client, base, &granted, &wombat_excerpt_path(recorded)).await;
    log.note(&format!("session excerpt: {status} {text}"));
    assert_eq!(status, StatusCode::OK, "{text}");
    assert_masked("session excerpt", &text);
    let other = token(&[LLM_CHAT_HISTORY_SOURCE]);
    for path in [wombat_search_path(), wombat_excerpt_path(recorded)] {
        let (status, body, text, _) = get_at(&h.client, base, &other, &path).await;
        log.note(&format!("ungranted session {path}: {status} {text}"));
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {text}");
        assert_eq!(problem(&body), "data-source-not-granted", "{path}: {text}");
        assert!(!text.contains("wombat"), "{path}: {text}");
    }

    // Every read is audited, with its charge and the secrets it masked.
    let (status, listing, text, _) = get_at(
        &h.client,
        base,
        &ui,
        "/api/v1/audit/data-sources?verify=true&limit=1000",
    )
    .await;
    log.note(&format!("audit: {status} {text}"));
    assert_eq!(status, StatusCode::OK, "{text}");
    assert_eq!(listing["chain"]["verified"], true, "{text}");
    assert!(
        !text.contains(FIXTURE_SECRET) && !text.contains("wombat"),
        "the audit holds no content: {text}"
    );
    let reads: Vec<&Value> = listing["records"]
        .as_array()
        .expect("records")
        .iter()
        .filter(|record| record["verb"] == "data-source.read")
        .collect();
    let find = |resource: &str, kind: &str, decision: &str| -> Vec<&Value> {
        reads
            .iter()
            .copied()
            .filter(|record| {
                record["resource"] == resource
                    && record["detail"]["principal"]["kind"] == kind
                    && record["decision"] == decision
            })
            .collect()
    };
    let excerpt_resource = format!("sessions/{recorded}/excerpt");
    for (resource, kind) in [
        ("search/sessions", "human-ui"),
        ("search/sessions", "agent-session"),
        (excerpt_resource.as_str(), "human-ui"),
        (excerpt_resource.as_str(), "agent-session"),
    ] {
        let allowed = find(resource, kind, "allow");
        assert_eq!(allowed.len(), 1, "{resource} by {kind}: {text}");
        let detail = &allowed[0]["detail"];
        assert_eq!(detail["items"], json!([recorded]), "{resource} by {kind}");
        assert_eq!(detail["sources"], json!([SESSION_HISTORY_SOURCE]));
        assert!(detail["masked"].as_u64().unwrap_or(0) >= 1, "{detail}");
        assert!(detail["bytes"].as_u64().unwrap_or(0) > 0, "{detail}");
        let (sessions, snippets) = if resource == "search/sessions" {
            (0, 1)
        } else {
            (1, 0)
        };
        assert_eq!(detail["sessions"], sessions, "{resource} by {kind}");
        assert_eq!(detail["snippets"], snippets, "{resource} by {kind}");
    }
    assert_eq!(
        find(&excerpt_resource, "human-ui", "deny").len(),
        1,
        "the over-budget excerpt is audited as a refusal: {text}"
    );
}

/// The real `ah` binary against a real daemon it starts in a namespace of
/// its own, which has no REST authentication: `ah search --sessions` and `ah
/// session show --around` mint a connection-bound GUI token over the
/// daemon's control socket and print masked results, while a plain request
/// to the same daemon is refused.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn the_cli_reads_the_local_daemons_session_search_with_a_ui_token() {
    let mut log = FailureLog::new(SUITE, "cli-local-daemon");
    let env = CliEnv::in_short_dir();
    let daemon = private_daemon::PrivateDaemon::new(&env.ah_home);
    // The namespace injects its keys (`PrivateDaemon::injected_keys_dir`);
    // the history key is seeded there as 32 raw bytes, which the loader
    // reads as is.
    let key_file =
        daemon
            .injected_keys_dir()
            .join(ah_local_db::chat_history_keys::injected_key_file_name(
                "agent-harbor.chat-history",
                "master-key-v1",
            ));
    std::fs::create_dir_all(daemon.injected_keys_dir()).expect("the key directory");
    std::fs::write(&key_file, [0x6b_u8; 32]).expect("write the history key");

    // The first search starts the daemon; nothing is recorded yet.
    let output = env
        .ah_with_daemon(
            &mut log,
            "search-before",
            &["search", "--sessions", "--format", "json", WOMBAT_PHRASE],
            &daemon,
        )
        .await;
    // No hits: exit status 3 (specs/CLI/search.md § "Exit status").
    assert_eq!(output.status.code(), Some(3), "{}", combined(&output));
    let body: Value = serde_json::from_slice(&output.stdout).expect("JSON output");
    assert_eq!(hit_ids(&body), Vec::<String>::new(), "{body}");

    let pid: ah_cli::daemon::DaemonPidFile = serde_json::from_str(
        &std::fs::read_to_string(daemon.pid_file()).expect("the daemon's pid file"),
    )
    .expect("pid file JSON");
    let rest = pid.rest.expect("the daemon serves REST");
    let base = format!("http://{}:{}", rest.host, rest.port);
    let client = Client::new();

    // Record a session through the daemon's own recording route.
    let recorded = "fsa5-daemon-1";
    let db = Database::open_sqlite_path(&env.ah_home.join("daemon.sqlite"), &PoolConfig::default())
        .await
        .expect("open the daemon database");
    ah_local_db::test_insert_minimal_session_row(db.pool(), recorded, &default_org())
        .await
        .expect("session row");
    let (status, ack) = append_at(
        &client,
        &base,
        &Auth::None,
        recorded,
        None,
        &wombat_records(),
        2,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{ack}");

    // A plain local caller is refused both routes.
    let refused = get_at(&client, &base, &Auth::None, &wombat_search_path()).await;
    log.note(&format!("plain search: {} {}", refused.0, refused.2));
    assert_data_auth_required("plain search", &refused);
    let refused = get_at(&client, &base, &Auth::None, &wombat_excerpt_path(recorded)).await;
    log.note(&format!("plain excerpt: {} {}", refused.0, refused.2));
    assert_data_auth_required("plain excerpt", &refused);

    let output = env
        .ah_with_daemon(
            &mut log,
            "search-json",
            &["search", "--sessions", "--format", "json", WOMBAT_PHRASE],
            &daemon,
        )
        .await;
    assert!(output.status.success(), "{}", combined(&output));
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let body: Value = serde_json::from_str(&stdout).expect("JSON output");
    assert_eq!(hit_ids(&body), vec![recorded.to_string()], "{body}");
    assert_masked("ah search --sessions", &stdout);

    let output = env
        .ah_with_daemon(
            &mut log,
            "show-around",
            &["session", "show", recorded, "--around", WOMBAT_PHRASE],
            &daemon,
        )
        .await;
    assert!(output.status.success(), "{}", combined(&output));
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(stdout.contains("1 match(es)"), "{stdout}");
    assert_masked("ah session show --around", &stdout);
    assert!(
        !String::from_utf8_lossy(&output.stderr).contains(FIXTURE_SECRET),
        "{}",
        combined(&output)
    );
}

/// The isolated environment the `ah` binary runs in.
struct CliEnv {
    _tmp: TempDir,
    home: PathBuf,
    ah_home: PathBuf,
    tmpdir: PathBuf,
}

impl CliEnv {
    fn new() -> Self {
        Self::at(TempDir::new().expect("cli env"))
    }

    /// An environment under `/tmp`, so that the control socket a daemon
    /// binds inside it fits `SUN_LEN` whatever `TMPDIR` the runner sets.
    #[cfg(target_os = "linux")]
    fn in_short_dir() -> Self {
        Self::at(tempfile::Builder::new().prefix("fsa5-").tempdir_in("/tmp").expect("cli env"))
    }

    fn at(tmp: TempDir) -> Self {
        let env = Self {
            home: tmp.path().join("home"),
            ah_home: tmp.path().join("ah-home"),
            tmpdir: tmp.path().join("tmp"),
            _tmp: tmp,
        };
        for dir in [&env.home, &env.ah_home, &env.tmpdir] {
            std::fs::create_dir_all(dir).expect("env dir");
        }
        env
    }

    /// The `ah` command with this environment only.
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(assert_cmd::cargo::cargo_bin!("ah"));
        command
            .args(args)
            .current_dir(&self.tmpdir)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &self.home)
            .env("AH_HOME", &self.ah_home)
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("XDG_STATE_HOME", self.home.join(".local/state"))
            .env("XDG_DATA_HOME", self.home.join(".local/share"))
            .env("TMPDIR", &self.tmpdir)
            .env("RUST_LOG", "warn")
            .env("NO_COLOR", "1");
        // `env_clear` alone leaves Windows unable to open a socket at all:
        // Winsock's provider catalog expands registry-stored paths against
        // `%SystemRoot%` in the PROCESS environment, not a global default, so
        // a child missing it fails every connection with
        // `WSAEPROVIDERFAILEDINIT` ("the requested service provider could
        // not be loaded or initialized", os error 10106) before it ever
        // reaches our code. Same OS-essential set as
        // `ah_sandbox_windows::env_policy::ESSENTIAL_VARS`, minus the ones
        // already set above.
        #[cfg(windows)]
        for name in [
            "SystemRoot",
            "SystemDrive",
            "windir",
            "PATHEXT",
            "COMSPEC",
            "NUMBER_OF_PROCESSORS",
            "PROCESSOR_ARCHITECTURE",
            "USERPROFILE",
            "LOCALAPPDATA",
            "APPDATA",
        ] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        command
    }

    async fn ah(&self, log: &mut FailureLog, label: &str, args: &[&str]) -> Output {
        self.run(log, label, args, self.command(args)).await
    }

    /// Run `ah args` against the daemon of `daemon`'s namespace, whose
    /// history key is injected in its key directory.
    #[cfg(target_os = "linux")]
    async fn ah_with_daemon(
        &self,
        log: &mut FailureLog,
        label: &str,
        args: &[&str],
        daemon: &private_daemon::PrivateDaemon,
    ) -> Output {
        let mut command = self.command(args);
        daemon.configure(&mut command);
        self.run(log, label, args, command).await
    }

    async fn run(
        &self,
        log: &mut FailureLog,
        label: &str,
        args: &[&str],
        mut command: Command,
    ) -> Output {
        let output = tokio::task::spawn_blocking(move || command.reliable_output())
            .await
            .expect("join")
            .expect("run ah");
        log.note(&format!("ah {}", args.join(" ")));
        log.output(label, &output);
        output
    }
}

fn combined(output: &Output) -> String {
    format!(
        "status {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

// =============================================================================
// PostgreSQL
// =============================================================================

async fn open_postgres() -> Database {
    let url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name the ephemeral PostgreSQL the test recipes provide; \
         refusing a vacuous pass",
    );
    assert!(
        url.starts_with("postgres"),
        "DATABASE_URL must be PostgreSQL, got {url}"
    );
    let config = PostgresConfig {
        pool: PoolConfig {
            min_connections: 1,
            max_connections: 4,
            connect_timeout: 10,
            ..Default::default()
        },
        ssl_mode: SslMode::Prefer,
        require_ssl: false,
        ..Default::default()
    };
    Database::open_postgres(&url, &config)
        .await
        .expect("postgres opens and migrates")
}

fn entry(event_idx: u32, kind: IndexedTurnKind, text: &str) -> SessionIndexEntry {
    SessionIndexEntry {
        event_idx: Some(event_idx),
        kind,
        text: text.to_string(),
        created_at: Some("2026-10-01T10:00:00Z".to_string()),
    }
}

/// The session index on PostgreSQL, through the index the server uses
/// (`PgSessionIndex`, the history content store's `conversations`;
/// connected as the cluster's migration identity; the request login under
/// forced row-level security is proven by
/// `draft_store_request_role_pg::hosted_session_index_is_tenant_scoped_under_the_request_role`):
/// it needs no key, an entry written in org A is found by org A only,
/// ranked by tier, appended without indexing an event twice, excerpted,
/// listed in the backlog while stale, deleted, and rebuilt in place.
#[tokio::test(flavor = "multi_thread")]
async fn postgres_session_index_operations() {
    let mut log = FailureLog::new(SUITE, "postgres");
    // The migration identity has no row security to sign for; the
    // single-owner context lets the index open its own tenant transactions
    // (an append) on it.
    let db = open_postgres()
        .await
        .with_tenant_transaction_context(Arc::new(ah_local_db::SingleOwnerTenantContext));
    let (org_a, org_b) = (
        uuid::Uuid::new_v4().to_string(),
        uuid::Uuid::new_v4().to_string(),
    );
    for org in [&org_a, &org_b] {
        sqlx::query(&format!(
            "INSERT INTO orgs (id, name, slug) VALUES ('{org}', 'fsa5', 'fsa5-{org}')"
        ))
        .execute(db.pool())
        .await
        .expect("org row");
    }
    let (creator, lister, other) = (
        uuid::Uuid::new_v4().to_string(),
        uuid::Uuid::new_v4().to_string(),
        uuid::Uuid::new_v4().to_string(),
    );
    // `sessions.org_id` is a `uuid` on PostgreSQL.
    for (org, session) in [(&org_a, &creator), (&org_a, &lister), (&org_b, &other)] {
        sqlx::query(
            "INSERT INTO sessions (id, org_id, status, started_at) \
             VALUES ($1, CAST($2 AS uuid), 'completed', '2026-10-01T10:00:00Z')",
        )
        .bind(session)
        .bind(org)
        .execute(db.pool())
        .await
        .expect("session row");
    }
    let store = ah_local_db::history::PgSessionIndex::new();

    let metadata = |title: &str| SessionIndexMetadata {
        title: title.to_string(),
        agent: "claude-code".to_string(),
        created_at: "2026-10-01T10:00:00Z".to_string(),
        updated_at: "2026-10-01T10:05:00Z".to_string(),
        ..SessionIndexMetadata::default()
    };
    let docs = [
        (&org_a, &creator, IndexedTurnKind::PullRequestCall),
        (&org_a, &lister, IndexedTurnKind::ToolResult),
        (&org_b, &other, IndexedTurnKind::PullRequestCall),
    ];
    for (org, session, kind) in docs {
        let mut tx = db.pool().begin().await.expect("tx");
        store
            .replace_session_index(
                tx.as_mut(),
                &SessionIndexDocument {
                    org_id: org.clone(),
                    session_id: session.clone(),
                    metadata: metadata("pg session"),
                    entries: vec![
                        entry(
                            1,
                            IndexedTurnKind::UserMessage,
                            "open the ledger pull request",
                        ),
                        entry(
                            2,
                            kind,
                            &format!("gh pr create --body '{PR_BODY_SENTENCE}'"),
                        ),
                    ],
                    urls: vec![CREATED_PR_URL.to_string()],
                    source_seq: 2,
                },
            )
            .await
            .expect("replace");
        tx.commit().await.expect("commit");
    }

    let query = SessionIndexQuery {
        query: PR_BODY_SENTENCE.to_string(),
        agent: None,
        limit: 10,
    };
    let mut tx = db.pool().begin().await.expect("tx");
    let found = store.search_session_index(tx.as_mut(), &org_a, &query).await.expect("search");
    log.note(&format!(
        "org A: {:?}",
        found.hits.iter().map(|h| (&h.session_id, h.score)).collect::<Vec<_>>()
    ));
    let ids: Vec<&str> = found.hits.iter().map(|hit| hit.session_id.as_str()).collect();
    assert_eq!(
        ids,
        vec![creator.as_str(), lister.as_str()],
        "org A, creator first"
    );
    let found_b = store.search_session_index(tx.as_mut(), &org_b, &query).await.expect("search");
    let ids_b: Vec<&str> = found_b.hits.iter().map(|hit| hit.session_id.as_str()).collect();
    assert_eq!(ids_b, vec![other.as_str()], "org B finds only its own");
    tx.commit().await.expect("commit");

    // Append: event 2 again and a new event 3; only event 3 is added.
    let outcome = store
        .append_session_index_retrying(
            &db,
            &SessionIndexAppend {
                org_id: org_a.clone(),
                session_id: lister.clone(),
                metadata: SessionIndexMetadata::default(),
                entries: vec![
                    entry(
                        2,
                        IndexedTurnKind::ToolResult,
                        "DUPLICATE-SHOULD-NOT-APPEAR",
                    ),
                    entry(3, IndexedTurnKind::AssistantMessage, "PG-APPENDED-WALRUS"),
                ],
                urls: Vec::new(),
                source_seq: 3,
            },
            3,
        )
        .await
        .expect("append");
    assert_eq!(outcome, SessionIndexAppendOutcome::Appended { added: 1 });
    let mut tx = db.pool().begin().await.expect("tx");
    let walrus = store
        .search_session_index(
            tx.as_mut(),
            &org_a,
            &SessionIndexQuery {
                query: "PG-APPENDED-WALRUS".to_string(),
                agent: Some("claude-code".to_string()),
                limit: 10,
            },
        )
        .await
        .expect("search");
    assert_eq!(walrus.hits.len(), 1);
    let duplicate = store
        .search_session_index(
            tx.as_mut(),
            &org_a,
            &SessionIndexQuery {
                query: "DUPLICATE-SHOULD-NOT-APPEAR".to_string(),
                agent: None,
                limit: 10,
            },
        )
        .await
        .expect("search");
    assert!(
        duplicate.hits.is_empty(),
        "an event already indexed was added again"
    );
    let excerpt = store
        .session_index_excerpt(tx.as_mut(), &org_a, &creator, "jittered backoff", 1, 3)
        .await
        .expect("excerpt")
        .expect("the creator's entry");
    assert_eq!(excerpt.total_matches, 1);
    assert!(
        store
            .session_index_excerpt(tx.as_mut(), &org_b, &creator, "jittered backoff", 1, 3)
            .await
            .expect("excerpt")
            .is_none(),
        "org B cannot excerpt org A's session"
    );

    // A recording past the entry makes it stale; a session without an entry
    // is in the backlog too.
    sqlx::query(
        "INSERT INTO recordings_index (session_id, events_ahr_path, acknowledged_seq) \
         VALUES ($1, 'events.ahr', 9)",
    )
    .bind(&creator)
    .execute(&mut *tx)
    .await
    .expect("recording row");
    let fresh = uuid::Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO sessions (id, org_id, status, started_at) \
         VALUES ($1, CAST($2 AS uuid), 'running', '2026-10-02T10:00:00Z')",
    )
    .bind(&fresh)
    .bind(&org_a)
    .execute(&mut *tx)
    .await
    .expect("session row");
    let backlog = store
        .session_index_backlog_scoped(
            tx.as_mut(),
            &org_a,
            false,
            SessionIndexBacklogScope::MissingOrStale,
            10,
        )
        .await
        .expect("backlog");
    let mut stale: Vec<&str> = backlog.iter().map(|item| item.session_id.as_str()).collect();
    stale.sort_unstable();
    let mut expected = vec![creator.as_str(), fresh.as_str()];
    expected.sort_unstable();
    assert_eq!(
        stale, expected,
        "the stale and the unindexed session of org A"
    );

    store.delete_session_index(tx.as_mut(), &org_a, &creator).await.expect("delete");
    let gone = store.search_session_index(tx.as_mut(), &org_a, &query).await.expect("search");
    assert_eq!(
        gone.hits.iter().map(|hit| hit.session_id.as_str()).collect::<Vec<_>>(),
        vec![lister.as_str()]
    );
    tx.commit().await.expect("commit");

    // A rebuild (every finalize) replaces the entry in place: the lister's
    // entry, holding events 1-3, is rebuilt without the walrus and with a
    // heron, and is then found by the heron and no longer by the walrus.
    let rebuilt = SessionIndexDocument {
        org_id: org_a.clone(),
        session_id: lister.clone(),
        metadata: metadata("pg session"),
        entries: vec![
            entry(
                1,
                IndexedTurnKind::UserMessage,
                "open the ledger pull request",
            ),
            entry(3, IndexedTurnKind::AssistantMessage, "PG-REBUILT-HERON"),
        ],
        urls: Vec::new(),
        source_seq: 4,
    };
    let mut tx = db.pool().begin().await.expect("tx");
    store.replace_session_index(tx.as_mut(), &rebuilt).await.expect("rebuild");
    let search = |query: &str| SessionIndexQuery {
        query: query.to_string(),
        agent: None,
        limit: 10,
    };
    let heron = store
        .search_session_index(tx.as_mut(), &org_a, &search("PG-REBUILT-HERON"))
        .await
        .expect("search");
    let walrus = store
        .search_session_index(tx.as_mut(), &org_a, &search("PG-APPENDED-WALRUS"))
        .await
        .expect("search");
    let seq = store
        .session_index_source_seq(tx.as_mut(), &org_a, &lister)
        .await
        .expect("source seq");
    log.note(&format!(
        "rebuilt: heron={} walrus={} seq={seq:?}",
        heron.hits.len(),
        walrus.hits.len()
    ));
    assert_eq!(
        heron.hits.iter().map(|hit| hit.session_id.as_str()).collect::<Vec<_>>(),
        vec![lister.as_str()]
    );
    assert!(
        walrus.hits.is_empty(),
        "the rebuilt entry dropped the walrus"
    );
    assert_eq!(seq, Some(4), "the rebuilt entry covers the new sequence");
    // The sealed index of migration 20261028000100 stays on PostgreSQL for
    // earlier releases (docs/Database-Migrations.md rule 8), but this build
    // writes no entry or token there: the rebuilt entry lives on
    // `conversations` only.
    for table in ["chat_sessions", "chat_blind_index"] {
        let rows: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {table}"))
            .fetch_one(&mut *tx)
            .await
            .expect("count the sealed index's rows");
        assert_eq!(rows, 0, "this build wrote to {table}");
    }
    tx.commit().await.expect("commit");
}

/// While the SDS3 migration of the legacy history runs (hours, on a large
/// database), a search, an append and a finalize answer at once instead of
/// waiting for it, and what they could not index is indexed when the store is
/// ready. Before, `index_store` held the store slot across the whole open, so
/// every one of them queued behind the migration.
#[tokio::test(flavor = "multi_thread")]
async fn search_append_and_finalize_do_not_wait_for_the_history_migration() {
    let mut h = spawn_server_during_migration().await;
    let owner = Auth::ApiKey(OWNER_KEY);
    let org = default_org();
    let patience = Duration::from_secs(10);

    // A search is answered "not ready" at once.
    let started = tokio::time::Instant::now();
    let (status, body) = tokio::time::timeout(patience, search(&h, &owner, "NARWHAL"))
        .await
        .expect("a search must not wait for the migration");
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "answered in {:?}",
        started.elapsed()
    );

    // So is a chat-history read: its open used to start, or wait for, the
    // migration inside the request.
    let response = tokio::time::timeout(
        patience,
        owner
            .apply(h.client.get(format!("{}/api/v1/chat-history/sessions", h.base_url)))
            .send(),
    )
    .await
    .expect("a chat-history read must not wait for the migration")
    .expect("chat-history request");
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);

    // An append and a finalize of a live session are accepted, unindexed.
    ah_local_db::test_insert_minimal_session_row(h.db.pool(), "mig-live-1", &org)
        .await
        .expect("session row");
    let all = live_records(
        1,
        &[
            user("Start the narwhal task."),
            assistant("UNIQUE-NARWHAL-2 found later"),
        ],
    );
    let (status, ack) =
        tokio::time::timeout(patience, append(&h, &owner, "mig-live-1", None, &all, 2))
            .await
            .expect("an append must not wait for the migration");
    assert_eq!(status, StatusCode::OK, "{ack}");
    let status = tokio::time::timeout(patience, finalize(&h, &owner, "mig-live-1", None, 2))
        .await
        .expect("a finalize must not wait for the migration");
    assert_eq!(status, StatusCode::OK);

    // The migration ends: the store becomes ready, and the session the
    // append and the finalize could not index is found.
    drop(h.migration_lock.take());
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let (status, body) = search(&h, &owner, "UNIQUE-NARWHAL-2").await;
        if status == StatusCode::OK && hit_ids(&body) == vec!["mig-live-1".to_string()] {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the deferred session was never indexed: {status} {body}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}
