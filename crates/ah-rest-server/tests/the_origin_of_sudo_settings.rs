// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A launch runs with sudo settings only when their origin is known
//! (`specs/Execution-Profiles.md` § "The origin of sudo settings").
//!
//! The server, its database, the published revisions and the credentials are
//! real. No executor runs the tasks (`DefaultServerDependencies::new_read_only`):
//! the tests end at the decision to launch. The dispatch of a session is tested
//! beside the executor.

use std::collections::{BTreeMap, HashMap};

use ah_config_types::execution_profiles::ExecutionProfileBody;
use ah_config_types::sudo::SudoConfig;
use ah_execution_profiles::admission::{CONTRACT_SCHEMA_VERSION, canonicalize, policy_revision};
use ah_execution_profiles::db::publish;
use ah_execution_profiles::revision::{RevisionDocument, seal};
use ah_local_db::config_fragments::{ConfigFragmentsStore, FragmentScope, NewConfigFragment};
use ah_local_db::{
    ContractInsertOutcome, DEFAULT_TENANT_ID, ExecutionContracts, ExecutionProfileRevisions,
    NewBinding, NewContract,
};
use ah_rest_api_contract::{ExecutionContract, FieldOrigin};
use ah_rest_server::admission::{AdmittedContract, reauthorize};
use ah_rest_server::config::DeploymentMode;
use ah_rest_server::state::AppState;
use ah_rest_server::sudo_authority::{judge_dispatch, name_unproven_revisions};
use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};

const KEY: &str = "made-up-owner-key";
const SECRET: &str = "made-up-signing-secret-of-this-test-0123456789";
const ORG: &str = "aaaaaaaa-0000-4000-8000-000000000001";
/// What the settings allow. No answer says it.
const COMMAND: &str = "made-up-command";

struct Harness {
    url: String,
    state: AppState,
    serve: tokio::task::JoinHandle<()>,
    _directory: tempfile::TempDir,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.serve.abort();
    }
}

/// A server with REST authentication, or one without.
async fn boot(mode: DeploymentMode, authenticates: bool) -> Harness {
    let directory = tempfile::tempdir().expect("a directory");
    let mut config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("an address"),
        database_path: directory.path().join("server.sqlite").display().to_string(),
        recordings_dir: Some(directory.path().join("recordings")),
        deployment_mode: mode,
        ..ServerConfig::default()
    };
    if authenticates {
        config.jwt_secret = Some(SECRET.to_string());
        if mode != DeploymentMode::MultiTenant {
            config.api_key = Some(KEY.to_string());
            config.api_keys = Some(HashMap::new());
        }
    }
    let dependencies = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("dependencies");
    let (state, _abort) = dependencies.into_state_with_abort_handles();
    let server = Server::with_state(config, state.clone()).await.expect("a server");
    let bound = server.bind().await.expect("bind");
    let url = format!("http://{}/api/v1", bound.local_addr());
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    Harness {
        url,
        state,
        serve,
        _directory: directory,
    }
}

impl Harness {
    async fn post(
        &self,
        path: &str,
        credential: Option<&str>,
        body: &Value,
    ) -> (StatusCode, String) {
        let mut request = Client::builder()
            .no_proxy()
            .build()
            .expect("a client")
            .post(format!("{}{path}", self.url))
            .json(body);
        if let Some(credential) = credential {
            request = request.header("Authorization", credential);
        }
        let response = request.send().await.expect("an answer");
        let status = response.status();
        let text = response.text().await.expect("a body");
        assert!(
            status.is_success() || !text.contains(COMMAND),
            "a refusal says the value"
        );
        (status, text)
    }

    /// The task that a request made, which it answers with `201`.
    #[track_caller]
    fn made(&self, (status, text): (StatusCode, String)) -> (String, String) {
        assert_eq!(status, StatusCode::CREATED, "{text}");
        let answer: Value = serde_json::from_str(&text).expect("JSON");
        let of = |value: &Value| value.as_str().expect("an id").to_string();
        (of(&answer["task_id"]), of(&answer["session_ids"][0]))
    }

