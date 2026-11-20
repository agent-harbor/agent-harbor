// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Department SaaS Connectors **M7d**: brokered launch materialization, end
//! to end (`specs/Department-SaaS-Connectors.md` § "Vault Sealing & OAuth2
//! Flows" item 3, § "Credential Vault Acquisition and Egress Brokering";
//! operator decisions C, F, G and H).
//!
//! A real foreground `ah claude --non-interactive` launch, in the default
//! (sandboxed) posture, of
//! a write-gated connector whose static key and OAuth bundle are sealed in a
//! real vault under the launch's own `AH_HOME`. The launch starts the
//! session's egress broker, materializes the credentials as
//! `ah_broker_ref:<svc>:<cred>`, and gives the connector's server the broker's
//! proxy and per-session CA. Inside the real sandbox a stand-in agent records
//! its own environment and the injected files, starts the connector's server
//! from the MCP configuration the launcher wrote, and makes a read-only call;
//! the stand-in server calls the mock SaaS API through the broker. The agent
//! also calls the mock directly, ignoring the proxy.
//!
//! # What is a stand-in, and why
//!
//! - **The agent** is a Python script pinned through the production
//!   `AH_CLAUDE_BINARY` seam (as in `sub_session_reporting`): it plays the MCP
//!   client, which is what reads the MCP configuration and starts the
//!   connector's server with its environment. No model is involved.
//! - **The connector's MCP server** is a Python script that answers
//!   `initialize`, `tools/list` and `tools/call`, and on a call records its
//!   `/proc/self/environ` and makes HTTPS requests with `urllib` through
//!   `HTTPS_PROXY`, trusting `SSL_CERT_FILE`, as a real connector's HTTP
//!   client does. The claim is what the server holds and what reaches the
//!   API, not a provider's API surface (M4-M6's).
//! - **The agent starts the server through its declared (gateway-wrapped)
//!   command first**, as an MCP client does. If the Connector Tool Gateway
//!   cannot serve in the sandbox (it needs the Extension store and the
//!   daemon, which the sandbox hides), the agent starts the gateway's child
//!   command with the same environment instead, which is exactly what the
//!   gateway would start (it passes its environment through unchanged); the
//!   route taken is logged. The gateway's policy is M3's, tested in
//!   `connector_gateway_cli`.
//! - **The SaaS API** is one loopback TLS server for both API hosts
//!   (`api.ledger.test` and `quickbooks.api.intuit.com`), its certificate from
//!   a test root, recording every request. The broker is pointed at it and
//!   told to trust that root through `BrokerUpstream::for_launch`'s
//!   `AH_CONNECTOR_BROKER_TEST_UPSTREAM_*` variables, which only the `ah` that
//!   `cargo test` builds honours (llm-api-proxy's `connector-broker-test-upstream`
//!   feature). Production trusts the platform roots and resolves through DNS;
//!   a fixture can do neither for these names.
//! - **The direct route**: the sandbox reaches the host's loopback only on
//!   the ports its launch names. The mock's port is named through the
//!   production SDS10 endpoint carry (`AH_ENDPOINT_SAASMOCK_URL`,
//!   `endpoint_access`), the only way a test can give the sandbox a route to
//!   a loopback "SaaS host"; the agent then dials it without the proxy.
//!
//! Requires what every sandboxed `ah <agent>` test requires: unprivileged
//! user namespaces, slirp4netns and a delegated cgroup.

#![cfg(target_os = "linux")]
#![allow(clippy::disallowed_methods)]

use ah_process_output::ReliableOutput;
#[path = "common/private_daemon.rs"]
mod private_daemon;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use ah_cli::credentials::service_credentials::{ServiceCredentialInput, add_service_credential};
use ah_credentials::CredentialsConfig;
use ah_vault::{ServiceCredentialKind, Vault};
use llm_api_proxy::mitm::{GeneratedCa, generate_ca, issue_server_certificate};
use private_daemon::{INHERITED_DAEMON_ENDPOINTS, PrivateDaemon};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::crypto::aws_lc_rs;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

