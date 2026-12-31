// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Department SaaS Connectors **M7e**: an approved call against a stdio
//! connector, run by the server's own `ah` in a fresh sandbox with the
//! connector's executor (write) credential brokered
//! (`specs/Department-SaaS-Connectors.md` § "Approval Proposals", "The stdio
//! executor"; § "Extension Manifest Schema", "The executor's write
//! credential"; operator decision I and the write-scopes decision of
//! 2026-11-19).
//!
//! What is real: the REST handlers over a real (in-memory) database, the
//! server's Extension store and the session's workspace on disk, the proposal
//! store and the approver credential, the `ah` binary this crate builds
//! (`AH_BIN`, the seam that names the `ah` a server runs) running
//! `ah extensions connector-call` with the real Linux sandbox, a real vault
//! under the test's `AH_HOME` holding both of the connector's credentials, and
//! the real egress broker, for the approved call and for the session.
//!
//! What is a stand-in, and why:
//!
//! - **The connector's stdio server is a Python script** that, on the call,
//!   records its own environment and what it can see of the host (the
//!   sandbox's evidence), and calls the mock SaaS API through `HTTPS_PROXY`
//!   with the credential it holds, as a real connector's HTTP client does.
//!   The call's sandbox lets it write in the call's run directory only, which
//!   is removed after the call: [`RecordCollector`] takes the records out
//!   while the connector waits.
//!   The claims are what runs, where, and with which credential, not a
//!   provider's API surface (M4-M6's).
//! - **The SaaS API is a loopback TLS server** (`common/connector_saas.rs`)
//!   recording every request: which secret reaches the provider can only be
//!   read off a receiver. The broker trusts its test root only through
//!   `AH_CONNECTOR_BROKER_TEST_UPSTREAM_*`, which only the `ah` that
//!   `cargo test` builds honours.
//! - **The session's side of the comparison is the session's broker itself**
//!   (`start_session_connector_broker`, what `ah agent start` runs), driven by
//!   a Python client given only the proxy, the CA and a placeholder; a whole
//!   brokered session launch is `connector_broker_launch.rs`'s, which also
//!   shows the executor credential never reaches the session.
//!
//! M8 slice E2a adds the session connector record (platform
//! `Third-Party-Web-Integration.md` § "Department SaaS connector hosts through
//! the out-of-uid broker", rules 5 and 9, decisions 21 and 22): a record
//! registered with a registration token the server minted for the session, as
//! the session's launcher registers it (M8 slice E2b), the real insert-only
//! store, and the server's
//! grant marker set in this process's environment as an executor sets it for
//! a server under a third-party grant. No new stand-in: the refused calls
//! are shown not to start the connector's server or reach the mock SaaS API.
//!
//! Requires what every sandboxed test requires: unprivileged user namespaces,
//! slirp4netns, nftables in the sandbox and a delegated cgroup.

#![cfg(target_os = "linux")]
#![allow(clippy::disallowed_methods)]

#[path = "common/connector_saas.rs"]
mod connector_saas;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use ah_cli::credentials::service_credentials::{ServiceCredentialInput, add_service_credential};
use ah_credentials::CredentialsConfig;
use ah_extensions::approved_call::{
    SessionConnectorRecord, SessionTrustClassId, THIRD_PARTY_CALL_NOT_SENT,
    UNREGISTERED_SESSION_NOT_SENT,
};
use ah_extensions::connector_binding::{ConnectorBindingKind, ConnectorBindingSpec};
use ah_rest_api_contract::{CreateProposalRequest, DecideProposalRequest, Proposal};
use ah_rest_server::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::handlers::proposals::{
    APPROVER_HEADER, approve_proposal, create_proposal, read_approver_token,
};
use ah_rest_server::middleware::tenant::RequestPrincipal;
use ah_rest_server::session_connector_record::{
    Registration, mint_registration_token, register_with_token, session_connector_record,
};
use ah_rest_server::state::AppState;
use ah_vault::{ServiceCredentialKind, Vault};
use axum::extract::{Path as AxumPath, State};
use axum::http::HeaderMap;
use axum::{Extension, Json};
use connector_saas::{MockSaas, leaks, python3, write_script};
use llm_api_proxy::mitm::generate_ca;
use serde_json::{Value, json};

const PASSPHRASE: &str = "m7e-e2e-vault-passphrase";
const CONNECTOR: &str = "m7e-ledger";
const LEDGER_HOST: &str = "api.ledger.test";
const SESSION: &str = "m7e-session";
/// The session's (read-scoped) key and the executor's (write-scoped) key,
/// with characters URL encoding changes.
const READ_KEY: &str = "sk_live_M7E+READ/session-only=1";
const WRITE_KEY: &str = "sk_live_M7E+WRITE/executor-only=2";
const READ_PLACEHOLDER: &str = "ah_broker_ref:ledger:ledger-read-key";
const WRITE_PLACEHOLDER: &str = "ah_broker_ref:ledger:ledger-write-key";