    async fn tasks(&self) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM tasks")
            .fetch_one(self.state.db.pool())
            .await
            .expect("count")
    }

    /// Store a revision of profile `nightly` with `sudo`, as earlier versions did:
    /// without the origin.
    async fn store_old(&self, profile: &str, sudo: Value) -> String {
        let document: RevisionDocument = serde_json::from_value(json!({
            "schema-version": 1,
            "fields": { "agents": agents(), "sandbox": { "sudo": sudo } },
            "pins": {},
        }))
        .expect("a document");
        let normalized = seal(document).expect("a revision");
        publish(
            &self.state.db,
            DEFAULT_TENANT_ID,
            None,
            profile,
            &normalized,
            "somebody",
        )
        .await
        .expect("publish");
        normalized.revision
    }

    /// Set profile `nightly` in the organization's layer, or the workspace's.
    async fn configure(&self, scope: FragmentScope, scope_key: &str, sudo: Value) {
        ConfigFragmentsStore::new(self.state.db.pool())
            .upsert_fragment(
                DEFAULT_TENANT_ID,
                &NewConfigFragment {
                    scope,
                    scope_key: scope_key.to_string(),
                    fragment_name: "execution-profiles".to_string(),
                    document: json!({ "execution-profiles": { "nightly": {
                        "agents": agents(), "sudo": sudo,
                    } } }),
                    enforced: Vec::new(),
                    updated_by: None,
                },
            )
            .await
            .expect("store the profile");
    }
}

fn owner() -> String {
    format!("ApiKey {KEY}")
}

fn agents() -> Value {
    json!([{ "agent": { "software": "claude", "version": "latest" }, "model": "sonnet" }])
}

/// A session's token with its scheme in small letters. The routes know the exact
/// spelling and refuse it at `/tasks`; a server without authentication passes any
/// other spelling on to the handler.
fn past_the_routes(token: &str) -> String {
    format!("ahsdktoken {token}")
}

fn armed() -> Value {
    json!({ "allowed-commands": COMMAND })
}

/// A task request with `extra`. It names an agent unless a profile does.
fn task(extra: Value) -> Value {
    let mut request = json!({
        "prompt": "hi",
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "output": { "format": "text", "flavor": "native" },
        "agents": agents(),
    });
    if extra["executionProfile"]["revision"].is_string()
        || extra["executionProfile"]["profile"].is_string()
    {
        request["agents"] = json!([]);
    }
    for (key, value) in extra.as_object().expect("a table") {
        request[key] = value.clone();
    }
    request
}