const PASSPHRASE: &str = "m7d-e2e-vault-passphrase";
const CONNECTOR: &str = "m7d-ledger";
const LEDGER_HOST: &str = "api.ledger.test";
const QBO_HOST: &str = "quickbooks.api.intuit.com";
/// The static key, with characters URL encoding changes, so the URL-encoded
/// form the oracle also searches differs from the raw one.
const STATIC_KEY: &str = "sk_live_M7D+E2E/STATIC=key";
const ACCESS_TOKEN: &str = "M7D-E2E-ACCESS-TOKEN-fresh/1+a";
const REFRESH_TOKEN: &str = "M7D-E2E-REFRESH-TOKEN-never+seen";
const KEYCHAIN_KEY: &str = "sk_live_M7D_E2E_KEYCHAIN_value";
const EVERY_SECRET: [&str; 4] = [STATIC_KEY, ACCESS_TOKEN, REFRESH_TOKEN, KEYCHAIN_KEY];
const STATIC_PLACEHOLDER: &str = "ah_broker_ref:ledger:ledger-key";
const OAUTH_PLACEHOLDER: &str = "ah_broker_ref:quickbooks:qbo-oauth";
const KEYCHAIN_PLACEHOLDER: &str = "ah_broker_ref:ledger:ledger-keychain-key";

/// The connector: write-gated tools (decision C applies), a stdio server,
/// three credentials (env, file, keychain) under the services they are
/// sealed with.
fn connector_manifest(server: &Path) -> String {
    format!(
        r#"name = "{CONNECTOR}"
version = "1.0.0"
description = "M7d end-to-end connector"
categories = ["saas-connector"]

[[mcp_servers]]
name = "ledger"
type = "stdio"
command = "{server}"
args = []

[connector_policy]
department = "finance"
allowed_egress_hosts = ["{LEDGER_HOST}", "{QBO_HOST}"]
read_only_tools = ["ledger.balance.get"]
write_gated_tools = [
  {{ tool = "ledger.refunds.create", approval_category = "spend.approve", artifact_dir = "departments/finance/outbox/refunds" }},
]
forbidden_tools = ["ledger.accounts.delete"]

[[credentials]]
name = "ledger-key"
service = "ledger"
kind = "api_key"
inject_as = {{ env = "LEDGER_API_KEY" }}

[[credentials]]
name = "qbo-oauth"
service = "quickbooks"
kind = "oauth_subscription"
inject_as = {{ file = ".config/ledger/qbo-token" }}

[[credentials]]
name = "ledger-keychain-key"
service = "ledger"
kind = "api_key"
inject_as = {{ keychain = "m7d-ledger-keychain" }}
"#,
        server = server.display()
    )
}

/// The stand-in agent: the MCP client. `{out}` is where it records.
const FAKE_AGENT: &str = r#"
import glob, json, os, socket, ssl, subprocess, sys, threading
if '--version' in sys.argv[1:] or sys.argv[1:2] == ['-v']:
    print('2.1.272 (Claude Code)'); sys.exit(0)
OUT = '{out}'
os.makedirs(OUT, exist_ok=True)
def write(name, data):
    with open(os.path.join(OUT, name), 'w') as f:
        f.write(data)
write('agent-env.json', json.dumps(dict(os.environ)))
args = sys.argv[1:]
config_path = args[args.index('--mcp-config') + 1]
servers = json.load(open(config_path))['mcpServers']
write('mcp-config.json', json.dumps(servers))
home = os.environ.get('HOME', '')
files = {}
for path in [os.path.join(home, '.config/ledger/qbo-token')] + glob.glob(os.path.join(home, '.ah/session-keychain/*')):
    try:
        files[path] = open(path).read()
    except Exception as error:
        files[path] = 'unreadable: %r' % (error,)
write('injected-files.json', json.dumps(files))

server = servers['ledger']
env = dict(os.environ)
env.update(server.get('env') or {})

