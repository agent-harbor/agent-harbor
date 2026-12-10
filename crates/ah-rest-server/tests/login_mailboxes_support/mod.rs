// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared fixtures of the login-mailbox integration tests
//! (`login_mailboxes_api.rs`, `login_mailboxes_driver.rs`; Inbound Email
//! M3B): a real server over a real database with inbound mailboxes
//! configured, an HTTP client of `/api/v1/login-mailboxes`, signed forwarded
//! login mail, and raw reads of the login tables.
//!
//! Every server is the production wiring — `DefaultServerDependencies`,
//! `Server::with_state`, the production router, tenant middleware, handlers,
//! login mailboxes and audit log — over a SQLite file or the shared
//! PostgreSQL of `scripts/with-ephemeral-postgres.sh`. The one fake is DNS,
//! for the reason `inbound_email_support` gives: the inbound message API's
//! sender verifier gets `FixtureDns`, which publishes the fixture DKIM key for
//! the test's sender domains. Every fixture value (accounts, keys, links,
//! codes) is invented.

// Each test binary uses its own subset of these helpers.
#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use ah_bot_manager::InboundMailAuthenticator;
use ah_config_types::inbound_email::{InboundEmailConfig, LoginSenderProfileConfig};
use ah_local_db::{
    AuditEventFilter, AuditEventRecord, AuditEventStore, AuditEventType, Database, DatabaseBackend,
    TenantContext,
};
use ah_rest_server::config::{DeploymentMode, ServerConfig};
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::inbound_email::audit::INBOUND_EMAIL_DISPATCH_EVENT;
use ah_rest_server::inbound_email::login_audit::{
    EMAIL_LOGIN_LINK_CONSUMED_EVENT, INBOUND_LOGIN_MAILBOX_EVENT,
};
use ah_rest_server::inbound_email::nonce::DbInboundNonceStore;
use ah_rest_server::inbound_email::{InboundEmailApi, InboundEmailSettings};
use reqwest::{Method, StatusCode};
use serde_json::Value;
use sqlx::Row;

use crate::inbound_email_support::{
    DKIM_SELECTOR, Delivery, Endpoint, FixtureDns, MAIL_DOMAIN, dkim_key_record, dkim_sign,
    keyring, serve_state, unsigned_message,
};

/// The Claude login sender (the built-in `claude` profile).
pub const CLAUDE_SENDER: &str = "mail.anthropic.com";
/// A built-in login sender with no sampled link shape (the `cursor`
/// profile): a provider-neutral mail may carry any link from it, where
/// `mail.anthropic.com` yields only Claude's `/magic-link`.
pub const NEUTRAL_SENDER: &str = "cursor.sh";
/// The sender of a deployment-defined `acceptance` profile.
pub const ACCEPTANCE_SENDER: &str = "acceptance.example.org";
/// Gmail's forwarding-confirmation sender (the built-in
/// `google-forwarding-confirmation` profile).
pub const GOOGLE_SENDER: &str = "google.com";
/// Yahoo's (provisional) forwarding-verification sender domain (the
/// `yahoo-forwarding-confirmation` profile, M23 part B).
pub const YAHOO_SENDER: &str = "yahoo.com";
/// Proton's (provisional) forwarding-invitation sender domain (the
/// `proton-forwarding-confirmation` profile, M23 part C).
pub const PROTON_SENDER: &str = "proton.me";
/// The sender domain of the custom web-mail's forwarding confirmation (the
/// Tier-2 mock, M23 part T2A).
pub const CUSTOM_CONFIRMATION_SENDER: &str = "custommail.example.test";
/// A sender on no login profile (the Tier-2 negative check mail).
pub const CHECK_SENDER: &str = "checks.example.net";
/// The subject of the fixture login mail.
pub const LOGIN_SUBJECT: &str = "Your fixture sign-in link";
/// The deployment's login mail key, shared by the replicas.
pub const LOGIN_MAIL_KEY_HEX: &str =
    "3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c";

/// A fresh invented one-time login link.
pub fn fresh_link() -> String {
    format!(
        "https://claude.example.test/magic-link#{}",
        uuid::Uuid::new_v4().simple()
    )
}

/// A login mail from `sender` signed by `sender`, whose body carries `link`.
pub fn login_mail(sender: &str, link: &str) -> String {
    dkim_sign(
        &unsigned_message(
            &format!("no-reply@{sender}"),
            LOGIN_SUBJECT,
            &format!("Click {link} to sign in."),
        ),
        sender,
    )
}