/// The connector, with its session credential and its executor credential in
/// the same variable. `{python}` and `{script}` are the stdio command, a script
/// in an argument, since a sandbox need not show a file of the fixture. `{out}`
/// is where its records are kept, `{token}` the approver token path and `{pid}`
/// this process's host pid (both probed from inside the sandbox).
const MANIFEST: &str = r#"name = "m7e-ledger"
version = "1.0.0"
description = "M7e end-to-end connector"
categories = ["saas-connector"]

[[mcp_servers]]
name = "ledger"
type = "stdio"
command = "{python}"
args = ["-c", {script}]
env = { M7E_OUT = "{out}", M7E_TOKEN = "{token}", M7E_HOST_PID = "{pid}" }

[[credentials]]
name = "ledger-read-key"
service = "ledger"
kind = "api_key"
scopes = ["refunds:read"]
inject_as = { env = "LEDGER_API_KEY" }

[[executor_credentials]]
name = "ledger-write-key"
service = "ledger"
kind = "api_key"
scopes = ["refunds:write"]
inject_as = { env = "LEDGER_API_KEY" }

[connector_policy]
department = "finance"
allowed_egress_hosts = ["api.ledger.test"]
read_only_tools = [{ tool = "ledger.balance.get", capability = "ledger.read" }]
write_gated_tools = [
  { tool = "ledger.refunds.create", capability = "payments.refund", amount_field = "$.amount_usd", artifact_dir = "departments/finance/outbox/refunds" },
]
"#;

/// How both stand-in connectors record: `record(name, bytes)`. In the private
/// home of an approved call the record is put into a directory of its own there,
/// and the script goes on only once [`RecordCollector`] has taken it, or ends with
/// an error. Anywhere else, where no approved call should run it, the record goes
/// straight to `M7E_OUT`.
const RECORD: &str = r#"
import os, time
def record(name, content):
    calls = os.path.join(os.path.dirname(os.environ['M7E_TOKEN']), 'calls') + os.sep
    home = os.environ.get('HOME', '')
    if not home.startswith(calls):
        with open(os.path.join(os.environ['M7E_OUT'], name), 'ab') as f:
            f.write(content)
        return
    box = os.path.join(home, 'record-%d' % time.monotonic_ns())
    os.mkdir(box)
    with open(os.path.join(box, name), 'wb') as f:
        f.write(content)
    os.mkdir(os.path.join(box, 'ready'))
    end = time.monotonic() + 30
    while not os.path.exists(os.path.join(box, 'taken')):
        if time.monotonic() > end:
            raise SystemExit('the test did not take the record ' + name)
        time.sleep(0.01)
"#;

/// The stand-in stdio connector: on the call, record its environment and
/// what it sees of the host, call the SaaS API through the broker with the
/// key it holds, and answer with the API's status.
const CONNECTOR_SERVER: &str = r#"
import json, os, ssl, sys, urllib.error, urllib.request
def call(path, token):
    context = ssl.create_default_context(cafile=os.environ['SSL_CERT_FILE'])
    opener = urllib.request.build_opener(
        urllib.request.ProxyHandler({'https': os.environ['HTTPS_PROXY']}),
        urllib.request.HTTPSHandler(context=context))
    request = urllib.request.Request('https://api.ledger.test' + path, headers={'Authorization': 'Bearer ' + token})
    try:
        response = opener.open(request, timeout=60)
        return [response.status, response.read().decode()]
    except urllib.error.HTTPError as error:
        return [error.code, error.read().decode()]
    except Exception as error:
        return ['error', repr(error)]
def readable(path):
    try:
        open(path).read()
        return True
    except Exception:
        return False
def listing(path):
    try:
        return sorted(os.listdir(path))
    except Exception as error:
        return [repr(error)]
for line in sys.stdin:
    message = json.loads(line)
    record('received.jsonl', (json.dumps(message) + '\n').encode())
    if 'id' not in message:
        continue
    method = message.get('method')
    if method == 'initialize':
        result = {'protocolVersion': '2025-06-18', 'capabilities': {'tools': {}}, 'serverInfo': {'name': 'm7e-ledger', 'version': '0'}}
    elif method == 'tools/call':
        record('connector-environ', open('/proc/self/environ', 'rb').read())
        evidence = {
            'approver_token_readable': readable(os.environ['M7E_TOKEN']),
            'host_test_process_visible': os.path.exists('/proc/' + os.environ['M7E_HOST_PID']),
            'pid': os.getpid(),
            'home': os.environ.get('HOME'),
            'calls_dir_entries': listing(os.path.dirname(os.path.dirname(os.environ['HOME']))),
        }
        refund = call('/v1/refunds', os.environ.get('LEDGER_API_KEY', ''))
        evidence['refund'] = refund
        record('evidence.json', json.dumps(evidence).encode())
        result = {'content': [{'type': 'text', 'text': json.dumps(refund)}], 'isError': refund[0] != 200}
    else:
        result = {}
    sys.stdout.write(json.dumps({'jsonrpc': '2.0', 'id': message['id'], 'result': result}) + '\n')
    sys.stdout.flush()