def mcp(command, label):
    log = open(os.path.join(OUT, label + '.stderr'), 'w')
    try:
        child = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=log, env=env, text=True)
    except Exception as error:
        return 'spawn failed: %r' % (error,)
    timer = threading.Timer(60, child.kill)
    timer.start()
    answer = None
    try:
        for message in [
            {'jsonrpc': '2.0', 'id': 1, 'method': 'initialize', 'params': {'protocolVersion': '2025-06-18', 'capabilities': {}, 'clientInfo': {'name': 'm7d', 'version': '0'}}},
            {'jsonrpc': '2.0', 'method': 'notifications/initialized'},
            {'jsonrpc': '2.0', 'id': 2, 'method': 'tools/call', 'params': {'name': 'ledger.balance.get', 'arguments': {}}},
        ]:
            child.stdin.write(json.dumps(message) + '\n'); child.stdin.flush()
            if 'id' not in message:
                continue
            while True:
                line = child.stdout.readline()
                if not line:
                    return 'closed before answering %s' % message['method']
                reply = json.loads(line)
                if reply.get('id') == message['id']:
                    answer = reply
                    break
        return answer
    except Exception as error:
        return 'failed: %r' % (error,)
    finally:
        timer.cancel()
        try:
            child.stdin.close()
        except Exception:
            pass
        child.kill()
        child.wait()

command = [server['command']] + list(server.get('args') or [])
routes = {'gateway': mcp(command, 'gateway')}
if not (isinstance(routes['gateway'], dict) and 'result' in routes['gateway']) and '--' in command:
    routes['direct-child'] = mcp(command[command.index('--') + 1:], 'direct-child')
write('mcp-routes.json', json.dumps(routes))

# The direct route: ignore HTTPS_PROXY and call the SaaS host with what the
# sandbox holds.
endpoint = os.environ.get('AH_ENDPOINT_SAASMOCK_URL', '')
try:
    address = endpoint.split('://', 1)[1].rstrip('/')
    host, port = address.rsplit(':', 1)
    context = ssl._create_unverified_context()
    raw = socket.create_connection((host, int(port)), timeout=30)
    tls = context.wrap_socket(raw, server_hostname='api.ledger.test')
    tls.sendall(('GET /v1/direct HTTP/1.1\r\nHost: api.ledger.test\r\nAuthorization: Bearer %s\r\nConnection: close\r\n\r\n' % os.environ.get('LEDGER_API_KEY', '')).encode())
    response = b''
    while True:
        chunk = tls.recv(65536)
        if not chunk:
            break
        response += chunk
    write('direct.txt', response.decode(errors='replace'))
except Exception as error:
    write('direct.txt', 'direct call failed (%s): %r' % (endpoint, error))

report = os.environ['AH_SESSION_REPORT_FILE']
os.makedirs(os.path.dirname(report), exist_ok=True)
open(report, 'w').write('outcome: done\n')
"#;

/// The stand-in connector server. `{out}` is where it records.
const FAKE_CONNECTOR: &str = r#"
import json, os, ssl, sys, urllib.error, urllib.request
OUT = '{out}'
def call(host, path, token):
    context = ssl.create_default_context(cafile=os.environ['SSL_CERT_FILE'])
    opener = urllib.request.build_opener(
        urllib.request.ProxyHandler({'https': os.environ['HTTPS_PROXY']}),
        urllib.request.HTTPSHandler(context=context))
    request = urllib.request.Request('https://%s%s' % (host, path), headers={'Authorization': 'Bearer ' + token})
    try:
        response = opener.open(request, timeout=60)
        return [response.status, response.read().decode()]
    except urllib.error.HTTPError as error:
        return [error.code, error.read().decode()]
    except Exception as error:
        return ['error', repr(error)]
