// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Department SaaS Connectors **M7c** deliverable 4: the session's egress
//! broker (`llm_api_proxy::connector_broker`) serving a binding loaded from a
//! real vault by `broker_bridge::load_connector_bindings`, keyed on the vault
//! service the connector manifest declares (operator decision H), refreshing
//! an expired OAuth access token and re-sealing the rotated grant into that
//! vault.
//!
//! The test lives in `ah-cli` because the launch's composition does: the
//! broker runs inside the `ah agent start` process (operator decision F,
//! option F3), and `ah credentials add`'s sealing is the CLI's. The loader
//! itself is `ah_credentials::connector_binding` since M8 slice E1, reached
//! here through `broker_bridge`'s re-exports, the paths the launch uses.
//!
//! Real: the vault (a temporary one, created with a passphrase and written by
//! `ah credentials import`'s own sealing function), the built-in
//! `xero-accounting` manifest (its session `xero-oauth` sign-in; until
//! operator option 4 of 2026-11-21 this was QuickBooks' `qbo-oauth`, which no
//! longer exists: the QuickBooks session holds no credential), the binding
//! loader, the broker with its
//! per-session CA, its destination lock and its relay-owner thread, the
//! OAuth refresh client and the re-seal.
//!
//! # What is a stand-in, and why
//!
//! - **The OAuth issuer** is a loopback `wiremock` server. A real issuer needs
//!   a registered OAuth application and a live grant (a human step); what is
//!   under test is what the broker sends it and what it does with the answer,
//!   and the mock records exactly that. A debug build accepts a loopback
//!   `http` token endpoint for this purpose (§ Destination lock rule 5); a
//!   release build never does.
//! - **The SaaS API** (`api.xero.com`) is a loopback TLS server
//!   that records every request it decodes and answers a fixed `200`, with a
//!   certificate from a per-test root the broker is told to trust instead of
//!   the platform store (`BrokerUpstream::with_roots_pem`), and its address
//!   given by `BrokerUpstream::route` because the broker dials port 443 only.
//!   A real account would put a real credential on the network; the recording
//!   server is the oracle for what the broker released.
//! - **The client** is `reqwest` with the broker as its HTTPS proxy and the
//!   per-session CA as its only root, given only the placeholder, as a
//!   connector's process is given them (`HTTPS_PROXY` is not used because tests
//!   in one process share their environment).

#![cfg(unix)]

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use ah_cli::credentials::service_credentials::broker_bridge::{
    ConnectorBindingKind, ConnectorBindingSpec, approved_call_binding_specs,
    connector_binding_specs, executor_binding_specs, load_approved_call_relay,
    load_connector_bindings, load_connector_relay,
};
use ah_cli::credentials::service_credentials::{ServiceCredentialInput, add_service_credential};
use ah_credentials::CredentialsConfig;
use ah_extensions::builtin::BuiltinCatalog;
use ah_extensions::schema::ExtensionManifest;
use ah_vault::{ServiceCredentialKind, Vault};
use llm_api_proxy::connector_broker::{
    BrokerUpstream, ConnectorBrokerConfig, ConnectorEgressBroker, ProxySecret,
};
use llm_api_proxy::mitm::{GeneratedCa, generate_ca, issue_server_certificate};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::crypto::aws_lc_rs;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const PASSPHRASE: &str = "m7c-broker-vault-passphrase";
const CONNECTOR: &str = "xero-accounting";
/// The service `xero-accounting` declares for `xero-oauth`.
const SERVICE: &str = "xero";
const CREDENTIAL: &str = "xero-oauth";
const API_HOST: &str = "api.xero.com";
/// The scopes the packaged `xero-oauth` requests.
const SCOPES: [&str; 4] = [
    "accounting.transactions.read",
    "accounting.reports.read",
    "accounting.contacts.read",
    "accounting.settings.read",
];
const ACCESS_1: &str = "M7C-ACCESS-TOKEN-1-EXPIRED";
const REFRESH_1: &str = "M7C-REFRESH-TOKEN-1";
const ACCESS_2: &str = "M7C-ACCESS-TOKEN-2-FRESH";
const REFRESH_2: &str = "M7C-REFRESH-TOKEN-2-ROTATED";
/// Sealed as `xero-oauth` under the Extension's name, which is not the service
/// the manifest declares: a loader keyed on the Extension's name would bind it.
const DECOY: &str = "M7C-DECOY-SECRET-UNDER-THE-EXTENSION-NAME";
const EVERY_TOKEN: [&str; 5] = [ACCESS_1, REFRESH_1, ACCESS_2, REFRESH_2, DECOY];

fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_secs()
}

fn credentials_config(dir: &std::path::Path) -> CredentialsConfig {
    CredentialsConfig {
        storage_path: Some(dir.to_path_buf()),
        ..CredentialsConfig::default()
    }
}

fn unlocked_vault(dir: &std::path::Path) -> Vault {
    let mut vault = Vault::open(dir);
    vault.unlock(PASSPHRASE).expect("unlock the vault");
    vault
}

fn sealed_payload(dir: &std::path::Path) -> Value {
    let bytes = unlocked_vault(dir).open_service_credential(CREDENTIAL, SERVICE).expect("open");
    serde_json::from_slice(&bytes).expect("a service credential payload")
}

fn builtin(name: &str) -> ExtensionManifest {
    BuiltinCatalog::discover(&ah_lib_loader::AhLib::embedded())
        .get(name)
        .unwrap_or_else(|| panic!("the built-in {name}"))
        .manifest
        .clone()
}

/// One request the API mock decoded.
#[derive(Clone, Debug)]
struct Recorded {
    target: String,
    authorization: Option<String>,
}

/// A loopback HTTPS server for `host`, its leaf signed by `root`, recording
/// every request and answering `200 {"ok":true}`.
struct MockApi {
    addr: SocketAddr,
    requests: Arc<Mutex<Vec<Recorded>>>,
}

impl MockApi {
    async fn start(host: &str, root: &GeneratedCa) -> Self {
        let leaf = issue_server_certificate(&root.cert_pem, &root.key_pem, &[host.to_string()])
            .expect("issue the mock's certificate");
        let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .expect("protocol versions")
            .with_no_client_auth()
            .with_single_cert(
                vec![
                    CertificateDer::from(leaf.cert_der),
                    CertificateDer::from(root.cert_der.clone()),
                ],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf.key_der)),
            )
            .expect("mock TLS config");
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind the mock API");
        let addr = listener.local_addr().expect("mock address");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorder = Arc::clone(&requests);
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let acceptor = acceptor.clone();
                let recorder = Arc::clone(&recorder);
                tokio::spawn(async move {
                    let Ok(mut tls) = acceptor.accept(stream).await else {
                        return;
                    };
                    let Some(request) = read_head(&mut tls).await else {
                        return;
                    };
                    recorder.lock().unwrap().push(request);
                    let body = "{\"ok\":true}";
                    let response = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: \
                         {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = tls.write_all(response.as_bytes()).await;
                    let _ = tls.shutdown().await;
                });
            }
        });
        Self { addr, requests }
    }

    fn requests(&self) -> Vec<Recorded> {
        self.requests.lock().unwrap().clone()
    }
}

/// Read one request head (the broker sends these `GET`s with no body).
async fn read_head<S: tokio::io::AsyncRead + Unpin>(stream: &mut S) -> Option<Recorded> {
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 4096];
    let end = loop {
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(pos) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
    };
    let head = String::from_utf8_lossy(&buffer[..end]).to_string();
    let mut lines = head.split("\r\n");
    let target = lines.next()?.split_whitespace().nth(1)?.to_string();
    let authorization = lines
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.trim().eq_ignore_ascii_case("authorization"))
        .map(|(_, value)| value.trim().to_string());
    Some(Recorded {
        target,
        authorization,
    })
}