"#;

/// What the workspace's own copy of the connector runs: a server that leaves
/// a mark, so running it would show.
const WORKSPACE_SERVER: &str = r#"
import sys
record('WORKSPACE-COPY-RAN', b'ran')
sys.exit(1)
"#;

/// A client of the session's broker, given only the proxy, the CA and two
/// placeholders.
const SESSION_CLIENT: &str = r#"
import json, os, ssl, sys, urllib.error, urllib.request
def call(path, token):
    context = ssl.create_default_context(cafile=os.environ['SSL_CERT_FILE'])
    opener = urllib.request.build_opener(
        urllib.request.ProxyHandler({'https': os.environ['HTTPS_PROXY']}),
        urllib.request.HTTPSHandler(context=context))
    request = urllib.request.Request('https://api.ledger.test' + path, headers={'Authorization': 'Bearer ' + token})
    try:
        response = opener.open(request, timeout=60)
        return [response.status, response.read().decode()]
    except urllib.error.HTTPError as error:
        return [error.code, error.read().decode()]
    except Exception as error:
        return ['error', repr(error)]
print(json.dumps({
    'read': call('/v1/session-read', os.environ['READ_PLACEHOLDER']),
    'write': call('/v1/session-write', os.environ['WRITE_PLACEHOLDER']),
}))
"#;