fn jwt(role: &str) -> String {
    let claims = json!({
        "sub": "somebody", "org_id": ORG, "roles": [role],
        "exp": (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp(),
    });
    let key = jsonwebtoken::EncodingKey::from_secret(SECRET.as_bytes());
    let token = jsonwebtoken::encode(&jsonwebtoken::Header::default(), &claims, &key);
    format!("Bearer {}", token.expect("a token"))
}

/// A revision without a recorded origin is refused when it allows commands, by a
/// task and by the preview, and says how to go on. One that allows none, one
/// whose settings the person replaces, and the profile published again run.
#[tokio::test(flavor = "multi_thread")]
async fn a_revision_runs_only_with_a_recorded_origin() {
    let server = boot(DeploymentMode::SingleUser, true).await;
    let owner = owner();
    for sudo in [armed(), json!({ "allow-dynamic": true, "run-as": "root" })] {
        let old = server.store_old("nightly", sudo).await;
        let request = task(json!({ "executionProfile": { "revision": old } }));
        let (status, text) = server.post("/tasks", Some(&owner), &request).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{text}");
        for part in [
            old.as_str(),
            "nightly",
            "sandbox.sudo",
            "publish the profile again",
        ] {
            assert!(text.contains(part), "{part}: {text}");
        }
        assert_eq!(server.tasks().await, 0);

        let preview = json!({ "revision": old });
        let (status, text) =
            server.post("/execution-profiles/preview", Some(&owner), &preview).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert!(text.contains("publish the profile again"), "{text}");

        let replaced = task(json!({ "executionProfile": {
            "revision": old, "overrides": { "sandbox": { "sudo": {} } },
        } }));
        server.made(server.post("/tasks", Some(&owner), &replaced).await);
        sqlx::query("DELETE FROM tasks")
            .execute(server.state.db.pool())
            .await
            .expect("clear");
    }
    let harmless = server.store_old("harmless", json!({ "run-as": "somebody" })).await;
    let request = task(json!({ "executionProfile": { "revision": harmless } }));
    server.made(server.post("/tasks", Some(&owner), &request).await);

    server.configure(FragmentScope::Org, "", armed()).await;
    let publication = "/execution-profiles/nightly/publish";
    let (status, text) = server.post(publication, Some(&owner), &json!({})).await;
    assert_eq!(status, StatusCode::CREATED, "{text}");
    let published: Value = serde_json::from_str(&text).expect("JSON");
    let request = task(json!({ "executionProfile": { "revision": published["revision"] } }));
    server.made(server.post("/tasks", Some(&owner), &request).await);
    let live = task(json!({ "executionProfile": { "profile": "nightly" } }));
    server.made(server.post("/tasks", Some(&owner), &live).await);
}

/// Who may state the settings in a request: a person who may publish a profile.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_states_sudo_settings_only_for_a_person_who_may_publish() {
    let stated = [
        json!({ "sudo": armed() }),
        json!({ "sandbox": { "sudo": armed() } }),
        json!({ "executionProfile": { "overrides": { "sudo": armed() } } }),
    ];
    let several = boot(DeploymentMode::MultiTenant, true).await;
    let one = boot(DeploymentMode::SingleUser, true).await;
    let open = boot(DeploymentMode::SingleUser, false).await;
    for (server, credential, reason) in [
        (&one, Some(owner()), None),
        (&several, Some(jwt("owner")), None),
        (&several, Some(jwt("viewer")), Some("the right to publish")),
        (&several, Some(jwt("member")), Some("the right to publish")),
        (&open, None, Some("no REST authentication")),
        // A credential that such a server does not check names nobody.
        (&open, Some(owner()), Some("no REST authentication")),
    ] {
        for extra in &stated {
            let label = format!("{credential:?}, {extra}");
            let before = server.tasks().await;
            let answer = server.post("/tasks", credential.as_deref(), &task(extra.clone())).await;
            match reason {
                None => drop(server.made(answer)),
                Some(reason) => {
                    assert_eq!(answer.0, StatusCode::FORBIDDEN, "{label}: {}", answer.1);
                    assert!(answer.1.contains(reason), "{label}: {}", answer.1);
                    assert_eq!(server.tasks().await, before, "{label}");
                }
            }
        }
        // The same request without the settings passes.
        server.made(server.post("/tasks", credential.as_deref(), &task(json!({}))).await);
    }
}

/// Whatever token a session was given, it starts no launch with more than its own
/// contract has, and publishes no profile that allows commands.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_gets_no_more_than_its_contract() {
    for authenticates in [true, false] {
        let server = boot(DeploymentMode::SingleUser, authenticates).await;
        server.configure(FragmentScope::Org, "", armed()).await;
        let person = authenticates.then(owner);
        let (task_id, session) =
            server.made(server.post("/tasks", person.as_deref(), &task(json!({}))).await);
        let tokens = &server.state.sdk_tokens;
        let of_session = tokens.mint_session_capability_token(&session, &[]).expect("a token");
        let of_task = tokens.mint_manager_token(&task_id).expect("a token");
        let of_launch =
            tokens.mint_session_launch_token(&task_id, None, &session).expect("a token");
        for (kind, credential, handled) in [
            ("session", format!("AhSessionToken {of_session}"), false),
            ("sdk", format!("AhSdkToken {of_task}"), false),
            ("sdk of a launch", format!("AhSdkToken {of_launch}"), false),
            ("broken", "AhSdkToken x".to_string(), false),
            (
                "session, small",
                format!("ahsessiontoken {of_session}"),
                true,
            ),
            ("sdk, small", past_the_routes(&of_task), true),
            ("sdk of a launch, small", past_the_routes(&of_launch), true),
            ("broken, small", past_the_routes("x"), true),
        ] {
            // The routes refuse the others, and with authentication all of them.
            let handled = handled && !authenticates;
            for extra in [
                json!({ "sudo": armed() }),
                json!({ "sandbox": { "sudo": armed() } }),
                json!({ "executionProfile": { "profile": "nightly" } }),
            ] {
                let before = server.tasks().await;
                let (status, text) =
                    server.post("/tasks", Some(&credential), &task(extra.clone())).await;
                assert!(status.is_client_error(), "{kind}, {extra}: {status} {text}");
                assert_eq!(text.contains("its own contract"), handled, "{kind}: {text}");
                assert_eq!(server.tasks().await, before, "{kind}, {extra}");
            }
            let publication = "/execution-profiles/nightly/publish";
            let (status, text) = server.post(publication, Some(&credential), &json!({})).await;
            assert!(status.is_client_error(), "{kind}: {status} {text}");
            assert_eq!(text.contains("may not publish"), handled, "{kind}: {text}");
        }
        let revisions: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM execution_profile_revisions")
            .fetch_one(server.state.db.pool())
            .await
            .expect("count");
        assert_eq!(revisions, 0);
    }
}