/// A login mail from `sender` whose body carries a one-time code.
pub fn code_mail(sender: &str, code: &str) -> String {
    dkim_sign(
        &unsigned_message(
            &format!("no-reply@{sender}"),
            LOGIN_SUBJECT,
            &format!("Your fixture verification code is {code}."),
        ),
        sender,
    )
}

/// Where the replicas' shared database lives. Keeps a SQLite file's
/// directory alive for the test's duration.
pub struct SharedDatabase {
    pub database_path: String,
    pub backend: DatabaseBackend,
    _dir: Option<tempfile::TempDir>,
}

impl SharedDatabase {
    /// A fresh SQLite file.
    pub fn sqlite() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let database_path = dir.path().join("login-mailboxes.sqlite").display().to_string();
        Self {
            database_path,
            backend: DatabaseBackend::Sqlite,
            _dir: Some(dir),
        }
    }

    /// The ephemeral PostgreSQL of the test recipes (`DATABASE_URL`,
    /// mandatory: its absence fails the test rather than passing half of it).
    pub fn postgres() -> Self {
        let url = std::env::var("DATABASE_URL").expect(
            "DATABASE_URL must name the ephemeral PostgreSQL the test recipes provide; \
             refusing a vacuous pass",
        );
        assert!(
            url.starts_with("postgres"),
            "DATABASE_URL must be PostgreSQL, got {url}"
        );
        Self {
            database_path: url,
            backend: DatabaseBackend::Postgres,
            _dir: None,
        }
    }
}

/// How a test server is configured.
#[derive(Clone)]
pub struct ServerSetup {
    pub database_path: String,
    /// `[inbound-email]` configured (a mail domain), or not at all.
    pub inbound: bool,
    pub profiles: Vec<LoginSenderProfileConfig>,
    pub max_per_user: Option<u64>,
    pub deployment_mode: DeploymentMode,
    /// Per-user API keys: key -> user id (single-user servers).
    pub api_keys: HashMap<String, String>,
    pub jwt_secret: Option<String>,
}

impl ServerSetup {
    /// A single-user server with per-user API keys and inbound mailboxes on
    /// `MAIL_DOMAIN`.
    pub fn single_user(database_path: &str, api_keys: &[(&str, &str)]) -> Self {
        Self {
            database_path: database_path.to_string(),
            inbound: true,
            profiles: Vec::new(),
            max_per_user: None,
            deployment_mode: DeploymentMode::SingleUser,
            api_keys: api_keys
                .iter()
                .map(|(key, user)| (key.to_string(), user.to_string()))
                .collect(),
            jwt_secret: None,
        }
    }

    /// The server's configuration.
    pub fn config(&self) -> ServerConfig {
        let inbound_email = if self.inbound {
            InboundEmailConfig {
                mail_domain: Some(MAIL_DOMAIN.to_string()),
                login_sender_profiles: (!self.profiles.is_empty()).then(|| self.profiles.clone()),
                max_login_mailboxes_per_user: self.max_per_user,
                ..InboundEmailConfig::default()
            }
        } else {
            InboundEmailConfig::default()
        };
        ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            database_path: self.database_path.clone(),
            deployment_mode: self.deployment_mode,
            api_keys: (!self.api_keys.is_empty()).then(|| self.api_keys.clone()),
            jwt_secret: self.jwt_secret.clone(),
            inbound_email: Box::new(inbound_email),
            ..ServerConfig::default()
        }
        .with_inbound_login_mail_key(Some(LOGIN_MAIL_KEY_HEX))
        .expect("login mail key")
    }
}

/// One running server.
pub struct Replica {
    pub endpoint: Endpoint,
    pub state: ah_rest_server::state::AppState,
    pub db: Arc<Database>,
    serve: tokio::task::JoinHandle<()>,
}

impl std::ops::Deref for Replica {
    type Target = Endpoint;

    fn deref(&self) -> &Endpoint {
        &self.endpoint
    }
}

impl Drop for Replica {
    fn drop(&mut self) {
        self.serve.abort();
    }
}