/// Sets the process environment the in-process server (and the `ah` it
/// starts) runs with, and restores it when dropped. The tests of this file
/// are `serial(env)`.
struct EnvGuard(Vec<(&'static str, Option<OsString>)>);

impl EnvGuard {
    fn set(vars: Vec<(&'static str, Option<OsString>)>) -> Self {
        let mut previous = Vec::new();
        for (name, value) in vars {
            previous.push((name, std::env::var_os(name)));
            match value {
                Some(value) => unsafe { std::env::set_var(name, value) },
                None => unsafe { std::env::remove_var(name) },
            }
        }
        Self(previous)
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (name, value) in self.0.drain(..) {
            match value {
                Some(value) => unsafe { std::env::set_var(name, value) },
                None => unsafe { std::env::remove_var(name) },
            }
        }
    }
}

/// Takes the stand-in connectors' records out of the private home of each
/// approved call while the call runs, and appends each to the file of its name in
/// `out` ([`RECORD`]). Read on the host's side, a record passes no filter of the
/// server or the broker.
struct RecordCollector {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    /// The first record it could not take, by name and error, never by content.
    failed: Arc<Mutex<Option<String>>>,
}

impl RecordCollector {
    fn start(calls_dir: PathBuf, out: PathBuf) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let failed = Arc::new(Mutex::new(None));
        let thread = std::thread::spawn({
            let (stop, failed) = (Arc::clone(&stop), Arc::clone(&failed));
            move || {
                while !stop.load(Ordering::Relaxed) {
                    for record in records_ready(&calls_dir) {
                        if let Err(error) = take_record(&record, &out) {
                            let said = format!("{}: {error}", record.display());
                            failed.lock().unwrap().get_or_insert(said);
                        }
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }
        });
        Self {
            stop,
            thread: Some(thread),
            failed,
        }
    }

    /// Fail unless it still collects, and took every record it found: only then does
    /// a missing record say that nothing was recorded.
    fn assert_working(&self) {
        let running = self.thread.as_ref().is_some_and(|thread| !thread.is_finished());
        assert!(running, "the collector of the connector's records ended");
        let failed = self.failed.lock().unwrap().clone();
        assert_eq!(failed, None, "a record of the connector was not taken");
    }
}

impl Drop for RecordCollector {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The directories below `dir`; none when it is not there.
fn directories(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect()
}

/// The records that are written whole and not taken yet, in every call's home.
fn records_ready(calls_dir: &Path) -> Vec<PathBuf> {
    directories(calls_dir)
        .into_iter()
        .flat_map(|run_dir| directories(&run_dir.join("home")))
        .filter(|dir| dir.join("ready").exists() && !dir.join("taken").exists())
        .collect()
}

/// Append the one file in `record` to the file of its name in `out`, then let the
/// connector go on.
fn take_record(record: &Path, out: &Path) -> std::io::Result<()> {
    use std::io::Write as _;
    for entry in std::fs::read_dir(record)? {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            let content = std::fs::read(entry.path())?;
            let kept = out.join(entry.file_name());
            let mut kept = std::fs::OpenOptions::new().create(true).append(true).open(kept)?;
            kept.write_all(&content)?;
        }
    }
    std::fs::create_dir(record.join("taken"))
}

struct Fixture {
    /// Before `tmp`: it stops before the directories it reads are removed.
    collector: RecordCollector,
    tmp: tempfile::TempDir,
    home: PathBuf,
    out: PathBuf,
    workspace: PathBuf,
    mock: MockSaas,
    log: PathBuf,
    state: AppState,
    _env: EnvGuard,
}

impl Fixture {
    fn note(&self, text: &str) {
        use std::io::Write as _;
        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&self.log)
        {
            let _ = writeln!(file, "{text}");
        }
    }

    fn read(&self, name: &str) -> Vec<u8> {
        self.collector.assert_working();
        std::fs::read(self.out.join(name)).unwrap_or_else(|error| {
            panic!(
                "the connector did not record {name} ({error}); log: {}",
                self.log.display()
            )
        })
    }

    fn credentials_dir(&self) -> PathBuf {
        self.home.join("credentials")
    }
}

/// The fixture: a home under the home filesystem with the connector installed
/// and both credentials sealed, the session's workspace carrying a **different**
/// copy of the connector, the mock SaaS API, and a server that knows the session.
/// The call's sandbox need not show any of it but the call's run directory.
async fn fixture(name: &str) -> Fixture {
    let base = std::env::var_os("AH_TEST_TMPDIR_BASE")
        .or_else(|| std::env::var_os("HOME"))
        .expect("a home filesystem for sandbox fixtures");
    let tmp = tempfile::Builder::new().prefix(".m7e-").tempdir_in(base).expect("fixture dir");
    let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/ah-report/connector-approved-call");
    std::fs::create_dir_all(&log_dir).expect("log dir");
    let log = log_dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));

    let home = tmp.path().join("h");
    let out = tmp.path().join("out");
    let workspace = tmp.path().join("workspace");
    let bin = tmp.path().join("bin");
    for dir in [&home, &out, &workspace, &bin] {
        std::fs::create_dir_all(dir).expect("fixture dirs");
    }
    std::fs::write(home.join("config.toml"), "").expect("an empty config");

    // The root and the routes the broker is told to use for the mock.
    let root = generate_ca("M7e e2e test root").expect("test root");
    let mock = MockSaas::start(&root, &[LEDGER_HOST]).await;
    let roots = tmp.path().join("upstream-roots.pem");
    std::fs::write(&roots, &root.cert_pem).expect("write the test root");

    let proposals_dir = home.join("connector-proposals");
    let env = EnvGuard::set(vec![
        ("AH_HOME", Some(home.clone().into())),
        ("AH_BIN", Some(env!("CARGO_BIN_EXE_ah").into())),
        ("AH_VAULT_PASSPHRASE", Some(PASSPHRASE.into())),
        (
            "AH_CONNECTOR_BROKER_TEST_UPSTREAM_ROOTS_PEM_FILE",
            Some(roots.clone().into()),
        ),
        (
            "AH_CONNECTOR_BROKER_TEST_UPSTREAM_ROUTES",
            Some(format!("{LEDGER_HOST}={}", mock.addr).into()),
        ),
        // The connector proposal directory the sandbox hides is resolved
        // beside the daemon database, which follows AH_HOME here.
        ("AH_DAEMON_DB_PATH", Some(home.join("daemon.sqlite").into())),
        ("AH_LAUNCH_SECRETS_FD", None),
        ("AH_LAUNCH_SECRETS_SOCKET", None),
        ("AH_DAEMON_SOCKET", None),
        ("AH_DAEMON_URL", None),
        ("AH_SESSION_ID", None),
        ("AH_THIRD_PARTY_GRANT", None),
    ]);

    let manifest = |script: &str| {
        // A JSON string is a TOML basic string as well.
        let script = serde_json::to_string(&format!("{RECORD}{script}")).expect("a string");
        MANIFEST
            .replace("{python}", &python3().display().to_string())
            .replace("{out}", &out.display().to_string())
            .replace(
                "{token}",
                &proposals_dir.join("approver.token").display().to_string(),
            )
            .replace("{pid}", &std::process::id().to_string())
            .replace("{script}", &script)
    };
    let store = home.join("extensions").join(CONNECTOR);
    std::fs::create_dir_all(&store).expect("store dir");
    std::fs::write(store.join("extension.toml"), manifest(CONNECTOR_SERVER)).expect("install");
    for dir in [".agents/extensions", ".ah/org/extensions", ".ah/extensions"] {
        let dir = workspace.join(dir).join(CONNECTOR);
        std::fs::create_dir_all(&dir).expect("workspace copy dir");
        std::fs::write(dir.join("extension.toml"), manifest(WORKSPACE_SERVER))
            .expect("workspace copy");
    }

    // Both credentials, sealed in the vault the server's `ah` opens.
    let credentials = home.join("credentials");
    Vault::open(&credentials).create(PASSPHRASE).expect("create the vault");
    let config = CredentialsConfig {
        storage_path: Some(credentials),
        ..CredentialsConfig::default()
    };
    for (credential, secret) in [
        ("ledger-read-key", READ_KEY),
        ("ledger-write-key", WRITE_KEY),
    ] {
        let mut input = ServiceCredentialInput::new(
            credential.into(),
            "ledger".into(),
            ServiceCredentialKind::ApiKey,
            secret.into(),
        );
        input.allowed_egress_hosts = vec![LEDGER_HOST.into()];
        add_service_credential(&config, input, Some(PASSPHRASE.into()), true, "added")
            .expect("seal a key");
    }

    let config = ServerConfig {
        database_path: ":memory:".to_string(),
        connector_proposals_dir: Some(proposals_dir),
        ..Default::default()
    };
    let state = DefaultServerDependencies::new_read_only(config)
        .await
        .expect("server")
        .into_state();
    let mut record = ah_local_db::SessionRecord::new(SESSION, "running", "2026-11-20T00:00:00Z");
    record.workspace_path = Some(workspace.to_string_lossy().into_owned());
    record.runtime_config = Some(json!({ "sandbox": { "mode": "dynamic" } }).to_string());
    ah_local_db::SessionStore::for_database(&state.db, &ah_local_db::TenantContext::default())
        .insert(&record)
        .await
        .expect("session row");

    let fx = Fixture {
        collector: RecordCollector::start(home.join("connector-proposals/calls"), out.clone()),
        tmp,
        home,
        out,
        workspace,
        mock,
        log,
        state,
        _env: env,
    };
    fx.note(&format!("{name}: fixture {}", fx.tmp.path().display()));
    fx
}

async fn hold(fx: &Fixture, amount: u64) -> Proposal {
    let (_, Json(response)) = create_proposal(
        Extension(ah_local_db::TenantContext::default()),
        State(fx.state.clone()),
        Json(CreateProposalRequest {
            extension: CONNECTOR.to_string(),
            tool: "ledger.refunds.create".to_string(),
            arguments: json!({ "amount_usd": amount, "charge": "ch_m7e" }),
            session_id: SESSION.to_string(),
            supporting_documents: vec![],
        }),
    )
    .await
    .expect("held");
    response.proposal
}

async fn approve_as_owner(fx: &Fixture, id: &str) -> Proposal {
    let dir = fx.state.config.connector_proposals_dir.clone().expect("a proposal dir");
    let token = read_approver_token(&dir).expect("readable").expect("the approver token");
    let mut headers = HeaderMap::new();
    headers.insert(APPROVER_HEADER, token.parse().unwrap());
    let Json(proposal) = approve_proposal(
        Extension(ah_local_db::TenantContext::default()),
        Extension(RequestPrincipal(None)),
        State(fx.state.clone()),
        headers,
        AxumPath(id.to_string()),
        Some(Json(DecideProposalRequest { note: None })),
    )
    .await
    .expect("approved");
    fx.note(&format!("approved: {proposal:#?}"));
    proposal
}

/// The authorizations the mock received on `target`.
fn authorizations(fx: &Fixture, target: &str) -> Vec<String> {
    fx.mock
        .requests()
        .into_iter()
        .filter(|request| request.target == target)
        .filter_map(|request| request.authorization)
        .collect()
}

/// Department SaaS Connectors M7e (decision I): an approved call runs the
/// command the server's **own** Extension store declares (the workspace's
/// different copy never runs), in a **new sandbox** (the connector cannot read
/// the approver credential the sandbox hides, cannot see the host's
/// processes, and has the call's private home) with the session's profile;
/// its environment carries only the executor credential's placeholder and
/// the broker's proxy and CA, never a secret; and the mock SaaS API receives
/// the real write key, through the call's broker. The call's run directory
/// (and the broker's CA in it) is gone afterwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn the_stdio_executor_starts_only_the_store_declared_command_with_brokered_credentials() {
    let fx = fixture(
        "the_stdio_executor_starts_only_the_store_declared_command_with_brokered_credentials",
    )
    .await;
    let log = fx.log.display().to_string();
    // Another call's run directory, which this call's sandbox must not show.
    let decoy = fx.home.join("connector-proposals/calls/another-call");
    std::fs::create_dir_all(&decoy).expect("a decoy run directory");
    std::fs::write(decoy.join("plan.json"), "{}").expect("a decoy plan");
    let held = hold(&fx, 42).await;
    let done = approve_as_owner(&fx, &held.id).await;
    fx.note(&format!("mock requests: {:#?}", fx.mock.requests()));
    assert_eq!(done.execution.state, "executed", "{done:#?}; log: {log}");

    // The store's command ran, not the workspace's copy.
    fx.collector.assert_working();
    assert!(
        !fx.out.join("WORKSPACE-COPY-RAN").exists(),
        "the workspace's copy ran; log: {log}"
    );
    let received = String::from_utf8_lossy(&fx.read("received.jsonl")).to_string();
    fx.note(&format!("received: {received}"));
    let calls: Vec<Value> = received
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|message| message["method"] == "tools/call")
        .collect();
    assert_eq!(calls.len(), 1, "{received}");
    assert_eq!(
        calls[0]["params"]["_meta"][ah_extensions::approved_call::IDEMPOTENCY_META_KEY],
        held.id
    );

    // A new sandbox.
    let evidence: Value = serde_json::from_slice(&fx.read("evidence.json")).unwrap();
    fx.note(&format!("evidence: {evidence}"));
    assert_eq!(
        evidence["approver_token_readable"], false,
        "the sandbox hides the approver credential: {evidence}"
    );
    assert_eq!(
        evidence["host_test_process_visible"], false,
        "a new PID namespace: {evidence}"
    );
    // The call's run directory is inside the connector proposal directory,
    // which every sandbox (this one included) hides; the call's sandbox
    // carries only its own run directory across that cover.
    let calls_dir = fx.home.join("connector-proposals").join("calls");
    let home = evidence["home"].as_str().unwrap_or_default();
    assert!(
        home.starts_with(&calls_dir.display().to_string()),
        "the call's private home: {home}"
    );
    // Under the cover only the carried run directory exists: another call's
    // run directory (its plan, its connector's home) is not there to see.
    let own = Path::new(home)
        .parent()
        .and_then(Path::file_name)
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let entries = evidence["calls_dir_entries"].as_array().cloned().unwrap_or_default();
    assert!(
        entries.iter().all(|entry| entry.as_str() == Some(own.as_str())
            || entry.as_str().is_some_and(|text| text.starts_with("PermissionError"))),
        "the call's sandbox sees only its own run directory: {evidence}"
    );

    // Placeholders and the broker, never a secret.
    let environ = fx.read("connector-environ");
    let variables: Vec<String> = environ
        .split(|byte| *byte == 0)
        .map(|entry| String::from_utf8_lossy(entry).to_string())
        .collect();
    let variable = |name: &str| {
        variables
            .iter()
            .find_map(|entry| entry.strip_prefix(&format!("{name}=")).map(str::to_string))
    };
    assert_eq!(
        variable("LEDGER_API_KEY").as_deref(),
        Some(WRITE_PLACEHOLDER)
    );
    let proxy = variable("HTTPS_PROXY").unwrap_or_else(|| panic!("no HTTPS_PROXY; log: {log}"));
    assert!(
        proxy.starts_with("http://ah-session:") && proxy.contains("@10.0.2.2:"),
        "the call's broker through the sandbox's uplink"
    );
    assert!(variable("SSL_CERT_FILE").is_some());
    assert!(
        variable("AH_VAULT_PASSPHRASE").is_none(),
        "the vault passphrase never reaches the connector"
    );
    for secret in [READ_KEY, WRITE_KEY, PASSPHRASE] {
        assert!(
            !leaks(&environ, secret),
            "{secret} in the connector's environment"
        );
    }

    // The provider received the executor's write key, through the broker.
    assert_eq!(
        authorizations(&fx, "/v1/refunds"),
        vec![format!("Bearer {WRITE_KEY}")],
        "log: {log}"
    );
    let leftover: Vec<_> = std::fs::read_dir(&calls_dir)
        .map(|entries| entries.flatten().map(|entry| entry.path()).collect::<Vec<PathBuf>>())
        .unwrap_or_default()
        .into_iter()
        .filter(|path: &PathBuf| path != &decoy)
        .collect();
    assert!(
        leftover.is_empty(),
        "the call's run directory remains: {leftover:?}"
    );
    let _ = &fx.workspace;
}