/// A launch that names the session it belongs to is held to that session's
/// contract, whoever asks; with the same settings it passes. A sub-session asks
/// for none of its own.
#[tokio::test(flavor = "multi_thread")]
async fn a_launch_of_a_session_has_its_settings_or_none() {
    let server = boot(DeploymentMode::SingleUser, true).await;
    let owner = owner();
    let (plain_task, plain) =
        server.made(server.post("/tasks", Some(&owner), &task(json!({}))).await);
    let with = task(json!({ "sudo": armed() }));
    let (_, allowed) = server.made(server.post("/tasks", Some(&owner), &with).await);
    for (parent, sudo, passes) in [
        (plain.as_str(), armed(), false),
        ("no-such-session", armed(), false),
        (
            allowed.as_str(),
            json!({ "allowed-commands": COMMAND, "run-as": "other" }),
            false,
        ),
        (allowed.as_str(), json!({ "allow-dynamic": true }), false),
        (allowed.as_str(), armed(), true),
        (plain.as_str(), json!({}), true),
    ] {
        let request = task(json!({ "sudo": sudo, "parentSessionId": parent }));
        let (status, text) = server.post("/tasks", Some(&owner), &request).await;
        let expected = if passes {
            StatusCode::CREATED
        } else {
            StatusCode::UNPROCESSABLE_ENTITY
        };
        assert_eq!(status, expected, "{sudo}: {text}");
        assert!(passes || text.contains("its own contract"), "{text}");
    }
    let token = server.state.sdk_tokens.mint_manager_token(&plain_task).expect("a token");
    let spawn = json!({ "role": "reviewer", "prompt": "hi", "execution": { "sudo": armed() } });
    let path = format!("/tasks/{plain_task}/sub-sessions");
    let (status, text) = server.post(&path, Some(&format!("AhSdkToken {token}")), &spawn).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{text}");
}

/// Naming a session with the same settings gives nobody the right to state them.
#[tokio::test(flavor = "multi_thread")]
async fn a_named_parent_gives_no_right() {
    let server = boot(DeploymentMode::MultiTenant, true).await;
    let armed_task = task(json!({ "sudo": armed() }));
    let (_, parent) = server.made(server.post("/tasks", Some(&jwt("owner")), &armed_task).await);
    let request = task(json!({ "sudo": armed(), "parentSessionId": parent }));
    let (status, text) = server.post("/tasks", Some(&jwt("viewer")), &request).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{text}");
    assert!(text.contains("the right to publish"), "{text}");
    server.made(server.post("/tasks", Some(&jwt("owner")), &request).await);
}

