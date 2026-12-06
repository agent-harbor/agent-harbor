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
//! the second policy.
//!
//! No mocks: a real server ([`RestHarness`], multi-tenant mode, its migrated
//! SQLite), real signed artifacts in a real registry, signed tenant JWTs, and
//! the core's real `decide` over the real broker for the grant observed.

#[path = "support/test_log.rs"]
mod test_log;

use std::path::PathBuf;
use std::sync::Arc;

use ah_extensions::capability::{CapabilityAccess, CapabilitySubject, PartType};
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