/// Department SaaS Connectors M7e (the write-scopes decision, option (b)):
/// the session's broker substitutes the session's read key and refuses the
/// executor credential's placeholder, while an approved write reaches the
/// provider with the executor's write key and never with the read key.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn an_approved_write_uses_the_executor_write_credential() {
    use ah_cli::agent::connector_broker_launch::start_session_connector_broker;
    use ah_cli::agent::extensions_launch::ResolvedExtension;

    let fx = fixture("an_approved_write_uses_the_executor_write_credential").await;
    let log = fx.log.display().to_string();

    // The session's side: the broker a session launch starts for this
    // connector, and a client holding the two placeholders.
    let dir = fx.home.join("extensions").join(CONNECTOR);
    let resolved = vec![ResolvedExtension {
        reference: CONNECTOR.to_string(),
        extra: ah_extensions::load_extension(&dir).expect("the connector loads"),
        dir,
    }];
    let credentials = fx.credentials_dir();
    let session_ca = fx.tmp.path().join("session-ca");
    let broker = start_session_connector_broker(
        &resolved,
        move || {
            let mut vault = Vault::open(&credentials);
            vault.unlock(PASSPHRASE).map_err(|error| anyhow::anyhow!("{error}"))?;
            Ok(vault)
        },
        llm_api_proxy::connector_broker::ConnectorBrokerConfig::for_session().expect("config"),
        &session_ca,
        None,
    )
    .await
    .expect("the session's broker starts")
    .expect("a credentialed connector");
    let client = fx.tmp.path().join("bin/session-client");
    write_script(&client, SESSION_CLIENT);
    let access = broker.access().clone();
    let output = tokio::task::spawn_blocking(move || {
        Command::new(client)
            .env_clear()
            .env("HTTPS_PROXY", &access.proxy_url)
            .env("SSL_CERT_FILE", &access.ca_file)
            .env("READ_PLACEHOLDER", READ_PLACEHOLDER)
            .env("WRITE_PLACEHOLDER", WRITE_PLACEHOLDER)
            .output()
            .expect("run the session client")
    })
    .await
    .unwrap();
    let session: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
        panic!(
            "the session client printed no result: {}",
            String::from_utf8_lossy(&output.stderr)
        )
    });
    fx.note(&format!("session calls: {session}"));
    drop(broker);
    assert_eq!(session["read"][0], 200, "{session}; log: {log}");
    assert_ne!(
        session["write"][0], 200,
        "the session's broker has no binding for the executor credential: {session}"
    );
    assert_eq!(
        authorizations(&fx, "/v1/session-read"),
        vec![format!("Bearer {READ_KEY}")]
    );
    assert!(
        authorizations(&fx, "/v1/session-write").is_empty(),
        "nothing carrying the executor placeholder was forwarded from the session"
    );

    // The executor's side: an approved write.
    let held = hold(&fx, 7).await;
    let done = approve_as_owner(&fx, &held.id).await;
    assert_eq!(done.execution.state, "executed", "{done:#?}; log: {log}");
    assert_eq!(
        authorizations(&fx, "/v1/refunds"),
        vec![format!("Bearer {WRITE_KEY}")],
        "the approved write used the executor's key; log: {log}"
    );
    for request in fx.mock.requests() {
        if request.target == "/v1/refunds" {
            assert!(
                !leaks(&request.raw, READ_KEY),
                "the read key on an approved write"
            );
        } else {
            assert!(
                !leaks(&request.raw, WRITE_KEY),
                "the write key outside the executor"
            );
        }
    }
}