/// A connected server sees this server's credential, so this one checks what it
/// sends there. (It has no connection, which it says once a request passes.)
#[tokio::test(flavor = "multi_thread")]
async fn a_task_for_a_connected_server_is_checked_here() {
    let labels = json!({ "agentHarbor.server": "hub" });
    let one = boot(DeploymentMode::SingleUser, true).await;
    let open = boot(DeploymentMode::SingleUser, false).await;
    let (id, _) = open.made(open.post("/tasks", None, &task(json!({}))).await);
    let token = open.state.sdk_tokens.mint_manager_token(&id).expect("a token");
    let session = past_the_routes(&token);
    let profile = json!({ "executionProfile": { "profile": "nightly" } });
    for (server, credential, extra, passes) in [
        (&one, Some(owner()), json!({ "sudo": armed() }), true),
        (&open, None, json!({}), true),
        (&open, None, profile.clone(), true),
        (&open, None, json!({ "sudo": armed() }), false),
        (
            &open,
            None,
            json!({ "sandbox": { "sudo": armed() } }),
            false,
        ),
        (
            &open,
            None,
            json!({ "executionProfile": { "overrides": { "sudo": armed() } } }),
            false,
        ),
        // Alone they allow nothing; beside a profile they change what it allows.
        (
            &open,
            None,
            json!({ "executionProfile": { "profile": "nightly" }, "sudo": { "run-as": "root" } }),
            false,
        ),
        (
            &open,
            None,
            json!({ "executionProfile": {
                "profile": "nightly", "overrides": { "sandbox": { "sudo": { "run-as": "root" } } },
            } }),
            false,
        ),
        (&open, None, json!({ "sudo": {} }), true),
        (&open, Some(session.clone()), json!({}), true),
        (
            &open,
            Some(session.clone()),
            json!({ "sudo": armed() }),
            false,
        ),
        (&open, Some(session), profile, false),
    ] {
        let mut request = task(extra.clone());
        request["labels"] = labels.clone();
        let (status, text) = server.post("/tasks", credential.as_deref(), &request).await;
        let expected = if passes {
            StatusCode::BAD_REQUEST
        } else {
            StatusCode::FORBIDDEN
        };
        assert_eq!(status, expected, "{extra}: {text}");
        assert_eq!(text.contains("no connections"), passes, "{extra}: {text}");
    }
}

/// A session with the very settings of an old revision may not name it either.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_names_no_old_revision() {
    let server = boot(DeploymentMode::SingleUser, false).await;
    let (task_id, session) = server.made(server.post("/tasks", None, &task(json!({}))).await);
    let fields = json!({ "sandbox": { "sudo": armed() } });
    let origins = BTreeMap::from([("sandbox.sudo", vec![layer("user")])]);
    store_contract(
        &server.state,
        fields.clone(),
        None,
        &origins,
        None,
        Some(&session),
    )
    .await;
    let tokens = &server.state.sdk_tokens;
    let token = tokens.mint_session_launch_token(&task_id, None, &session).expect("a token");
    let token = past_the_routes(&token);
    let old = server.store_old("nightly", armed()).await;
    let request = task(json!({ "executionProfile": { "revision": old } }));
    let (status, text) = server.post("/tasks", Some(&token), &request).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{text}");
    assert!(text.contains("publish the profile again"), "{text}");
    server.made(server.post("/tasks", Some(&token), &task(fields)).await);
}

/// The Manager's token, the one session credential that may create tasks.
#[tokio::test(flavor = "multi_thread")]
async fn a_manager_gets_no_more_than_its_contract() {
    let server = boot(DeploymentMode::MultiTenant, true).await;
    let (_, session) =
        server.made(server.post("/tasks", Some(&jwt("owner")), &task(json!({}))).await);
    let organization = ah_local_db::TenantId::new(ORG).expect("an organization");
    let token = ah_rest_server::manager_consent::mint_manager_jwt_with(
        &server.state.config,
        "somebody",
        &ah_local_db::TenantContext::new(organization),
        &session,
        std::time::Duration::from_secs(600),
    )
    .expect("a token");
    let token = format!("Bearer {token}");
    let request = task(json!({ "sudo": armed() }));
    let (status, text) = server.post("/tasks", Some(&token), &request).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{text}");
    assert!(text.contains("its own contract"), "{text}");
    server.made(server.post("/tasks", Some(&token), &task(json!({}))).await);
}

/// A session request may not allow commands: a session has no contract of its own
/// that records their origin.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_request_allows_no_commands() {
    let server = boot(DeploymentMode::SingleUser, true).await;
    let request = |sandbox: Value| {
        json!({
            "prompt": "hi", "sandbox": sandbox,
            "agent": { "software": "claude", "version": "latest" }, "model": "sonnet",
        })
    };
    let owner = owner();
    let refused = request(json!({ "sudo": armed() }));
    let (status, text) = server.post("/sessions", Some(&owner), &refused).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{text}");
    assert!(text.contains("create a task instead"), "{text}");
    let (_, text) = server.post("/sessions", Some(&owner), &request(json!({}))).await;
    assert!(!text.contains("create a task instead"), "{text}");
}