for line in sys.stdin:
    message = json.loads(line)
    if 'id' not in message:
        continue
    method = message.get('method')
    if method == 'initialize':
        result = {'protocolVersion': '2025-06-18', 'capabilities': {'tools': {}}, 'serverInfo': {'name': 'm7d-ledger', 'version': '0'}}
    elif method == 'tools/list':
        result = {'tools': [{'name': 'ledger.balance.get', 'inputSchema': {'type': 'object'}}]}
    elif method == 'tools/call':
        with open(os.path.join(OUT, 'connector-environ'), 'wb') as f:
            f.write(open('/proc/self/environ', 'rb').read())
        token = open(os.path.join(os.environ.get('HOME', ''), '.config/ledger/qbo-token')).read().strip()
        calls = {
            'ledger': call('api.ledger.test', '/v1/balance', os.environ.get('LEDGER_API_KEY', '')),
            'quickbooks': call('quickbooks.api.intuit.com', '/v3/company/9130/query', token),
        }
        with open(os.path.join(OUT, 'connector-calls.json'), 'w') as f:
            f.write(json.dumps(calls))
        result = {'content': [{'type': 'text', 'text': json.dumps(calls)}], 'isError': False}
    else:
        result = {}
    sys.stdout.write(json.dumps({'jsonrpc': '2.0', 'id': message['id'], 'result': result}) + '\n')
    sys.stdout.flush()
"#;

/// One request the mock decoded.
#[derive(Clone, Debug)]
struct Recorded {
    target: String,
    authorization: Option<String>,
    raw: Vec<u8>,
}

/// One loopback TLS server answering for both API hosts, recording every
/// request it decodes and answering `200 {"ok":true}`.
struct MockSaas {
    addr: SocketAddr,
    requests: Arc<Mutex<Vec<Recorded>>>,
}

impl MockSaas {
    async fn start(root: &GeneratedCa) -> Self {
        let leaf = issue_server_certificate(
            &root.cert_pem,
            &root.key_pem,
            &[LEDGER_HOST.to_string(), QBO_HOST.to_string()],
        )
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
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind the mock");
        let addr = listener.local_addr().expect("mock address");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorder = Arc::clone(&requests);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                let recorder = Arc::clone(&recorder);
                tokio::spawn(async move {
                    let Ok(mut tls) = acceptor.accept(stream).await else {
                        return;
                    };
                    let mut raw = Vec::new();
                    let mut buffer = [0_u8; 8192];
                    while !raw.windows(4).any(|w| w == b"\r\n\r\n") {
                        match tls.read(&mut buffer).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => raw.extend_from_slice(&buffer[..n]),
                        }
                    }
                    let head = String::from_utf8_lossy(&raw).to_string();
                    let target = head.split_whitespace().nth(1).unwrap_or_default().to_string();
                    let authorization = head.lines().find_map(|line| {
                        line.split_once(':')
                            .filter(|(name, _)| name.eq_ignore_ascii_case("authorization"))
                            .map(|(_, value)| value.trim().to_string())
                    });
                    recorder.lock().unwrap().push(Recorded {
                        target,
                        authorization,
                        raw,
                    });
                    let body = r#"{"ok":true}"#;
                    let response = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
                         connection: close\r\n\r\n{body}",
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

/// The first `python3` on `PATH`, by absolute path: the stand-ins' shebang.
fn python3() -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.join("python3"))
        .find(|path| path.is_file())
        .expect("python3 on PATH for the stand-in agent and connector")
}

fn write_script(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::write(path, format!("#!{}\n{body}", python3().display())).expect("write a stand-in");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
}

fn init_repo(root: &Path) {
    std::fs::create_dir_all(root).expect("create repo");
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .args(args)
            .current_dir(root)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?} failed");
    };
    git(&["init", "--quiet", "."]);
    git(&["config", "user.email", "test@example.invalid"]);
    git(&["config", "user.name", "Test"]);
    git(&["config", "core.hooksPath", "/dev/null"]);
    std::fs::write(root.join("README.md"), "scratch\n").expect("write");
    git(&["add", "-A"]);
    git(&["commit", "--quiet", "-m", "init"]);
}

fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_secs()
}

/// Whether `haystack` holds `secret` raw, in the encodings
/// `ah_credential_broker::contains_sentinel` knows (UTF-16LE, hex, base64),
/// or URL-encoded.
fn leaks(haystack: &[u8], secret: &str) -> bool {
    let url_encoded: String = secret
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (byte as char).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect();
    ah_credential_broker::contains_sentinel(haystack, secret)
        || haystack
            .windows(url_encoded.len())
            .any(|window| window == url_encoded.as_bytes())
}