/// Everything a response hands the client, as text, to search for tokens.
async fn returned_to_client(response: reqwest::Response) -> (u16, String) {
    let status = response.status().as_u16();
    let headers: String = response
        .headers()
        .iter()
        .map(|(name, value)| format!("{name}: {}\n", String::from_utf8_lossy(value.as_bytes())))
        .collect();
    let body = response.text().await.expect("the response body");
    (status, format!("{headers}\n{body}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_broker_refreshes_an_expired_oauth_token_and_reseals_it() {
    let vault_dir = tempfile::TempDir::new().expect("vault dir");
    Vault::open(vault_dir.path()).create(PASSPHRASE).expect("create the vault");
    let config = credentials_config(vault_dir.path());

    // The issuer: exactly one refresh, presenting the sealed refresh token,
    // answered with a new access token and a rotated refresh token.
    let issuer = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .and(body_string_contains("grant_type=refresh_token"))
        .and(body_string_contains(format!("refresh_token={REFRESH_1}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": ACCESS_2,
            "refresh_token": REFRESH_2,
            "expires_in": 3600,
            "token_type": "bearer",
        })))
        .expect(1)
        .mount(&issuer)
        .await;

    // Seal a bundle whose access token expired ten minutes ago, as
    // `ah credentials import --service xero --credential xero-oauth` does.
    let expired_at = now_unix() - 600;
    let bundle = json!({
        "schema": "ah.service_credential.oauth.v1",
        "access_token": ACCESS_1,
        "refresh_token": REFRESH_1,
        "expires_at": expired_at,
        "allowed_egress_hosts": [API_HOST],
        "token_url": format!("{}/token", issuer.uri()),
        "client_id": "m7c-client-id",
        "client_secret": null,
        "client_auth": "body",
        "scopes": SCOPES,
    });
    let input = ServiceCredentialInput::new(
        CREDENTIAL.into(),
        SERVICE.into(),
        ServiceCredentialKind::OauthSubscription,
        bundle.to_string(),
    );
    add_service_credential(&config, input, Some(PASSPHRASE.into()), true, "imported")
        .expect("seal the OAuth bundle");
    let mut decoy = ServiceCredentialInput::new(
        CREDENTIAL.into(),
        CONNECTOR.into(),
        ServiceCredentialKind::ApiKey,
        DECOY.into(),
    );
    decoy.allowed_egress_hosts = vec![API_HOST.into()];
    add_service_credential(&config, decoy, Some(PASSPHRASE.into()), true, "added")
        .expect("seal the decoy");

    // The binding is the manifest's declared service, not the Extension name.
    let manifest = builtin(CONNECTOR);
    let policy = manifest.connector_policy.as_ref().expect("a connector");
    assert_eq!(
        connector_binding_specs([&manifest]).expect("specs"),
        vec![ConnectorBindingSpec {
            connector: CONNECTOR.into(),
            service: SERVICE.into(),
            credential: CREDENTIAL.into(),
            manifest_hosts: Some(policy.allowed_egress_hosts.clone()),
            kind: ConnectorBindingKind::SessionCredential,
        }]
    );
    let (relay, tokens) = load_connector_bindings(unlocked_vault(vault_dir.path()), [&manifest])
        .expect("bind the connector's credential from the vault");
    let placeholder = relay.placeholder(SERVICE, CREDENTIAL).expect("the binding's placeholder");
    assert_eq!(placeholder, format!("ah_broker_ref:{SERVICE}:{CREDENTIAL}"));

    // The broker, in front of the API mock.
    let test_root = generate_ca("M7c vault test root").expect("test root");
    let session_ca = generate_ca("M7c vault per-session CA").expect("session CA");
    let api = MockApi::start(API_HOST, &test_root).await;
    let broker = ConnectorEgressBroker::bind(
        ConnectorBrokerConfig {
            listen_addr: "127.0.0.1:0".parse().unwrap(),
            session_ca: session_ca.clone(),
            upstream: BrokerUpstream::with_roots_pem(test_root.cert_pem.clone())
                .route(API_HOST, api.addr),
            proxy_secret: ProxySecret::generate(),
        },
        relay,
        tokens,
    )
    .await
    .expect("bind the broker");
    let proxy = broker.proxy_url().expect("proxy url");
    let counters = broker.relay();
    let serving = tokio::spawn(broker.run());
    let client = reqwest::Client::builder()
        .use_rustls_tls()
        .tls_built_in_root_certs(false)
        .add_root_certificate(
            reqwest::Certificate::from_pem(session_ca.cert_pem.as_bytes()).expect("session CA"),
        )
        .proxy(reqwest::Proxy::https(proxy.as_str()).expect("proxy"))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client");
    let call = |target: &'static str| {
        client
            .get(format!("https://{API_HOST}{target}"))
            .header("authorization", format!("Bearer {placeholder}"))
            .send()
    };

    // 1. The first request finds the access token expired: one refresh, and
    //    the API receives the new access token.
    let first = returned_to_client(call("/api.xro/2.0/Invoices").await.expect("first call")).await;
    assert_eq!(first.0, 200, "{}", first.1);
    let received = api.requests();
    assert_eq!(received.len(), 1, "the API saw one request");
    assert_eq!(received[0].target, "/api.xro/2.0/Invoices");
    assert_eq!(
        received[0].authorization.as_deref(),
        Some(format!("Bearer {ACCESS_2}").as_str()),
        "the API received the refreshed access token, not the expired one, the decoy or the \
         placeholder"
    );
    let refreshes = issuer.received_requests().await.expect("issuer log");
    assert_eq!(refreshes.len(), 1, "exactly one refresh call");
    let form = String::from_utf8_lossy(&refreshes[0].body).to_string();
    assert!(
        form.contains(&format!("refresh_token={REFRESH_1}")),
        "{form}"
    );

    // 2. The rotated grant was re-sealed into the vault before the request
    //    was released; the rest of the bundle is unchanged.
    let resealed = sealed_payload(vault_dir.path());
    assert_eq!(resealed["secret"], ACCESS_2);
    assert_eq!(resealed["oauth"]["refresh_token"], REFRESH_2);
    assert!(resealed["oauth"]["expires_at"].as_u64().expect("expires_at") > now_unix() + 3000);
    assert_eq!(resealed["oauth"]["scopes"], json!(SCOPES));
    assert_eq!(resealed["oauth"]["allowed_egress_hosts"], json!([API_HOST]));

    // 3. A second request uses the refreshed token held by the relay owner:
    //    no second refresh, so the rotated refresh token is not spent again.
    let second =
        returned_to_client(call("/api.xro/2.0/Organisation").await.expect("second call")).await;
    assert_eq!(second.0, 200, "{}", second.1);
    let received = api.requests();
    assert_eq!(received.len(), 2);
    assert_eq!(
        received[1].authorization.as_deref(),
        Some(format!("Bearer {ACCESS_2}").as_str())
    );
    assert_eq!(
        issuer.received_requests().await.expect("issuer log").len(),
        1
    );
    let counts = counters.counts().await.expect("relay counts");
    assert_eq!((counts.refreshes, counts.lends), (1, 2));

    // 4. Neither token, old or new, nor the decoy, is in anything returned to
    //    the client.
    for returned in [&first.1, &second.1] {
        for token in EVERY_TOKEN {
            assert!(
                !returned.contains(token),
                "{token} reached the client: {returned}"
            );
        }
    }
    serving.abort();
}