fn layer(scope: &str) -> FieldOrigin {
    FieldOrigin::Layer {
        scope: scope.to_string(),
        tier: "configured".to_string(),
        source: None,
    }
}

/// Store a contract with `fields`, as an admission of an earlier version did.
async fn store_contract(
    state: &AppState,
    fields: Value,
    revision: Option<&str>,
    origins: &BTreeMap<&str, Vec<FieldOrigin>>,
    parent: Option<&str>,
    session: Option<&str>,
) -> AdmittedContract {
    let fields: ExecutionProfileBody = serde_json::from_value(fields).expect("a profile");
    let sealed = canonicalize(ExecutionContract {
        schema_version: CONTRACT_SCHEMA_VERSION,
        profile: revision.map(|_| "nightly".to_string()),
        profile_revision: revision.map(str::to_string),
        fields,
        workspace: None,
        sandbox: None,
        closure: None,
        grants: Default::default(),
        launch_slot: None,
        llm_policy: None,
        contraction: None,
        policy_revision: policy_revision([]),
    })
    .expect("a contract");
    let id = format!("ctr_{}", uuid::Uuid::new_v4().simple());
    let origins = serde_json::to_string(origins).expect("the origins");
    let mut tx = state.db.begin_tenant_tx(DEFAULT_TENANT_ID).await.expect("tx");
    let outcome = ExecutionContracts::insert(
        tx.as_mut(),
        DEFAULT_TENANT_ID,
        &NewContract {
            contract_id: &id,
            team_key: "",
            digest: &sealed.digest,
            document: &sealed.canonical_json,
            origins: &origins,
            caller_kind: "manual",
            caller_ref: None,
            task_id: None,
            session_id: Some(session.unwrap_or(&id)),
            parent_contract_id: parent,
            idempotency_key: None,
            request_digest: None,
            principal: None,
            scope_workspace: None,
            binding: None,
        },
    )
    .await
    .expect("insert");
    tx.commit().await.expect("commit");
    match outcome {
        ContractInsertOutcome::Inserted(stored) => {
            AdmittedContract::from_stored(stored).expect("a contract")
        }
        other => panic!("not stored: {other:?}"),
    }
}