impl Replica {
    /// Start a server from `setup`. Only the sender verifier's DNS is
    /// replaced; the settings (profiles, cap, address template) are the ones
    /// the configuration yields.
    pub async fn start(setup: &ServerSetup) -> Self {
        let config = setup.config();
        let dns = Arc::new(FixtureDns::default());
        for sender in [
            CLAUDE_SENDER,
            NEUTRAL_SENDER,
            ACCEPTANCE_SENDER,
            GOOGLE_SENDER,
            YAHOO_SENDER,
            PROTON_SENDER,
            CUSTOM_CONFIRMATION_SENDER,
            CHECK_SENDER,
        ] {
            dns.publish(
                &format!("{DKIM_SELECTOR}._domainkey.{sender}"),
                &dkim_key_record(),
            );
        }
        let mut state = Box::pin(DefaultServerDependencies::new(config.clone()))
            .await
            .expect("server dependencies")
            .into_state();
        let settings = InboundEmailSettings {
            max_message_bytes: 1024 * 1024,
            ..InboundEmailSettings::from_config(&config.inbound_email).expect("settings")
        };
        state.inbound_email = Arc::new(InboundEmailApi::with_queue(
            settings,
            keyring(),
            Arc::new(DbInboundNonceStore::new(Arc::clone(&state.db))),
            InboundMailAuthenticator::new(dns),
            16,
        ));
        let db = Arc::clone(&state.db);
        let (base, serve) = Box::pin(serve_state(config, state.clone())).await;
        Self {
            endpoint: Endpoint::new(base),
            state,
            db,
            serve,
        }
    }

    /// Post `mail` to `recipient` through this server and return the outcome
    /// code of its dispatch record.
    ///
    /// A `503` is the inbound message API's "retry later" (a transient replay
    /// store failure, or the same delivery still being processed;
    /// `specs/Communication-Channels.md` "Retries and replays"), which a
    /// sender adapter answers by retrying the same delivery (same nonce and
    /// digest). This relay does the same, a bounded number of times, so a
    /// store hiccup under parallel test load is not mistaken for a refused
    /// mail. Any other non-`202` answer still fails at once.
    pub async fn deliver(&self, mail: &str, recipient: &str) -> String {
        const RETRIES_ON_503: u32 = 10;
        let mut delivery = Delivery::new(mail.to_string());
        delivery.envelope_to = vec![recipient.to_string()];
        let mut reply = delivery.send(self).await;
        for _ in 0..RETRIES_ON_503 {
            if reply.status != StatusCode::SERVICE_UNAVAILABLE {
                break;
            }
            tracing::warn!(body = %reply.body, "inbound message API answered 503; retrying");
            tokio::time::sleep(Duration::from_millis(500)).await;
            reply = delivery.send(self).await;
        }
        assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.body);
        dispatch_outcome(&self.db, &delivery.nonce).await
    }

    /// A client authenticating with `authorization` (a full header value).
    pub fn client(&self, authorization: Option<String>) -> Api {
        Api {
            base: self.endpoint.base.clone(),
            authorization,
            http: reqwest::Client::new(),
        }
    }

    /// A client with the per-user API key `key`.
    pub fn api_key(&self, key: &str) -> Api {
        self.client(Some(format!("ApiKey {key}")))
    }
}