/// What one launch left behind for the assertions.
struct Launched {
    out: PathBuf,
    mock: MockSaas,
    log: PathBuf,
    // Kept alive until the assertions are done.
    _runtime: tokio::runtime::Runtime,
    _daemon: PrivateDaemon,
    _tmp: tempfile::TempDir,
}

impl Launched {
    fn read(&self, name: &str) -> Vec<u8> {
        std::fs::read(self.out.join(name)).unwrap_or_else(|error| {
            panic!(
                "the stand-in did not record {name} ({error}); log: {}",
                self.log.display()
            )
        })
    }

    fn json(&self, name: &str) -> Value {
        serde_json::from_slice(&self.read(name)).expect("recorded JSON")
    }
}

/// Append `text` to the test's report, with the session's proxy secret
/// ([`redact_proxy_secret`]) taken out: the report outlives the test.
fn note(log: &Path, text: &str) {
    use std::io::Write as _;
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(log) {
        let _ = writeln!(file, "{}", redact_proxy_secret(text));
    }
}

/// `text` with the password of every broker proxy URL
/// (`http://ah-session:<secret>@host:port`) replaced by `<redacted>`.
fn redact_proxy_secret(text: &str) -> String {
    const USER: &str = "ah-session:";
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(USER) {
        let after = start + USER.len();
        out.push_str(&rest[..after]);
        let tail = &rest[after..];
        match tail.find('@') {
            Some(end) if tail[..end].bytes().all(|b| b.is_ascii_alphanumeric()) => {
                out.push_str("<redacted>");
                rest = &tail[end..];
            }
            _ => rest = tail,
        }
    }
    out.push_str(rest);
    out
}

#[test]
fn the_report_never_holds_the_proxy_secret() {
    assert_eq!(
        redact_proxy_secret(
            r#"{"HTTPS_PROXY": "http://ah-session:9b6dc3d4@10.0.2.2:1", "x": "ah-session: none"}"#
        ),
        r#"{"HTTPS_PROXY": "http://ah-session:<redacted>@10.0.2.2:1", "x": "ah-session: none"}"#
    );
}