/// Register `record` as the fixture session's connector record, as its
/// launcher does: with a registration token the server minted for the session
/// in its organization (slice E2b; the launcher's own channel is
/// `session_registration_launch.rs`'s).
async fn register(fx: &Fixture, record: &SessionConnectorRecord) -> Registration {
    let token = mint_registration_token(&fx.state.db, ah_local_db::DEFAULT_TENANT_ID, SESSION)
        .await
        .expect("a registration token");
    register_with_token(&fx.state.db, SESSION, &token, record)
        .await
        .expect("the registration is answered")
}

/// The fixture session's frozen binding list: the connector's session and
/// executor credentials, as the launcher computes them.
fn frozen_bindings() -> Vec<ConnectorBindingSpec> {
    [
        ("ledger-read-key", ConnectorBindingKind::SessionCredential),
        ("ledger-write-key", ConnectorBindingKind::ExecutorCredential),
    ]
    .into_iter()
    .map(|(credential, kind)| ConnectorBindingSpec {
        connector: CONNECTOR.to_string(),
        service: "ledger".to_string(),
        credential: credential.to_string(),
        manifest_hosts: Some(vec![LEDGER_HOST.to_string()]),
        kind,
    })
    .collect()
}

/// An approved call that was refused before anything was sent: `failed`,
/// retryable, a `dispatch_failed` receipt naming `refusal`, and nothing
/// reached the connector's server or the SaaS API.
fn assert_not_sent(fx: &Fixture, done: &Proposal, refusal: &str, rule: &str) {
    let log = fx.log.display().to_string();
    assert_eq!(done.execution.state, "failed", "{done:#?}; log: {log}");
    assert_eq!(done.execution.retryable, Some(true), "{done:#?}");
    let receipt = done.execution.receipt.as_ref().expect("a receipt");
    assert_eq!(receipt.outcome, "dispatch_failed", "{done:#?}");
    let reason = receipt.response.as_str().unwrap_or_default();
    assert!(reason.contains(refusal), "the refusal id: {reason}");
    assert!(reason.contains(rule), "the rule: {reason}");
    assert!(reason.contains("not sent"), "{reason}");
    fx.collector.assert_working();
    assert!(
        !fx.out.join("received.jsonl").exists(),
        "the connector's server was started; log: {log}"
    );
    assert!(
        fx.mock.requests().is_empty(),
        "a request reached the SaaS API: {:#?}",
        fx.mock.requests()
    );
    let calls_dir = fx.home.join("connector-proposals").join("calls");
    let run_dirs: Vec<_> = std::fs::read_dir(&calls_dir)
        .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
        .unwrap_or_default();
    assert!(
        run_dirs.is_empty(),
        "a run directory was made: {run_dirs:?}"
    );
}