/// The outcome of the dispatch record of the request with `nonce`.
pub async fn dispatch_outcome(db: &Database, nonce: &str) -> String {
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        let records = AuditEventStore::new(db.pool(), &TenantContext::default())
            .list(&AuditEventFilter {
                event_type: Some(AuditEventType::Other(
                    INBOUND_EMAIL_DISPATCH_EVENT.to_string(),
                )),
                ..AuditEventFilter::default()
            })
            .await
            .expect("list audit events");
        if let Some(record) = records
            .iter()
            .find(|record| record.details.as_ref().is_some_and(|details| details["nonce"] == nonce))
        {
            return record.reason.clone().unwrap_or_default();
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no dispatch record for request {nonce}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// One answer of the login-mailbox routes.
#[derive(Debug)]
pub struct Answer {
    pub status: StatusCode,
    pub cache_control: Option<String>,
    pub text: String,
    pub body: Value,
}

impl Answer {
    /// The problem code (the last segment of the problem `type`).
    pub fn code(&self) -> &str {
        self.body["type"]
            .as_str()
            .and_then(|t| t.rsplit('/').next())
            .unwrap_or_default()
    }

    /// Assert the status and return `self`.
    #[track_caller]
    pub fn expect(self, status: StatusCode) -> Self {
        assert_eq!(
            self.status,
            status,
            "unexpected answer: {}",
            self.safe_text()
        );
        self
    }

    /// The body, when it is a refusal (problem documents are secret-free);
    /// a success body may carry an address or a link and is withheld.
    pub fn safe_text(&self) -> &str {
        if self.status.is_client_error() || self.status.is_server_error() {
            &self.text
        } else {
            "<success body withheld>"
        }
    }

    /// Assert a refusal with `status` and problem `code`.
    #[track_caller]
    pub fn refused(&self, status: StatusCode, code: &str) {
        assert_eq!(
            self.status,
            status,
            "unexpected answer: {}",
            self.safe_text()
        );
        assert_eq!(
            self.code(),
            code,
            "unexpected problem: {}",
            self.safe_text()
        );
    }
}

/// An HTTP client of `/api/v1/login-mailboxes`.
#[derive(Clone)]
pub struct Api {
    pub base: String,
    pub authorization: Option<String>,
    http: reqwest::Client,
}

impl Api {
    /// `method /api/v1/login-mailboxes{path}` with an optional JSON body.
    pub async fn call(&self, method: Method, path: &str, body: Option<Value>) -> Answer {
        let mut request = self.http.request(
            method,
            format!("{}/api/v1/login-mailboxes{path}", self.base),
        );
        if let Some(authorization) = &self.authorization {
            request = request.header("Authorization", authorization);
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.expect("request");
        let status = response.status();
        let cache_control = response
            .headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let text = response.text().await.unwrap_or_default();
        let body = serde_json::from_str(&text).unwrap_or(Value::Null);
        Answer {
            status,
            cache_control,
            text,
            body,
        }
    }

    pub async fn setup(&self, account: &str) -> Answer {
        self.call(
            Method::POST,
            "",
            Some(serde_json::json!({ "account": account })),
        )
        .await
    }

    pub async fn list(&self) -> Answer {
        self.call(Method::GET, "", None).await
    }

    pub async fn get(&self, account: &str) -> Answer {
        self.call(Method::GET, &format!("/{account}"), None).await
    }

    pub async fn rotate(&self, account: &str) -> Answer {
        self.call(Method::POST, &format!("/{account}/rotate"), None).await
    }

    pub async fn revoke(&self, account: &str) -> Answer {
        self.call(Method::DELETE, &format!("/{account}"), None).await
    }

    pub async fn open(&self, account: &str, profile: &str) -> Answer {
        self.call(
            Method::POST,
            &format!("/{account}/pending-logins"),
            Some(serde_json::json!({ "profile": profile })),
        )
        .await
    }

    pub async fn open_with(&self, account: &str, body: Value) -> Answer {
        self.call(
            Method::POST,
            &format!("/{account}/pending-logins"),
            Some(body),
        )
        .await
    }

    pub async fn take(&self, account: &str, nonce: &str) -> Answer {
        self.call(
            Method::POST,
            &format!("/{account}/pending-logins/{nonce}/take"),
            None,
        )
        .await
    }

    pub async fn close(&self, account: &str, nonce: &str) -> Answer {
        self.call(
            Method::DELETE,
            &format!("/{account}/pending-logins/{nonce}"),
            None,
        )
        .await
    }

    /// Set up `account` and return its address.
    pub async fn setup_address(&self, account: &str) -> String {
        let answer = self.setup(account).await.expect(StatusCode::CREATED);
        answer.body["address"].as_str().expect("address").to_string()
    }

    /// Open a pending login and return its nonce.
    pub async fn open_nonce(&self, account: &str, profile: &str) -> String {
        let answer = self.open(account, profile).await.expect(StatusCode::CREATED);
        answer.body["nonce"].as_str().expect("nonce").to_string()
    }
}

/// The token of a login address (`{slug}.login-<token>@domain`).
pub fn token_of(address: &str) -> String {
    let local = address.split('@').next().expect("local part");
    local.rsplit_once("login-").expect("login token").1.to_string()
}

/// A fresh, invented account name.
pub fn fresh_account(prefix: &str) -> String {
    format!(
        "{prefix}-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..12]
    )
}

fn placeholder(db: &Database, index: usize) -> String {
    if db.backend() == DatabaseBackend::Postgres {
        format!("${index}")
    } else {
        "?".to_string()
    }
}

/// The mailbox id of `(org, user, account)`, read straight from the table.
pub async fn mailbox_id(db: &Database, org: &str, user: &str, account: &str) -> Option<String> {
    let sql = format!(
        "SELECT mailbox_id FROM inbound_login_mailbox_owners \
         WHERE org_id = {} AND user_id = {} AND account = {}",
        placeholder(db, 1),
        placeholder(db, 2),
        placeholder(db, 3)
    );
    sqlx::query(&sql)
        .bind(org)
        .bind(user)
        .bind(account)
        .fetch_optional(db.pool())
        .await
        .expect("read the owner row")
        .map(|row| row.try_get::<String, _>("mailbox_id").expect("mailbox_id"))
}

/// Every row of the owner and login tables, as text (for leak checks).
pub async fn dump_login_tables(db: &Database) -> String {
    let mut text = String::new();
    for (table, columns) in [
        (
            "inbound_login_mailbox_owners",
            "mailbox_id, org_id, user_id, account, COALESCE(slug, ''), COALESCE(pending_profile, '')",
        ),
        (
            "inbound_login_addresses",
            "token_sha256, account, COALESCE(slug, '')",
        ),
        (
            "inbound_login_requests",
            "nonce, account, allowed_sender_domains, COALESCE(subject_contains, '')",
        ),
    ] {
        let sql = format!("SELECT {columns} FROM {table}");
        for row in sqlx::query(&sql).fetch_all(db.pool()).await.expect("dump") {
            for index in 0..row.len() {
                let value: String = row.try_get(index).unwrap_or_default();
                text.push_str(&value);
                text.push(' ');
            }
            text.push('\n');
        }
    }
    text
}

/// The token hashes registered for `mailbox_id`.
pub async fn registered_hashes(db: &Database, mailbox_id: &str) -> Vec<String> {
    let sql = format!(
        "SELECT token_sha256 FROM inbound_login_addresses WHERE account = {}",
        placeholder(db, 1)
    );
    sqlx::query(&sql)
        .bind(mailbox_id)
        .fetch_all(db.pool())
        .await
        .expect("read addresses")
        .iter()
        .map(|row| row.try_get::<String, _>("token_sha256").expect("hash"))
        .collect()
}

/// The pending logins of `mailbox_id`: `(nonce, held)`.
pub async fn pending_rows(db: &Database, mailbox_id: &str) -> Vec<(String, bool)> {
    let sql = format!(
        "SELECT nonce, sealed_mail FROM inbound_login_requests WHERE account = {}",
        placeholder(db, 1)
    );
    sqlx::query(&sql)
        .bind(mailbox_id)
        .fetch_all(db.pool())
        .await
        .expect("read logins")
        .iter()
        .map(|row| {
            (
                row.try_get::<String, _>("nonce").expect("nonce"),
                row.try_get::<Option<String>, _>("sealed_mail").expect("sealed").is_some(),
            )
        })
        .collect()
}

/// The login-mailbox and consumed-link audit rows of `tenant`, oldest first.
pub async fn login_audit_rows(db: &Database, tenant: &TenantContext) -> Vec<AuditEventRecord> {
    let mut rows = Vec::new();
    for event in [INBOUND_LOGIN_MAILBOX_EVENT, EMAIL_LOGIN_LINK_CONSUMED_EVENT] {
        rows.extend(
            AuditEventStore::new(db.pool(), tenant)
                .list(&AuditEventFilter {
                    event_type: Some(AuditEventType::Other(event.to_string())),
                    ..AuditEventFilter::default()
                })
                .await
                .expect("list audit events"),
        );
    }
    rows.sort_by_key(|row| row.id.0);
    rows
}

/// `(event_type, operation, outcome)` of an audit row.
pub fn audit_key(row: &AuditEventRecord) -> (String, String, String) {
    // Both enums serialize a free-form value as `{"other": "<name>"}`.
    fn name(value: serde_json::Result<Value>) -> String {
        match value.unwrap_or(Value::Null) {
            Value::String(name) => name,
            Value::Object(map) => {
                map.get("other").and_then(Value::as_str).unwrap_or_default().to_string()
            }
            other => other.to_string(),
        }
    }
    (
        name(serde_json::to_value(&row.event_type)),
        name(serde_json::to_value(&row.operation)),
        row.reason.clone().unwrap_or_default(),
    )
}

/// The whole text of an audit row.
pub fn audit_text(row: &AuditEventRecord) -> String {
    format!(
        "{} {} {} {:?} {:?}",
        row.path,
        row.reason.as_deref().unwrap_or_default(),
        row.details.as_ref().map(Value::to_string).unwrap_or_default(),
        row.event_type,
        row.operation
    )
}

/// Assert that none of `secrets` appears in `text` (case-insensitive).
#[track_caller]
pub fn assert_secret_free(what: &str, text: &str, secrets: &[&str]) {
    let lowered = text.to_ascii_lowercase();
    for secret in secrets {
        assert!(
            !lowered.contains(&secret.to_ascii_lowercase()),
            "{what} leaks a secret (one of {} fixture values)",
            secrets.len()
        );
    }
}
