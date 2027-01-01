// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M9d verification, "the tenant's owner layer" and "install approval and
//! updates", at the routes: on a multi-tenant server, an organization owner's
//! approval through the install and grants routes is the owner layer the core
//! reads for that organization's plugin; a member's is refused and writes
//! nothing; the organization's `extensions` fragment caps what an approval
//! grants; another organization's install grants nothing; and an update that
//! widens a plugin's intent requests stays pending under `only-manual-update`
//! and `auto-update-only-with-the-same-capabilities` and installs under
//! `auto-update-always`, while an update with the same requests installs under
//! the second policy. Adding or removing an Extension takes the same role: any
//! other caller is refused and nothing is written.
//!
//! No mocks: a real server ([`RestHarness`], multi-tenant mode, its migrated
//! SQLite), real signed artifacts in a real registry, signed tenant JWTs, and
//! the core's real `decide` over the real broker for the grant observed.

#[path = "support/test_log.rs"]
mod test_log;

use std::path::PathBuf;
use std::sync::Arc;

use ah_extensions::capability::{CapabilityAccess, CapabilitySubject, PartType};
use ah_extensions::site_pack_promotion::CapturedSitePacks;
use ah_extensions::{
    PartGrant, PublisherIdentity, Registry, TrustedGrants, TrustedScope, load_extension,
};
use ah_local_db::{ConfigFragmentsStore, FragmentScope, NewConfigFragment};
use ah_plugin_protocol::messages::INTENT_ERROR_NOT_GRANTED;
use ah_rest_server::ServerConfig;
use ah_rest_server::config::{AcpConfig, DeploymentMode};
use ah_rest_server::extension_install::link_of;
use ah_rest_server::plugin_intent_grants::TenantIntentGrants;
use ah_rest_server::plugin_intents::{IntentLine, decide};
use ah_rest_server::read_only_roles::READ_ONLY_ROLE_REFUSAL;
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use reqwest::StatusCode;
use serde_json::{Value, json};
use test_log::TestLog;

const EXTENSION: &str = "cost-widget";
const PLUGIN: &str = "acme-cost";
const PART: &str = "cost";
const SESSION: &str = "01JDX7Q3SESSION";

/// Signed JWT claims of a multi-tenant caller.
#[derive(serde::Serialize)]
struct TenantClaims {
    sub: String,
    exp: usize,
    org_id: Option<String>,
    project_id: Option<String>,
    roles: Vec<String>,
}

fn bearer(secret: &str, user: &str, org: &str, role: &str) -> String {
    let claims = TenantClaims {
        sub: user.to_string(),
        exp: usize::try_from((chrono::Utc::now() + chrono::Duration::hours(1)).timestamp())
            .expect("positive timestamp"),
        org_id: Some(org.to_string()),
        project_id: None,
        roles: vec![role.to_string()],
    };
    let token = jsonwebtoken::encode(
        &jsonwebtoken::Header::default(),
        &claims,
        &jsonwebtoken::EncodingKey::from_secret(secret.as_bytes()),
    )
    .expect("encode JWT");
    format!("Bearer {token}")
}

/// Restores `AH_HOME` on drop.
struct HomeGuard(Option<String>);

impl Drop for HomeGuard {
    fn drop(&mut self) {
        unsafe {
            match &self.0 {
                Some(home) => std::env::set_var("AH_HOME", home),
                None => std::env::remove_var("AH_HOME"),
            }
        }
    }
}

struct Fixture {
    harness: RestHarness,
    client: reqwest::Client,
    secret: String,
    registry: PathBuf,
    publisher: PublisherIdentity,
    work: tempfile::TempDir,
    _home: HomeGuard,
}