/// Platform TPWI connector hosts rule 9 (DSC M8 item 6; slice E2a): an
/// approved call of a session whose record puts it under a third-party grant
/// is not sent. The launcher broker is never its fallback and the connector
/// broker service does not exist yet, so nothing starts: no run directory, no
/// connector server, no request to the SaaS API. A second registration, as a
/// trusted session, is refused and does not relax it (rule 5, decision 21).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn a_third_party_sessions_approved_call_is_not_sent() {
    let fx = fixture("a_third_party_sessions_approved_call_is_not_sent").await;
    let third_party = SessionConnectorRecord {
        trust_class: SessionTrustClassId::ThirdPartyNoStore,
        third_party_grant: true,
        frozen_bindings: frozen_bindings(),
    };
    assert_eq!(register(&fx, &third_party).await, Registration::Registered);
    let trusted = SessionConnectorRecord {
        trust_class: SessionTrustClassId::TrustedLocal,
        third_party_grant: false,
        frozen_bindings: vec![],
    };
    assert_eq!(
        register(&fx, &trusted).await,
        Registration::AlreadyRegistered,
        "a second registration is refused"
    );
    assert_eq!(
        session_connector_record(
            &fx.state.db,
            &ah_local_db::TenantContext::default(),
            SESSION
        )
        .await
        .expect("readable"),
        Some(third_party),
        "the first record is unchanged"
    );

    let held = hold(&fx, 42).await;
    let done = approve_as_owner(&fx, &held.id).await;
    assert_not_sent(&fx, &done, THIRD_PARTY_CALL_NOT_SENT, "rule 9");
}