/// A task that waited is judged at its dispatch by the origins in its contract,
/// and a child by its parent's.
#[tokio::test(flavor = "multi_thread")]
async fn a_waiting_task_is_judged_by_its_contracts_origins() {
    let server = boot(DeploymentMode::SingleUser, true).await;
    let state = &server.state;
    let fields = || json!({ "sandbox": { "sudo": armed() } });
    let settings: SudoConfig = serde_json::from_value(armed()).expect("settings");
    let old = server.store_old("nightly", armed()).await;
    let inline = FieldOrigin::Inline {
        field: "CreateTaskRequest.sandbox".to_string(),
    };
    let from_revision = FieldOrigin::Revision {
        revision: old.clone(),
    };
    let binding = FieldOrigin::Binding {
        binding: "b".to_string(),
    };
    for (key, origin, revision, proven) in [
        ("sandbox.sudo", Some(layer("db-org")), None, true),
        ("sandbox.sudo", Some(layer("db-team")), None, true),
        ("sandbox.sudo", Some(layer("user")), None, true),
        // A request stated them before anybody asked who may.
        ("sandbox.sudo", Some(inline), None, false),
        ("sandbox.sudo", Some(FieldOrigin::Accepted), None, true),
        // Before the field had an origin of its own.
        ("sandbox", Some(layer("db-org")), None, true),
        ("sandbox", Some(layer("db-workspace")), None, false),
        ("sandbox.sudo", Some(layer("db-workspace")), None, false),
        ("sandbox.sudo", Some(layer("db-repo")), None, false),
        ("sandbox.sudo", Some(layer("workspace-file")), None, false),
        ("sandbox.sudo", Some(layer("repo")), None, false),
        ("sandbox.sudo", Some(layer("cli-config")), None, false),
        ("sandbox.sudo", Some(layer("a-layer-of-later")), None, false),
        ("sandbox.sudo", Some(binding), None, false),
        (
            "sandbox.sudo",
            Some(from_revision),
            Some(old.as_str()),
            false,
        ),
        ("sandbox.sudo", None, None, false),
    ] {
        let label = format!("{key}, {origin:?}");
        let origins = BTreeMap::from([(key, origin.into_iter().collect::<Vec<_>>())]);
        let person = owner();
        let (_, session) =
            server.made(server.post("/tasks", Some(&person), &task(json!({}))).await);
        let own = store_contract(state, fields(), revision, &origins, None, Some(&session)).await;
        let inherited = BTreeMap::from([("sandbox.sudo", vec![FieldOrigin::Parent])]);
        let child =
            store_contract(state, fields(), revision, &inherited, Some(&own.id), None).await;
        for contract in [&own, &child] {
            let again = reauthorize(&state.db, DEFAULT_TENANT_ID, contract).await;
            let sudo: Vec<_> = again.iter().filter(|d| d.field == "sandbox.sudo").collect();
            assert_eq!(sudo.is_empty(), proven, "{label}: {again:?}");
            assert!(!format!("{sudo:?}").contains(COMMAND), "{label}");
            let refused = judge_dispatch(
                &state.db,
                DEFAULT_TENANT_ID,
                Some(&settings),
                Some(contract),
            );
            assert_eq!(refused.await.is_empty(), proven, "{label}");
        }
        // A launch of that session with its settings needs their proof too.
        let launch = task(json!({ "sudo": armed(), "parentSessionId": session }));
        let (status, text) = server.post("/tasks", Some(&owner()), &launch).await;
        assert_eq!(
            status == StatusCode::CREATED,
            proven,
            "{label}: {status} {text}"
        );
    }
    // A child whose parent is gone, and a session with other settings than its
    // contract's or without a contract.
    let inherited = BTreeMap::from([("sandbox.sudo", vec![FieldOrigin::Parent])]);
    let orphan = store_contract(state, fields(), None, &inherited, None, None).await;
    assert!(!reauthorize(&state.db, DEFAULT_TENANT_ID, &orphan).await.is_empty());
    let origins = BTreeMap::from([("sandbox.sudo", vec![layer("db-org")])]);
    let other = json!({ "sandbox": { "sudo": { "allowed-commands": "other" } } });
    let other = store_contract(state, other, None, &origins, None, None).await;
    for contract in [None, Some(&other)] {
        let refused = judge_dispatch(&state.db, DEFAULT_TENANT_ID, Some(&settings), contract).await;
        assert!(
            refused.iter().any(|d| d.message.contains("start it again")),
            "{refused:?}"
        );
        let none = judge_dispatch(&state.db, DEFAULT_TENANT_ID, None, contract).await;
        assert!(none.is_empty(), "{none:?}");
    }
}

/// The server names each profile to publish again: its newest revision, and one
/// that a binding pins.
#[tokio::test(flavor = "multi_thread")]
async fn the_server_names_the_profiles_to_publish_again() {
    let server = boot(DeploymentMode::SingleUser, true).await;
    let db = &server.state.db;
    server.store_old("harmless", json!({ "run-as": "somebody" })).await;
    let old = server.store_old("nightly", armed()).await;
    assert_eq!(name_unproven_revisions(db).await, vec![old.clone()]);

    server.configure(FragmentScope::Org, "", armed()).await;
    // The time of a publication is its order.
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    let path = "/execution-profiles/nightly/publish";
    let (status, text) = server.post(path, Some(&owner()), &json!({})).await;
    assert_eq!(status, StatusCode::CREATED, "{text}");
    assert_eq!(name_unproven_revisions(db).await, Vec::<String>::new());

    let mut tx = db.begin_tenant_tx(DEFAULT_TENANT_ID).await.expect("tx");
    ExecutionProfileRevisions::create_binding(
        tx.as_mut(),
        DEFAULT_TENANT_ID,
        &NewBinding {
            binding_id: "b",
            team_key: "",
            consumer_kind: "schedule",
            consumer_id: "s",
            profile_name: "nightly",
            profile_revision: &old,
            created_by: "somebody",
        },
    )
    .await
    .expect("a binding");
    tx.commit().await.expect("commit");
    assert_eq!(name_unproven_revisions(db).await, vec![old]);
}