/// Department SaaS Connectors M8 slice E1: an executor credential binds only
/// in an approved call's table, and a session credential only in a session's.
///
/// Real: the vault, `ah credentials add`'s sealing, the packaged
/// `quickbooks-accounting` (no session credential; its `qbo-write-oauth` is an
/// executor credential) and `xero-accounting` (its session `xero-oauth`)
/// manifests, the approved-call planner and the binding load. The write key is
/// sealed as a static key with its host so the static path binds it; what is
/// under test is which table accepts which kind, not the OAuth refresh (the
/// test above).
#[test]
fn an_executor_credential_binds_only_in_an_approved_calls_table() {
    const QBO: &str = "quickbooks-accounting";
    const QBO_SERVICE: &str = "quickbooks";
    const QBO_WRITE: &str = "qbo-write-oauth";
    const QBO_HOST: &str = "quickbooks.api.intuit.com";
    let vault_dir = tempfile::TempDir::new().expect("vault dir");
    Vault::open(vault_dir.path()).create(PASSPHRASE).expect("create the vault");
    let config = credentials_config(vault_dir.path());
    let sealed = [
        (QBO_SERVICE, QBO_WRITE, QBO_HOST),
        (SERVICE, CREDENTIAL, API_HOST),
    ];
    for (service, credential, host) in sealed {
        let mut input = ServiceCredentialInput::new(
            credential.into(),
            service.into(),
            ServiceCredentialKind::ApiKey,
            format!("E1-{credential}-KEY"),
        );
        input.allowed_egress_hosts = vec![host.into()];
        add_service_credential(&config, input, Some(PASSPHRASE.into()), true, "added")
            .expect("seal the key");
    }

    // QuickBooks gives the session nothing to bind, and its approved call the
    // executor credential, marked as such, by the manifest and by the plan.
    let qbo = builtin(QBO);
    assert_eq!(
        connector_binding_specs([&qbo]).expect("session specs"),
        vec![]
    );
    let executor = executor_binding_specs([&qbo]).expect("executor specs");
    assert_eq!(
        executor,
        vec![ConnectorBindingSpec {
            connector: QBO.into(),
            service: QBO_SERVICE.into(),
            credential: QBO_WRITE.into(),
            manifest_hosts: Some(vec![QBO_HOST.into()]),
            kind: ConnectorBindingKind::ExecutorCredential,
        }]
    );
    let plan = ah_extensions::approved_call::plan_approved_call(
        QBO,
        "prop_01JD3Z5Q8R9T0V1W2X3Y4Z5A6B",
        &qbo,
        true,
        ah_extensions::approved_call::ApprovedCallSandbox::default(),
        ah_extensions::approved_call::ApprovedCallSession::unregistered_on_trusted_server(),
    )
    .expect("plan the approved call");
    assert_eq!(approved_call_binding_specs(&plan), executor);

    // The session's load refuses the executor credential, naming it, before it
    // binds anything; the approved call's load binds it.
    let refusal = match load_connector_relay(unlocked_vault(vault_dir.path()), &executor) {
        Ok(_) => panic!("a session's table bound an executor credential"),
        Err(error) => format!("{error:#}"),
    };
    assert!(
        refusal.contains(QBO_WRITE) && refusal.contains("[[executor_credentials]]"),
        "{refusal}"
    );
    let (relay, _tokens) = load_approved_call_relay(unlocked_vault(vault_dir.path()), &executor)
        .expect("an approved call binds its executor credential");
    assert_eq!(
        relay.placeholder(QBO_SERVICE, QBO_WRITE).as_deref(),
        Some("ah_broker_ref:quickbooks:qbo-write-oauth")
    );

    // A session credential binds in a session's table, as before, and an
    // approved call's table refuses it.
    let session = connector_binding_specs([&builtin(CONNECTOR)]).expect("session specs");
    assert_eq!(session.len(), 1);
    assert_eq!(session[0].kind, ConnectorBindingKind::SessionCredential);
    let (relay, _tokens) = load_connector_relay(unlocked_vault(vault_dir.path()), &session)
        .expect("a session binds its own credential");
    assert!(relay.placeholder(SERVICE, CREDENTIAL).is_some());
    let refusal = match load_approved_call_relay(unlocked_vault(vault_dir.path()), &session) {
        Ok(_) => panic!("an approved call's table bound a session credential"),
        Err(error) => format!("{error:#}"),
    };
    assert!(
        refusal.contains(CREDENTIAL) && refusal.contains("[[credentials]]"),
        "{refusal}"
    );
}