impl Fixture {
    async fn start() -> Self {
        let work = tempfile::tempdir().unwrap();
        let home = work.path().join("ah-home");
        std::fs::create_dir_all(&home).unwrap();
        let guard = HomeGuard(std::env::var("AH_HOME").ok());
        unsafe { std::env::set_var("AH_HOME", &home) };
        let secret = format!("extension-grants-{}", uuid::Uuid::new_v4());
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            jwt_secret: Some(secret.clone()),
            deployment_mode: DeploymentMode::MultiTenant,
            acp: AcpConfig {
                enabled: false,
                bind_addr: "127.0.0.1:0".parse().unwrap(),
                ..AcpConfig::default()
            },
            ..ServerConfig::default()
        };
        let harness =
            RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await;
        Self {
            harness,
            client: reqwest::Client::new(),
            secret,
            registry: work.path().join("registry"),
            publisher: PublisherIdentity::from_seed("acme", [9; 32]),
            work,
            _home: guard,
        }
    }

    fn org(&self) -> (String, String, String) {
        let org = uuid::Uuid::new_v4().to_string();
        (
            bearer(&self.secret, &format!("owner-{org}"), &org, "owner"),
            bearer(&self.secret, &format!("member-{org}"), &org, "user"),
            org,
        )
    }

    /// Publish `version`, whose UI plugin asks for the popup intent and, with
    /// `switch`, for the account switch too.
    fn publish(&self, version: &str, switch: bool) {
        let dir = self.work.path().join(format!("src-{version}"));
        std::fs::create_dir_all(dir.join(PART)).unwrap();
        std::fs::write(
            dir.join("extension.toml"),
            format!(
                "name = \"{EXTENSION}\"\nversion = \"{version}\"\ndescription = \"Cost.\"\n\
                 [[ui_plugins]]\npath = \"{PART}\"\n"
            ),
        )
        .unwrap();
        let switch = if switch {
            r#", { "form": "account.switch", "scope": { "sessions": "any" }, "required": false,
                  "reason": "Switch the account" }"#
        } else {
            ""
        };
        std::fs::write(
            dir.join(PART).join("ah-plugin.json"),
            format!(
                r#"{{ "id": "{PLUGIN}", "version": "{version}", "main": "index.mjs",
                     "capabilities": {{ "sessions": ["read"], "intents": [
                       {{ "form": "session.open-popup", "scope": {{ "sessions": "any" }},
                          "required": false, "reason": "Open the cost popup" }}{switch} ] }} }}"#
            ),
        )
        .unwrap();
        std::fs::write(
            dir.join(PART).join("index.mjs"),
            "export function activate() {}\n",
        )
        .unwrap();
        Registry::new(&self.registry)
            .publish(&load_extension(&dir).unwrap(), &dir, &self.publisher)
            .unwrap();
    }

    async fn send(
        &self,
        log: &mut TestLog,
        method: reqwest::Method,
        path: &str,
        authorization: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut request = self
            .client
            .request(
                method.clone(),
                format!("{}/api/v1{path}", self.harness.rest_url),
            )
            .header("authorization", authorization);
        if let Some(body) = &body {
            request = request.json(body);
        }
        let response = request.send().await.expect("request");
        let status = response.status();
        let text = response.text().await.expect("body");
        log.record(format!("{method} {path} {body:?}\n-> {status} {text}"));
        (
            status,
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        )
    }

    /// Install `spec` as `authorization`, approving everything it requests.
    async fn install(
        &self,
        log: &mut TestLog,
        authorization: &str,
        spec: &str,
        policy: Option<&str>,
    ) -> (StatusCode, Value) {
        let (status, plan) = self
            .send(
                log,
                reqwest::Method::POST,
                "/extensions/install/plan",
                authorization,
                Some(json!({ "name": spec, "marketplace": self.registry })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{plan}");
        let approvals: Vec<Value> = plan["parts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|part| {
                json!({ "partType": part["partType"], "partId": part["partId"],
                        "approved": part["requested"] })
            })
            .collect();
        let mut body =
            json!({ "name": spec, "marketplace": self.registry, "approvals": approvals });
        if let Some(policy) = policy {
            body["updatePolicy"] = json!(policy);
        }
        self.send(
            log,
            reqwest::Method::POST,
            "/extensions/install",
            authorization,
            Some(body),
        )
        .await
    }

    async fn update(&self, log: &mut TestLog, authorization: &str, spec: &str) -> Value {
        let (status, body) = self
            .send(
                log,
                reqwest::Method::POST,
                "/extensions/update",
                authorization,
                Some(json!({ "name": spec, "marketplace": self.registry })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }
}

/// What the core answers the plugin's popup intent in `org` right now.
async fn popup_outcome(fixture: &Fixture, log: &mut TestLog, org: &str) -> String {
    let grants = TenantIntentGrants::load(&fixture.harness.db, org).await.expect("grants");
    let params = json!({
        "requestId": "p:1",
        "plugin": PLUGIN,
        "url": format!("agent-harbor://session/{SESSION}/popup/cost"),
    });
    let line = decide(Some("tenant"), Some(org), &params, &grants);
    log.record(format!("popup intent in {org}: {line:?}"));
    match line {
        IntentLine::Answer { result, .. } => result.error.map(|e| e.code).unwrap_or_default(),
        IntentLine::Deliver { .. } => "deliver".to_string(),
        IntentLine::DeliverSession { .. } => "deliver-session".to_string(),
        IntentLine::SwitchAccount { .. } => "switch".to_string(),
        IntentLine::Drop => "drop".to_string(),
    }
}

fn popup_any() -> Value {
    json!({ "name": "intent.session.open-popup",
            "scope": { "kind": "intent-sessions", "sessions": "any" } })
}

fn approved_names(grants: &Value) -> Vec<String> {
    grants["parts"][0]["approved"]
        .as_array()
        .unwrap()
        .iter()
        .map(|access| access["name"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn an_owners_approval_is_the_owner_layer_within_the_org_ceiling() {
    let mut log = TestLog::new("an_owners_approval_is_the_owner_layer_within_the_org_ceiling");
    let fx = Fixture::start().await;
    fx.publish("1.0.0", false);
    let (owner_a, member_a, org_a) = fx.org();
    let (owner_b, _, org_b) = fx.org();

    // A member cannot install, and nothing is written.
    let (status, body) = fx.install(&mut log, &member_a, EXTENSION, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(link_of(&fx.harness.db, &org_a, PLUGIN).await.unwrap().is_none());
    assert_eq!(
        popup_outcome(&fx, &mut log, &org_a).await,
        INTENT_ERROR_NOT_GRANTED
    );

    // The owner's approval is the owner layer the core reads.
    let (status, body) = fx.install(&mut log, &owner_a, EXTENSION, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        popup_outcome(&fx, &mut log, &org_a).await,
        "deliver-session"
    );

    // A member cannot change or revoke a grant either.
    let path = format!("/extensions/{EXTENSION}/grants");
    let (status, _) = fx
        .send(
            &mut log,
            reqwest::Method::PUT,
            &path,
            &member_a,
            Some(json!({ "approvals": [
                { "partType": "ui-plugin", "partId": PART, "approved": [] } ] })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = fx
        .send(
            &mut log,
            reqwest::Method::POST,
            &format!("{path}/revoke"),
            &member_a,
            Some(json!({ "partType": "ui-plugin", "partId": PART, "access": popup_any() })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        popup_outcome(&fx, &mut log, &org_a).await,
        "deliver-session"
    );

    // Another organization's install grants nothing here, and this one's
    // grants nothing there.
    let (status, _) = fx.send(&mut log, reqwest::Method::GET, &path, &owner_b, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(link_of(&fx.harness.db, &org_b, PLUGIN).await.unwrap().is_none());
    assert_eq!(
        popup_outcome(&fx, &mut log, &org_b).await,
        INTENT_ERROR_NOT_GRANTED
    );

    // The org's ceiling caps the approval: allow only the plugin's packaged
    // code, then approve everything again; the popup stays out.
    let artifact = Registry::new(&fx.registry).verify(EXTENSION, "1.0.0").unwrap();
    let subject = CapabilitySubject::new(
        EXTENSION,
        PartType::UiPlugin,
        PART,
        "acme",
        artifact.publisher_key(),
    )
    .unwrap();
    let packaged: Vec<CapabilityAccess> = artifact
        .part_envelopes()
        .unwrap()
        .into_iter()
        .flat_map(|envelope| envelope.requested().clone())
        .filter(|access| format!("{:?}", access.name()).contains("PackagedCode"))
        .collect();
    assert!(
        !packaged.is_empty(),
        "the plugin requests its packaged code"
    );
    let ceiling = TrustedGrants::empty(TrustedScope::of(config_core::Scope::DbOrg).unwrap())
        .with_grant(PartGrant::ceiling(subject, packaged));
    let mut document = json!({ "extensions": {} });
    let mut enforced = Vec::new();
    ceiling.write_into(&mut document, &mut enforced, EXTENSION);
    ConfigFragmentsStore::for_database(&fx.harness.db)
        .upsert_fragment(
            &org_a,
            &NewConfigFragment {
                scope: FragmentScope::Org,
                scope_key: String::new(),
                fragment_name: "extensions".to_string(),
                document,
                enforced,
                updated_by: Some("admin".to_string()),
            },
        )
        .await
        .unwrap();
    // At use time the ceiling applies at once.
    assert_eq!(
        popup_outcome(&fx, &mut log, &org_a).await,
        INTENT_ERROR_NOT_GRANTED
    );
    let (_, grants) = fx.send(&mut log, reqwest::Method::GET, &path, &owner_a, None).await;
    let requested = grants["parts"][0]["requested"].clone();
    let (status, grants) = fx
        .send(
            &mut log,
            reqwest::Method::PUT,
            &path,
            &owner_a,
            Some(json!({ "approvals": [
                { "partType": "ui-plugin", "partId": PART, "approved": requested } ] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{grants}");
    let effective: Vec<&str> = grants["parts"][0]["effective"]
        .as_array()
        .unwrap()
        .iter()
        .map(|access| access["name"].as_str().unwrap())
        .collect();
    assert!(
        !effective.contains(&"intent.session.open-popup"),
        "{grants}"
    );
    assert!(approved_names(&grants).contains(&"intent.session.open-popup".to_string()));
    assert_eq!(
        popup_outcome(&fx, &mut log, &org_a).await,
        INTENT_ERROR_NOT_GRANTED
    );

    // Revoking one grant takes effect at the next use.
    ConfigFragmentsStore::for_database(&fx.harness.db)
        .delete_fragment(&org_a, FragmentScope::Org, "", "extensions")
        .await
        .unwrap();
    let (status, _) = fx
        .send(
            &mut log,
            reqwest::Method::PUT,
            &path,
            &owner_a,
            Some(json!({ "approvals": [
                { "partType": "ui-plugin", "partId": PART,
                  "approved": grants["parts"][0]["requested"] } ] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        popup_outcome(&fx, &mut log, &org_a).await,
        "deliver-session"
    );
    let (status, grants) = fx
        .send(
            &mut log,
            reqwest::Method::POST,
            &format!("{path}/revoke"),
            &owner_a,
            Some(json!({ "partType": "ui-plugin", "partId": PART, "access": popup_any() })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{grants}");
    assert!(!approved_names(&grants).contains(&"intent.session.open-popup".to_string()));
    assert_eq!(
        popup_outcome(&fx, &mut log, &org_a).await,
        INTENT_ERROR_NOT_GRANTED
    );
    fx.harness.shutdown();
}

#[tokio::test]
async fn an_update_that_widens_the_intents_waits_unless_the_policy_extends_grants() {
    let mut log =
        TestLog::new("an_update_that_widens_the_intents_waits_unless_the_policy_extends_grants");
    let fx = Fixture::start().await;
    fx.publish("1.0.0", false);
    fx.publish("1.0.1", false);
    fx.publish("1.1.0", true);
    let (manual, _, _) = fx.org();
    let (same, _, _) = fx.org();
    let (always, _, org_always) = fx.org();

    // Under `only-manual-update` nothing installs by itself, not even an
    // update with the same requests.
    let (status, body) = fx.install(&mut log, &manual, &format!("{EXTENSION}@1.0.0"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let outcome = fx.update(&mut log, &manual, &format!("{EXTENSION}@1.0.1")).await;
    assert_eq!(outcome["outcome"], "pending", "{outcome}");
    assert_eq!(outcome["version"], "1.0.0");

    // Under `auto-update-only-with-the-same-capabilities` the same requests
    // install, carrying the approvals; a new intent form waits.
    let (status, body) = fx
        .install(
            &mut log,
            &same,
            &format!("{EXTENSION}@1.0.0"),
            Some("auto-update-only-with-the-same-capabilities"),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let outcome = fx.update(&mut log, &same, &format!("{EXTENSION}@1.0.1")).await;
    assert_eq!(outcome["outcome"], "installed", "{outcome}");
    assert_eq!(outcome["version"], "1.0.1");
    let outcome = fx.update(&mut log, &same, &format!("{EXTENSION}@1.1.0")).await;
    assert_eq!(outcome["outcome"], "pending", "{outcome}");
    assert!(
        outcome["detail"].as_str().unwrap_or_default().contains("1.1.0"),
        "{outcome}"
    );
    let (_, grants) = fx
        .send(
            &mut log,
            reqwest::Method::GET,
            &format!("/extensions/{EXTENSION}/grants"),
            &same,
            None,
        )
        .await;
    assert_eq!(
        grants["version"], "1.0.1",
        "the pending update changed nothing"
    );
    assert!(approved_names(&grants).contains(&"intent.session.open-popup".to_string()));

    // Under `auto-update-always` the widened update installs and extends the
    // grants to the new form.
    let (status, body) = fx
        .install(
            &mut log,
            &always,
            &format!("{EXTENSION}@1.0.1"),
            Some("auto-update-always"),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let outcome = fx.update(&mut log, &always, &format!("{EXTENSION}@1.1.0")).await;
    assert_eq!(outcome["outcome"], "installed", "{outcome}");
    let (_, grants) = fx
        .send(
            &mut log,
            reqwest::Method::GET,
            &format!("/extensions/{EXTENSION}/grants"),
            &always,
            None,
        )
        .await;
    assert_eq!(grants["version"], "1.1.0");
    assert!(
        approved_names(&grants).contains(&"intent.account.switch".to_string()),
        "{grants}"
    );
    assert_eq!(
        popup_outcome(&fx, &mut log, &org_always).await,
        "deliver-session"
    );
    fx.harness.shutdown();
}

/// The configuration file and the whole Extension store under `home`, as path
/// and bytes: what adding or removing an Extension writes.
fn written_state(home: &std::path::Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    let mut state = std::collections::BTreeMap::new();
    let mut pending = vec![
        home.join("config.toml"),
        home.join("extensions"),
        home.join("extras"),
    ];
    while let Some(path) = pending.pop() {
        if path.is_dir() {
            pending.extend(std::fs::read_dir(&path).unwrap().map(|entry| entry.unwrap().path()));
        } else if path.is_file() {
            let bytes = std::fs::read(&path).unwrap();
            state.insert(path, bytes);
        }
    }
    state
}

/// `POST /extensions` and `DELETE /extensions/{name}` through the real router:
/// a viewer, a member and a `user` get `403` and leave the configuration and
/// the store byte for byte as they were, `purge` included; an owner and an
/// operator add and remove. (A single-user server's caller is its owner:
/// `extensions_rest_lifecycle` adds and removes there.)
#[tokio::test]
async fn adding_or_removing_an_extension_needs_the_owner_or_operator_role() {
    use reqwest::Method;

    let mut log = TestLog::new("adding_or_removing_an_extension_needs_the_owner_or_operator_role");
    let fx = Fixture::start().await;
    let home = fx.work.path().join("ah-home");
    let source = |name: &str| {
        let dir = fx.work.path().join(format!("add-{name}"));
        std::fs::create_dir_all(dir.join("skills")).unwrap();
        std::fs::write(dir.join("skills/note.md"), "# Note\n").unwrap();
        std::fs::write(
            dir.join("extension.toml"),
            format!(
                "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"A note.\"\n\
                 [[skills]]\npath = \"skills/note.md\"\n"
            ),
        )
        .unwrap();
        dir
    };
    let add = |name: &str| json!({ "name": name, "from": source(name) });
    let (owner, _, org) = fx.org();
    let operator = bearer(&fx.secret, &format!("operator-{org}"), &org, "operator");

    // One Extension is already there, so a removal has something to remove.
    let (status, body) = fx
        .send(
            &mut log,
            Method::POST,
            "/extensions",
            &owner,
            Some(add("kept")),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["default"], json!(["kept"]));
    let before = written_state(&home);
    assert!(
        before.contains_key(&home.join("extensions/kept/extension.toml"))
            && before.contains_key(&home.join("config.toml")),
        "the snapshot must cover the configuration and the store: {:?}",
        before.keys()
    );

    for role in ["viewer", "member", "user"] {
        let caller = bearer(&fx.secret, &format!("{role}-{org}"), &org, role);
        for (method, path, body) in [
            (Method::POST, "/extensions", Some(add("other"))),
            (Method::DELETE, "/extensions/kept", None),
            (Method::DELETE, "/extensions/kept?purge=true", None),
        ] {
            let (status, answer) = fx.send(&mut log, method.clone(), path, &caller, body).await;
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "{role} {method} {path}: {answer}"
            );
            // A viewer's request is refused before the route.
            let words = match role {
                "viewer" => READ_ONLY_ROLE_REFUSAL,
                _ => "needs the organization owner or operator role",
            };
            assert!(
                answer.to_string().contains(words),
                "{role} {method} {path}: {answer}"
            );
            assert_eq!(
                written_state(&home),
                before,
                "{role} {method} {path} must write nothing"
            );
        }
    }

    // An operator adds and purges; the owner removes the first one.
    let (status, body) = fx
        .send(
            &mut log,
            Method::POST,
            "/extensions",
            &operator,
            Some(add("other")),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(home.join("extensions/other/extension.toml").is_file());
    let (status, body) = fx
        .send(
            &mut log,
            Method::DELETE,
            "/extensions/other?purge=true",
            &operator,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!home.join("extensions/other").exists());
    let (status, body) = fx
        .send(
            &mut log,
            Method::DELETE,
            "/extensions/kept?purge=true",
            &owner,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["default"], json!([]));
    assert!(!home.join("extensions/kept").exists());
    fx.harness.shutdown();
}

/// Every file below `roots`, as path and bytes.
fn files_under(roots: &[PathBuf]) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    let mut state = std::collections::BTreeMap::new();
    let mut pending = roots.to_vec();
    while let Some(path) = pending.pop() {
        if path.is_dir() {
            pending.extend(std::fs::read_dir(&path).unwrap().map(|entry| entry.unwrap().path()));
        } else if path.is_file() {
            state.insert(path.clone(), std::fs::read(&path).unwrap());
        }
    }
    state
}

/// Restores the test process's working directory, which the server reads as
/// its workspace root (`.ah/org/extensions` is the organization's registry).
struct CwdGuard(PathBuf);

impl Drop for CwdGuard {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.0);
    }
}

/// `POST /extensions/publish` through the real router: a viewer, a member and
/// a `user` get `403` for an organization-internal and an outward publish, and
/// the store, the organization's registry and the Marketplace registry stay
/// byte for byte as they were; so does an Extension that declares a valid site
/// pack beside other content or beside one more manifest key, and one whose
/// site pack does not load. An Extension that carries only site packs (scripts
/// and a fixture directory) still takes the approval path without the role.
/// An owner and an operator publish to both registries.
#[tokio::test]
async fn publishing_an_extension_needs_the_owner_or_operator_role() {
    use reqwest::Method;

    let mut log = TestLog::new("publishing_an_extension_needs_the_owner_or_operator_role");
    let fx = Fixture::start().await;
    let home = fx.work.path().join("ah-home");
    let workspace = fx.work.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let _cwd = CwdGuard(std::env::current_dir().unwrap());
    std::env::set_current_dir(&workspace).unwrap();
    let org_registry = workspace.join(".ah/org/extensions");
    let market = fx.work.path().join("market");
    let source = |name: &str| {
        let dir = fx.work.path().join(format!("publish-{name}"));
        std::fs::create_dir_all(dir.join("skills")).unwrap();
        std::fs::write(dir.join("skills/note.md"), "# Note\n").unwrap();
        std::fs::write(
            dir.join("extension.toml"),
            format!(
                "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"A note.\"\n\
                 [[skills]]\npath = \"skills/note.md\"\n"
            ),
        )
        .unwrap();
        dir
    };
    // A site pack, alone, beside a skill or beside one more manifest key. A
    // valid pack names a fixture directory; one without fixtures does not
    // load (`capture` refuses it).
    let site_pack_source = |name: &str, with_skill: bool, extra_key: &str, fixtures: bool| {
        let dir = fx.work.path().join(format!("publish-{name}"));
        std::fs::create_dir_all(dir.join("scripts")).unwrap();
        std::fs::write(dir.join("scripts/search.js"), "return 'listings';\n").unwrap();
        let fixtures_line = if fixtures {
            std::fs::create_dir_all(dir.join("fixtures/shop")).unwrap();
            std::fs::write(dir.join("fixtures/shop/search.html"), "<p>results</p>\n").unwrap();
            "fixtures = [\"fixtures/shop\"]\n"
        } else {
            ""
        };
        let mut manifest = format!(
            "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"Shop tools.\"\n{extra_key}\n\
             [[site_packs]]\nname = \"shop\"\nclass = \"dealer-shop\"\n\
             domains = [\"shop.example\"]\nlogin = \"interactive\"\n\
             terms_posture = \"allows-reading\"\n{fixtures_line}\
             health_check = {{ script = \"search\", url = \"https://shop.example/\" }}\n\n\
             [[site_packs.scripts]]\nname = \"search\"\npath = \"scripts/search.js\"\n"
        );
        if with_skill {
            std::fs::create_dir_all(dir.join("skills")).unwrap();
            std::fs::write(dir.join("skills/note.md"), "# Note\n").unwrap();
            manifest.push_str("\n[[skills]]\npath = \"skills/note.md\"\n");
        }
        std::fs::write(dir.join("extension.toml"), manifest).unwrap();
        dir
    };
    let internal = |dir: &std::path::Path| json!({ "path": dir, "requester": "rest-test", "orgInternal": true });
    let outward = |dir: &std::path::Path| json!({ "path": dir, "requester": "rest-test", "marketplace": market });
    let (owner, _, org) = fx.org();
    let operator = bearer(&fx.secret, &format!("operator-{org}"), &org, "operator");
    let snapshot = || files_under(&[home.clone(), workspace.join(".ah"), market.clone()]);

    let refused = source("refused");
    let mixed = site_pack_source("mixed-tools", true, "", true);
    let extra_key = site_pack_source("keyed-tools", false, "default_enabled = true\n", true);
    let unloadable = site_pack_source("unloadable-tools", true, "", false);
    let packs_only = site_pack_source("shop-tools", false, "", true);
    // The rows below are only meaningful if the site-pack branch is reached:
    // every valid fixture loads, and the unloadable one does not.
    for dir in [&mixed, &extra_key, &packs_only] {
        if let Err(error) = CapturedSitePacks::capture(dir) {
            panic!(
                "{} must load as a site-pack Extension: {error}",
                dir.display()
            );
        }
    }
    assert!(
        CapturedSitePacks::capture(&unloadable).is_err(),
        "a site pack without fixtures must not load"
    );
    let before = snapshot();
    for role in ["viewer", "member", "user"] {
        let caller = bearer(&fx.secret, &format!("{role}-{org}"), &org, role);
        for (what, body) in [
            ("internal", internal(&refused)),
            ("outward", outward(&refused)),
            ("mixed internal", internal(&mixed)),
            ("mixed outward", outward(&mixed)),
            ("extra key internal", internal(&extra_key)),
            ("extra key outward", outward(&extra_key)),
            ("unloadable mixed internal", internal(&unloadable)),
            ("unloadable mixed outward", outward(&unloadable)),
        ] {
            let (status, answer) = fx
                .send(
                    &mut log,
                    Method::POST,
                    "/extensions/publish",
                    &caller,
                    Some(body),
                )
                .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{role} {what}: {answer}");
            let words = match role {
                "viewer" => READ_ONLY_ROLE_REFUSAL,
                _ => "publishing an Extension needs the organization owner or operator role",
            };
            assert!(
                answer.to_string().contains(words),
                "{role} {what}: {answer}"
            );
            assert_eq!(snapshot(), before, "{role} {what} must write nothing");
        }
    }

    // An Extension that carries only a site pack (its scripts and a fixture
    // directory) is not refused for the role: it waits for a person's approval
    // of the pack. Nothing is published; the store gains only the server's
    // publisher identity and the audit line that every refused promotion
    // leaves.
    let member = bearer(&fx.secret, &format!("member-{org}"), &org, "member");
    let (status, answer) = fx
        .send(
            &mut log,
            Method::POST,
            "/extensions/publish",
            &member,
            Some(internal(&packs_only)),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    assert!(
        answer.to_string().contains("SITE_PACK_UNAPPROVED"),
        "{answer}"
    );
    assert!(
        !answer.to_string().contains("owner or operator role"),
        "{answer}"
    );
    let publisher_seed = home.join("extensions/publisher.seed");
    let audit_log = home.join("extensions/site-pack-audit.jsonl");
    let mut waiting = snapshot();
    assert!(
        waiting.remove(&publisher_seed).is_some(),
        "the server's publisher identity is created"
    );
    let audit = String::from_utf8(waiting.remove(&audit_log).unwrap_or_default()).unwrap();
    assert_eq!(
        audit.lines().count(),
        1,
        "one audit line for the refused promotion: {audit}"
    );
    assert!(audit.contains("\"promotion_refused\""), "{audit}");
    assert_eq!(
        waiting, before,
        "a pack waiting for approval publishes nothing"
    );

    // An owner and an operator publish to both registries.
    for (caller, name) in [(&owner, "owner-note"), (&operator, "operator-note")] {
        let dir = source(name);
        for (what, body, registry) in [
            ("internal", internal(&dir), &org_registry),
            ("outward", outward(&dir), &market),
        ] {
            let (status, answer) = fx
                .send(
                    &mut log,
                    Method::POST,
                    "/extensions/publish",
                    caller,
                    Some(body),
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{name} {what}: {answer}");
            let artifact = PathBuf::from(answer["artifactDir"].as_str().unwrap_or_default());
            assert!(
                artifact.starts_with(registry) && artifact.join("extension.toml").is_file(),
                "{name} {what} is written into {}: {answer}",
                registry.display()
            );
        }
    }
    fx.harness.shutdown();
}