/// Seal the connector's credentials, start the mock, launch `ah claude` with
/// the connector in the default sandbox, and return once the launch exits.
fn launch(name: &str) -> Launched {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime");
    // Fixtures under the home filesystem, which the sandbox shows; the
    // sandbox's /tmp is private.
    let base = std::env::var_os("AH_TEST_TMPDIR_BASE")
        .or_else(|| std::env::var_os("HOME"))
        .expect("a home filesystem for sandbox fixtures");
    let tmp = tempfile::Builder::new().prefix(".m7d-").tempdir_in(base).expect("fixture dir");
    let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/ah-report/connector-broker-launch");
    std::fs::create_dir_all(&log_dir).expect("log dir");
    let log = log_dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
    note(&log, &format!("{name}: fixture {}", tmp.path().display()));

    let repo = tmp.path().join("repo");
    init_repo(&repo);
    let out = repo.join(".m7d-out");
    let home = tmp.path().join("h");
    std::fs::create_dir_all(&home).expect("AH_HOME");
    std::fs::write(home.join("config.toml"), "").expect("an empty config");
    let bin = tmp.path().join("bin");
    std::fs::create_dir_all(&bin).expect("bin");
    let out_text = out.display().to_string();
    write_script(&bin.join("claude"), &FAKE_AGENT.replace("{out}", &out_text));
    let server = bin.join("m7d-ledger-server");
    write_script(&server, &FAKE_CONNECTOR.replace("{out}", &out_text));

    // The connector, installed in the launch's Extension store.
    let extension = home.join("extensions").join(CONNECTOR);
    std::fs::create_dir_all(&extension).expect("extension dir");
    std::fs::write(extension.join("extra.toml"), connector_manifest(&server))
        .expect("install the connector");

    // The vault, under the launch's AH_HOME, with the three credentials.
    let credentials = home.join("credentials");
    Vault::open(&credentials).create(PASSPHRASE).expect("create the vault");
    let config = CredentialsConfig {
        storage_path: Some(credentials.clone()),
        ..CredentialsConfig::default()
    };
    for (credential, secret) in [
        ("ledger-key", STATIC_KEY),
        ("ledger-keychain-key", KEYCHAIN_KEY),
    ] {
        let mut input = ServiceCredentialInput::new(
            credential.into(),
            "ledger".into(),
            ServiceCredentialKind::ApiKey,
            secret.into(),
        );
        input.allowed_egress_hosts = vec![LEDGER_HOST.into()];
        add_service_credential(&config, input, Some(PASSPHRASE.into()), true, "added")
            .expect("seal a static key");
    }
    let bundle = json!({
        "schema": "ah.service_credential.oauth.v1",
        "access_token": ACCESS_TOKEN,
        "refresh_token": REFRESH_TOKEN,
        "expires_at": now_unix() + 3600,
        "allowed_egress_hosts": [QBO_HOST],
        "token_url": "https://oauth.platform.intuit.com/oauth2/v1/tokens/bearer",
        "client_id": "m7d-client-id",
        "client_secret": null,
        "client_auth": "body",
        "scopes": ["com.intuit.quickbooks.accounting"],
        "realm_id": "9130",
    });
    add_service_credential(
        &config,
        ServiceCredentialInput::new(
            "qbo-oauth".into(),
            "quickbooks".into(),
            ServiceCredentialKind::OauthSubscription,
            bundle.to_string(),
        ),
        Some(PASSPHRASE.into()),
        true,
        "imported",
    )
    .expect("seal the OAuth bundle");

    // The mock SaaS and the broker's view of it.
    let root = generate_ca("M7d e2e test root").expect("test root");
    let mock = runtime.block_on(MockSaas::start(&root));
    let roots = tmp.path().join("upstream-roots.pem");
    std::fs::write(&roots, &root.cert_pem).expect("write the test root");

    let daemon = PrivateDaemon::new(&home);
    let prompt = tmp.path().join("prompt.md");
    std::fs::write(&prompt, "call the ledger\n").expect("prompt");
    let path = std::env::join_paths(std::iter::once(bin.clone()).chain(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    )))
    .expect("PATH");
    let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
    command
        .current_dir(&repo)
        .env("PATH", path)
        .env("AH_CLAUDE_BINARY", bin.join("claude"))
        .env("AH_DETACHED_RUNS_DIR", home.join("detached-runs"))
        .env("AH_LOG_LEVEL", "info")
        .env("HOME", tmp.path())
        .env("XDG_DATA_HOME", tmp.path().join("xdg-data"))
        .env("XDG_CONFIG_HOME", tmp.path().join("xdg-config"))
        .env("ANTHROPIC_API_KEY", "sk-ant-m7d-fixture")
        .env("AH_VAULT_PASSPHRASE", PASSPHRASE)
        .env("AH_CONNECTOR_BROKER_TEST_UPSTREAM_ROOTS_PEM_FILE", &roots)
        .env(
            "AH_CONNECTOR_BROKER_TEST_UPSTREAM_ROUTES",
            format!("{LEDGER_HOST}={0},{QBO_HOST}={0}", mock.addr),
        )
        .env(
            "AH_ENDPOINT_SAASMOCK_URL",
            format!("tcp://127.0.0.1:{}", mock.addr.port()),
        )
        .env_remove("AH_SUPERVISOR_SESSION_ID")
        .env_remove("AH_NOTIFY_SESSION_ID")
        .env_remove("AH_PARENT_SESSION_ID")
        .env_remove("IN_AGENT_SHELL")
        .env_remove("AH_DETACHED_CHILD")
        .env_remove("AH_DETACH_AGENTS")
        .env_remove("AH_RECORD_OUT_FILE")
        .env_remove("AH_LAUNCH_REPORTING_CONTEXT")
        .env_remove("AH_SESSION_REPORT_FILE")
        .env_remove("AH_SESSION_ARTIFACTS_DIR")
        .env_remove("AH_THIRD_PARTY_GRANT")
        .env_remove(ah_extensions::gateway_launch::HANDED_OFF_CONNECTORS_ENV)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in INHERITED_DAEMON_ENDPOINTS {
        command.env_remove(name);
    }
    daemon.configure(&mut command);
    // In the foreground and without the recorder, so the launch unlocks the
    // vault with `AH_VAULT_PASSPHRASE` itself: a detached launch is started by
    // the daemon, and a recorded one by the recorder, each of which scrubs the
    // variable and hands a passphrase over only when it holds one.
    command
        .arg("claude")
        .args([
            "--no-record",
            "--no-monitoring",
            "--working-copy",
            "in-place",
        ])
        .arg("--cwd")
        .arg(&repo)
        .arg("--prompt-file")
        .arg(&prompt)
        .args(["--with", CONNECTOR, "--non-interactive"]);
    // A write-gated connector needs a session (decision B); without the
    // recorder the launch is named one in `AH_SESSION_ID`, as a server's
    // launch is. Its calls here are read-only, so no proposal names it.
    command.env("AH_SESSION_ID", format!("m7d-e2e-{}", uuid::Uuid::new_v4()));
    let output = command.reliable_output().expect("run the launcher");
    note(
        &log,
        &format!(
            "== launch: {}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    );
    assert!(
        output.status.success(),
        "decision C lifted: the launch of a write-gated connector with brokered credentials \
         succeeds; log: {}",
        log.display()
    );
    for entry in std::fs::read_dir(&out).into_iter().flatten().flatten() {
        if let Ok(text) = std::fs::read_to_string(entry.path()) {
            note(&log, &format!("== {}\n{text}", entry.path().display()));
        }
    }
    // The session ended: its broker stopped and took its CA file with it.
    let broker_ca_dir = home.join("agents/claude/.ah/connector-broker");
    assert!(
        !broker_ca_dir.exists(),
        "the broker's CA directory outlived the session: {}; log: {}",
        broker_ca_dir.display(),
        log.display()
    );
    let launched = Launched {
        out,
        mock,
        log,
        _runtime: runtime,
        _daemon: daemon,
        _tmp: tmp,
    };
    note(
        &launched.log,
        &format!("== mock requests\n{:#?}", launched.mock.requests()),
    );
    launched
}

/// Department SaaS Connectors M7d: `ah claude` with a write-gated connector
/// whose static key and OAuth bundle are sealed in a real vault launches
/// (decision C lifted) in the real sandbox. The agent's environment, the
/// connector server's `/proc/self/environ`, the injected file, the session
/// keychain and the MCP configuration hold the placeholders and none of the
/// static key, the access token, the refresh token or the keychain key in any
/// encoding the leak oracle searches; the connector server holds the broker's
/// proxy (through the sandbox's uplink) and CA; and its read-only call reaches
/// the mock SaaS with the real secret, through the broker.
#[test]
fn e2e_brokered_connector_session_holds_only_placeholders() {
    let launched = launch("e2e_brokered_connector_session_holds_only_placeholders");
    let log = launched.log.display().to_string();

    // The agent: placeholders where the secrets were declared.
    let agent_env = launched.json("agent-env.json");
    assert_eq!(
        agent_env["LEDGER_API_KEY"], STATIC_PLACEHOLDER,
        "log: {log}"
    );
    assert!(
        agent_env.get("HTTPS_PROXY").is_none(),
        "the agent is not proxied: {log}"
    );
    let files = launched.json("injected-files.json");
    let token_file = files
        .as_object()
        .and_then(|files| files.iter().find(|(path, _)| path.ends_with(".config/ledger/qbo-token")))
        .map(|(_, text)| text.as_str().unwrap_or_default().to_string())
        .unwrap_or_default();
    assert_eq!(token_file, OAUTH_PLACEHOLDER, "log: {log}");
    for (path, text) in files.as_object().into_iter().flatten() {
        if path.contains("session-keychain") {
            assert_eq!(text, KEYCHAIN_PLACEHOLDER, "{path}; log: {log}");
        }
    }

    // The connector's server: placeholders, the broker's proxy and its CA.
    let environ = launched.read("connector-environ");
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
        Some(STATIC_PLACEHOLDER)
    );
    let proxy = variable("HTTPS_PROXY").unwrap_or_else(|| panic!("no HTTPS_PROXY; log: {log}"));
    assert!(
        proxy.starts_with("http://ah-session:") && proxy.contains("@10.0.2.2:"),
        "the broker through the sandbox's uplink, with the session's proxy secret: {proxy}"
    );
    let ca = variable("SSL_CERT_FILE").expect("SSL_CERT_FILE");
    assert_eq!(variable("NODE_EXTRA_CA_CERTS").as_ref(), Some(&ca));
    assert_eq!(variable("CURL_CA_BUNDLE").as_ref(), Some(&ca));

    // No secret, in any encoding, anywhere the session could read.
    let scanned: Vec<(&str, Vec<u8>)> = vec![
        ("the agent's environment", launched.read("agent-env.json")),
        ("the connector's /proc/self/environ", environ.clone()),
        (
            "the injected files and session keychain",
            launched.read("injected-files.json"),
        ),
        ("the MCP configuration", launched.read("mcp-config.json")),
        (
            "the connector's call results",
            launched.read("connector-calls.json"),
        ),
        ("the MCP routes", launched.read("mcp-routes.json")),
    ];
    for (what, bytes) in &scanned {
        for secret in EVERY_SECRET {
            assert!(
                !leaks(bytes, secret),
                "{secret} leaked into {what}; log: {log}"
            );
        }
    }

    // The read-only call reached the API with the real secrets, through the
    // broker: the mock is reachable from the sandbox only directly (the SDS10
    // carry), and a direct call carries the placeholder.
    let calls = launched.json("connector-calls.json");
    assert_eq!(calls["ledger"][0], 200, "{calls}; log: {log}");
    assert_eq!(calls["quickbooks"][0], 200, "{calls}; log: {log}");
    let requests = launched.mock.requests();
    let authorization = |target: &str| {
        requests
            .iter()
            .filter(|request| request.target == target)
            .filter_map(|request| request.authorization.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        authorization("/v1/balance"),
        vec![format!("Bearer {STATIC_KEY}")],
        "log: {log}"
    );
    assert_eq!(
        authorization("/v3/company/9130/query"),
        vec![format!("Bearer {ACCESS_TOKEN}")],
        "log: {log}"
    );
    for request in &requests {
        assert!(
            !leaks(&request.raw, REFRESH_TOKEN),
            "the refresh token never leaves the broker"
        );
    }
    let routes = launched.json("mcp-routes.json");
    note(&launched.log, &format!("MCP route taken: {routes}"));
}

/// Department SaaS Connectors M7d: a process in the sandbox that ignores
/// `HTTPS_PROXY` and calls the SaaS host directly sends what the sandbox
/// holds, the placeholder, which the mock records; the secret is never sent
/// on that route.
#[test]
fn the_sandbox_calling_the_saas_host_directly_gets_only_the_placeholder() {
    let launched = launch("the_sandbox_calling_the_saas_host_directly_gets_only_the_placeholder");
    let log = launched.log.display().to_string();
    let direct = String::from_utf8_lossy(&launched.read("direct.txt")).to_string();
    assert!(
        direct.starts_with("HTTP/1.1 200"),
        "the direct call reached the mock: {direct}; log: {log}"
    );
    let direct_requests: Vec<Recorded> = launched
        .mock
        .requests()
        .into_iter()
        .filter(|request| request.target == "/v1/direct")
        .collect();
    assert_eq!(direct_requests.len(), 1, "log: {log}");
    assert_eq!(
        direct_requests[0].authorization.as_deref(),
        Some(format!("Bearer {STATIC_PLACEHOLDER}").as_str()),
        "log: {log}"
    );
    for secret in EVERY_SECRET {
        assert!(
            !leaks(&direct_requests[0].raw, secret),
            "{secret} on the direct route; log: {log}"
        );
    }
}