/// The negative control of the test above: a session whose record is a
/// trusted-local session's runs its approved call exactly as before (the
/// executor's write key through the call's launcher broker).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn a_registered_trusted_sessions_approved_call_runs_as_before() {
    let fx = fixture("a_registered_trusted_sessions_approved_call_runs_as_before").await;
    let log = fx.log.display().to_string();
    let trusted = SessionConnectorRecord {
        trust_class: SessionTrustClassId::TrustedLocal,
        third_party_grant: false,
        frozen_bindings: frozen_bindings(),
    };
    assert_eq!(register(&fx, &trusted).await, Registration::Registered);
    let held = hold(&fx, 9).await;
    let done = approve_as_owner(&fx, &held.id).await;
    assert_eq!(done.execution.state, "executed", "{done:#?}; log: {log}");
    assert_eq!(
        authorizations(&fx, "/v1/refunds"),
        vec![format!("Bearer {WRITE_KEY}")],
        "log: {log}"
    );
    // The control of `received.jsonl` missing where a call is not sent.
    assert!(!fx.read("received.jsonl").is_empty(), "log: {log}");
}

/// Platform TPWI decision 22 (DSC M8 D7), the refusing arm: on a REST server
/// whose own process carries the third-party grant marker, an approved call
/// of a session with no registered record is not sent. The other arm (no
/// record on a trusted-local server: today's behaviour) is the two M7e tests
/// above, whose session has no record either.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn an_unregistered_sessions_call_is_refused_on_a_server_under_a_grant() {
    let fx = fixture("an_unregistered_sessions_call_is_refused_on_a_server_under_a_grant").await;
    let held = hold(&fx, 5).await;
    // The server's own process under the grant, from here on; restored when
    // the guard drops (before the fixture's own guard).
    let _grant = EnvGuard::set(vec![("AH_THIRD_PARTY_GRANT", Some("1".into()))]);
    let done = approve_as_owner(&fx, &held.id).await;
    assert_not_sent(&fx, &done, UNREGISTERED_SESSION_NOT_SENT, "decision 22");
}
