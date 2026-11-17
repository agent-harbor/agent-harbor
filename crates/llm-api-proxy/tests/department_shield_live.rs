// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Live shielding of connector data in the session's LLM proxy (Department
//! SaaS Connectors milestone M7f, operator decision E;
//! `specs/Department-SaaS-Connectors.md` § Outbound Secret Shielding for
//! Department Data, `specs/Outbound-Secret-Shielding.md` § Department pattern
//! registry).
//!
//! The launcher passes the union of the session's connectors'
//! `shield_patterns` to `llm-api-proxy raw-tls-mitm-launch` as
//! `--shield-department-pattern` flags. These tests run that **real proxy
//! process** around a stand-in agent and in front of a recording provider, and
//! check what the provider received and what the agent got back.
//!
//! # Stand-ins, and why
//!
//! - **The provider** is a plain-HTTP loopback server the proxy's `--route`
//!   points at. It records every request body and answers with one assistant
//!   text block naming every `[AH_TKN_…]` token it received. The claims under
//!   test are what crossed the proxy toward the provider (the leak oracle) and
//!   what the proxy did to the provider's answer, which only a recording
//!   upstream can show; no real provider is called (tests must not use real
//!   accounts, and real answers are not deterministic).
//! - **The agent** is a short Python script: it speaks TLS to the proxy's MITM
//!   listener exactly as Claude Code does under `ah agent start` (the
//!   listener named by `ANTHROPIC_BASE_URL`, the MITM CA from
//!   `NODE_EXTRA_CA_CERTS`), sends one Messages request whose `tool_result`
//!   carries the connector's data, and writes the answer's body to a file. A
//!   real agent needs a real login; the request shape, not the agent, is what
//!   the proxy acts on.
//!
//! Everything between them is production code: the launcher's flag parsing,
//! the registry resolution, the request runtime, the shared placeholder map,
//! the MITM and the response rehydrator.
//!
//! `third_party_no_store` cannot be launched by `raw-tls-mitm-launch` without
//! the out-of-uid credential broker (TPWI M18/M20), so that class is checked on
//! the components the launcher builds for it
//! (`llm_api_proxy::shielding_launch::build_shielding_components`, the function
//! the binary calls), with the trusted-local class built the same way as the
//! control.
//!
//! Each test writes its own log directory under
//! `target/test-logs/llm-api-proxy/department_shield_live/` (the proxy's
//! stdout and stderr, what the provider received, what the agent got) and
//! names it when it fails.
//!
//! @spec specs/Department-SaaS-Connectors.md
//! @spec specs/Outbound-Secret-Shielding.md

use std::io::Write as _;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_active_proxy::shield::{ShieldPattern, resolve_patterns};
use ah_config_types::session_trust::{SessionTrustClass, ThirdPartyGrantPresence};
use base64::Engine as _;
use llm_api_proxy::request_shield::ShieldDecision;
use llm_api_proxy::shielding_launch::{ShieldingLaunch, build_shielding_components};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// How long a test waits for the proxy and the stand-in agent.
const DEADLINE: Duration = Duration::from_secs(60);

/// The provider host the agent believes it is talking to.
const HOST: &str = "api.anthropic.test";

/// Invented department data, one value per pattern. The IBAN and the routing
/// number pass their checksums, the EIN has a valid campus prefix.
const IBAN: &str = "DE89370400440532013000";
const ROUTING: &str = "021000021";
const EIN: &str = "12-3456789";
const EMAIL: &str = "jane.doe@acme-customer.example";

/// An invented declared secret (the `[secret-shielding]` engine's input).
const SECRET: &str = "ah-test-declared-secret-7f3a9c2e5b";

// ---------------------------------------------------------------------------
// Per-test log directory
// ---------------------------------------------------------------------------

/// A test's log directory, kept after the run and named on failure.
struct TestLog {
    dir: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/llm-api-proxy/department_shield_live")
            .join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create the test log directory");
        let file = std::fs::File::create(dir.join("test.log")).expect("create test.log");
        Self { dir, file }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", text.as_ref());
    }

    /// Assert `held`, logging the check; a failure names the log directory.
    fn ensure(&mut self, held: bool, what: impl AsRef<str>) {
        self.line(format!(
            "[{}] {}",
            if held { "ok" } else { "FAIL" },
            what.as_ref()
        ));
        assert!(held, "{} (log: {})", what.as_ref(), self.dir.display());
    }
}

// ---------------------------------------------------------------------------
// The recording provider
// ---------------------------------------------------------------------------

/// Every `[AH_TKN_<12 hex>]` token in `text`, in order of first appearance.
fn tokens_in(text: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let bytes = text.as_bytes();
    let mut search = 0;
    while let Some(at) = text[search..].find("[AH_TKN_") {
        let start = search + at;
        let end = start + "[AH_TKN_".len() + 12 + 1;
        let shaped = end <= bytes.len()
            && bytes[end - 1] == b']'
            && bytes[start + 8..end - 1].iter().all(u8::is_ascii_hexdigit);
        if shaped {
            let token = text[start..end].to_string();
            if !found.contains(&token) {
                found.push(token);
            }
            search = end;
        } else {
            search = start + 8;
        }
    }
    found
}

/// The provider's answer to a request whose body is `body`: one assistant
/// text block naming every token the request carried.
fn provider_answer(body: &str) -> String {
    let tokens = tokens_in(body);
    json!({
        "id": "msg_department_shield",
        "type": "message",
        "role": "assistant",
        "model": "claude-fixture",
        "content": [{ "type": "text", "text": format!("Values: {}", tokens.join(" ")) }],
        "stop_reason": "end_turn",
        "usage": { "input_tokens": 10, "output_tokens": 5 }
    })
    .to_string()
}

/// A loopback HTTP/1.1 provider recording every request body.
struct Provider {
    addr: SocketAddr,
    bodies: Arc<Mutex<Vec<String>>>,
}

impl Provider {
    async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind provider");
        let addr = listener.local_addr().expect("provider address");
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&bodies);
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let recorded = Arc::clone(&recorded);
                tokio::spawn(async move {
                    let Some(body) = read_request_body(&mut stream).await else {
                        return;
                    };
                    let text = String::from_utf8_lossy(&body).into_owned();
                    let answer = provider_answer(&text);
                    recorded.lock().unwrap().push(text);
                    let response = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
                         connection: close\r\n\r\n{answer}",
                        answer.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        Self { addr, bodies }
    }

    fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn bodies(&self) -> Vec<String> {
        self.bodies.lock().unwrap().clone()
    }
}

/// Read one HTTP/1.1 request (content-length or chunked) and return its body.
async fn read_request_body(stream: &mut tokio::net::TcpStream) -> Option<Vec<u8>> {
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 16384];
    let header_end = loop {
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(pos) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break pos;
        }
    };
    let head = String::from_utf8_lossy(&buffer[..header_end]).to_ascii_lowercase();
    let mut rest = buffer[header_end + 4..].to_vec();
    if head.contains("transfer-encoding: chunked") {
        // Read until the terminating zero-length chunk, then de-chunk.
        while !rest.windows(5).any(|window| window == b"0\r\n\r\n") {
            let read = stream.read(&mut chunk).await.ok()?;
            if read == 0 {
                break;
            }
            rest.extend_from_slice(&chunk[..read]);
        }
        let mut body = Vec::new();
        let mut cursor = 0;
        loop {
            let line_end = cursor + rest[cursor..].windows(2).position(|w| w == b"\r\n")?;
            let size = usize::from_str_radix(
                std::str::from_utf8(&rest[cursor..line_end]).ok()?.trim(),
                16,
            )
            .ok()?;
            if size == 0 {
                return Some(body);
            }
            let start = line_end + 2;
            body.extend_from_slice(rest.get(start..start + size)?);
            cursor = start + size + 2;
        }
    }
    let length = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    while rest.len() < length {
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        rest.extend_from_slice(&chunk[..read]);
    }
    rest.truncate(length);
    Some(rest)
}

// ---------------------------------------------------------------------------
// The stand-in agent and the real proxy process
// ---------------------------------------------------------------------------

/// One Messages request to the MITM listener `ANTHROPIC_BASE_URL` names (TLS
/// server name and `Host` [`HOST`], the MITM CA from `NODE_EXTRA_CA_CERTS`),
/// with the body in `argv[2]`; the answer's body (de-chunked) goes to
/// `argv[1]`, or `ERROR: …` when the exchange failed.
const STAND_IN_AGENT_PY: &str = r#"
import http.client, os, socket, ssl, sys, urllib.parse
out, body_path, host = sys.argv[1], sys.argv[2], sys.argv[3]
body = open(body_path, "rb").read()
listener = urllib.parse.urlsplit(os.environ["ANTHROPIC_BASE_URL"])
context = ssl.create_default_context(cafile=os.environ["NODE_EXTRA_CA_CERTS"])
try:
    sock = socket.create_connection((listener.hostname, listener.port), timeout=30)
    tls = context.wrap_socket(sock, server_hostname=host)
    tls.sendall((
        "POST /v1/messages HTTP/1.1\r\n"
        "Host: " + host + "\r\n"
        "x-api-key: invented-fixture-key\r\n"
        "anthropic-version: 2023-06-01\r\n"
        "Content-Type: application/json\r\n"
        "Content-Length: " + str(len(body)) + "\r\n"
        "Connection: close\r\n\r\n").encode() + body)
    response = http.client.HTTPResponse(tls)
    response.begin()
    answer = response.read()
    result = ("HTTP %d\n" % response.status).encode() + answer
except Exception as error:
    result = ("ERROR: %s: %s" % (type(error).__name__, error)).encode()
with open(out + ".tmp", "wb") as f:
    f.write(result)
os.rename(out + ".tmp", out)
"#;

/// Run `raw-tls-mitm-launch` with `shield_args` around the stand-in agent
/// sending `request`; return the agent's answer (`HTTP <status>\n<body>`).
async fn run_session(
    log: &mut TestLog,
    provider: &Provider,
    shield_args: &[String],
    request: &Value,
) -> String {
    let work = log.dir.join("session");
    std::fs::create_dir_all(&work).expect("create the session directory");
    let script = work.join("stand-in-agent.py");
    std::fs::write(&script, STAND_IN_AGENT_PY).expect("write the stand-in agent");
    let body_path = work.join("request.json");
    std::fs::write(&body_path, serde_json::to_vec(request).unwrap()).expect("write the request");
    let answer_path = work.join("agent-received");
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_llm-api-proxy"));
    // The ambient Agent Harbor and provider configuration of whoever runs the
    // test must not decide anything (a grant marker would change the class).
    for (name, _) in std::env::vars_os() {
        if let Some(name) = name.to_str() {
            if ["AH_", "ANTHROPIC_", "OPENAI_", "CLAUDE"].iter().any(|p| name.starts_with(p)) {
                command.env_remove(name);
            }
        }
    }
    command
        .arg("raw-tls-mitm-launch")
        // A connect-redirect origin is required; nothing connects to it.
        .args(["--origin", "127.0.0.1:443"])
        .arg("--out-dir")
        .arg(work.join("capture"))
        .args(["--route", &format!("{HOST}={}", provider.url())])
        .args(["--child-env-template", "ANTHROPIC_BASE_URL={mitm_url}"])
        .arg("--inject-node-extra-ca")
        .args(shield_args)
        .arg("--")
        .arg("python3")
        .arg(&script)
        .arg(&answer_path)
        .arg(&body_path)
        .arg(HOST)
        .env("RUST_LOG", "info,llm_api_proxy=debug")
        .stdout(std::fs::File::create(log.dir.join("proxy.stdout")).expect("stdout file"))
        .stderr(std::fs::File::create(log.dir.join("proxy.stderr")).expect("stderr file"))
        .kill_on_drop(true);
    log.line(format!("proxy shielding flags: {shield_args:?}"));
    let mut child = command.spawn().expect("start raw-tls-mitm-launch");
    let started = Instant::now();
    let answer = loop {
        if let Ok(answer) = std::fs::read_to_string(&answer_path) {
            break answer;
        }
        if let Some(exit) = child.try_wait().expect("poll the launch") {
            let stderr = std::fs::read_to_string(log.dir.join("proxy.stderr")).unwrap_or_default();
            log.line(format!(
                "proxy exited {exit} before the agent answered: {stderr}"
            ));
            log.ensure(false, "the launch ran the agent to its answer");
        }
        if started.elapsed() > DEADLINE {
            log.ensure(false, "the stand-in agent answered within the deadline");
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    let _ = tokio::time::timeout(DEADLINE, child.wait()).await;
    log.line(format!("agent received: {answer}"));
    answer
}

/// The patterns the shipped connector `name` declares
/// (`ah-lib/extensions/<name>/extension.toml`, `[connector_policy]
/// shield_patterns`), as the launcher reads them.
fn shipped_shield_patterns(name: &str) -> Vec<String> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../ah-lib/extensions")
        .join(name)
        .join("extension.toml");
    let manifest: toml::Value =
        toml::from_str(&std::fs::read_to_string(&path).expect("read the shipped manifest"))
            .expect("parse the shipped manifest");
    manifest["connector_policy"]["shield_patterns"]
        .as_array()
        .expect("the connector declares shield_patterns")
        .iter()
        .map(|name| name.as_str().expect("a pattern name").to_string())
        .collect()
}

fn department_flags(patterns: &[ShieldPattern]) -> Vec<String> {
    patterns
        .iter()
        .flat_map(|pattern| {
            [
                "--shield-department-pattern".to_string(),
                pattern.name().to_string(),
            ]
        })
        .collect()
}

/// The leak oracle: `value` in any of the encodings a body could carry it in
/// (raw, standard and URL-safe base64, hex, URL encoding).
fn leaked_encodings(haystack: &str, value: &str) -> Vec<&'static str> {
    let encodings: [(&'static str, String); 6] = [
        ("raw", value.to_string()),
        (
            "base64",
            base64::engine::general_purpose::STANDARD.encode(value),
        ),
        (
            "base64url",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(value),
        ),
        ("hex", hex::encode(value)),
        ("HEX", hex::encode_upper(value)),
        (
            "url",
            value
                .bytes()
                .map(|b| {
                    if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                        (b as char).to_string()
                    } else {
                        format!("%{b:02X}")
                    }
                })
                .collect(),
        ),
    ];
    encodings
        .into_iter()
        .filter(|(_, encoded)| haystack.contains(encoded.as_str()))
        .map(|(name, _)| name)
        .collect()
}

/// A Messages conversation whose last turn returns a connector tool result.
fn conversation(tool_result: &str) -> Value {
    json!({
        "model": "claude-fixture",
        "max_tokens": 256,
        "messages": [
            { "role": "user", "content": "Summarise the customer's payout details." },
            { "role": "assistant", "content": [
                { "type": "tool_use", "id": "toolu_dept01", "name": "mcp__stripe__stripe_customers_get",
                  "input": { "customer": "cus_fixture" } }
            ]},
            { "role": "user", "content": [
                { "type": "tool_result", "tool_use_id": "toolu_dept01", "content": tool_result }
            ]}
        ]
    })
}

// ---------------------------------------------------------------------------
// The tests
// ---------------------------------------------------------------------------

/// **M7f named test.** The real proxy process, configured with the patterns of
/// a finance launch (`--with stripe-finance --with mercury-brex-treasury`, the
/// shipped manifests: stripe-finance alone declares no `tax_id_ein_ssn`, so
/// the EIN comes from the treasury connector's list). A conversation whose
/// tool result carries an IBAN, a routing number, an EIN and a CRM email
/// reaches the provider with `[AH_TKN_…]` tokens only, under the leak oracle;
/// the provider (vacuity guard) received four distinct tokens, one per value;
/// and in this trusted-local session its answer naming the tokens reaches the
/// agent with the original values.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_connector_tool_results_are_tokenized_before_the_provider_sees_them() {
    let mut log =
        TestLog::new("e2e_connector_tool_results_are_tokenized_before_the_provider_sees_them");
    let mut names = shipped_shield_patterns("stripe-finance");
    names.extend(shipped_shield_patterns("mercury-brex-treasury"));
    let patterns = resolve_patterns(&names).expect("the shipped patterns are in the registry");
    log.line(format!(
        "union of the connectors' patterns: {names:?} -> {patterns:?}"
    ));

    let provider = Provider::start().await;
    let tool_result = format!(
        "{{\"customer\":\"cus_fixture\",\"payout_account\":{{\"iban\":\"{IBAN}\"}},\
         \"routing\":\"bank routing {ROUTING}\",\"tax\":\"EIN {EIN}\",\
         \"contact\":\"reach {EMAIL} for remittance\"}}"
    );
    let answer = run_session(
        &mut log,
        &provider,
        &department_flags(&patterns),
        &conversation(&tool_result),
    )
    .await;

    let bodies = provider.bodies();
    log.line(format!("provider received: {bodies:?}"));
    log.ensure(bodies.len() == 1, "the provider received the one request");
    let sent = &bodies[0];
    for (label, value) in [
        ("IBAN", IBAN),
        ("routing", ROUTING),
        ("EIN", EIN),
        ("email", EMAIL),
    ] {
        let leaks = leaked_encodings(sent, value);
        log.ensure(
            leaks.is_empty(),
            format!("the {label} reached the provider in no encoding (leaked as {leaks:?})"),
        );
    }
    // Vacuity guard: the tool result reached the provider, tokenized, one
    // distinct token per value.
    let tokens = tokens_in(sent);
    log.ensure(
        tokens.len() == 4,
        format!("the provider received four distinct tokens: {tokens:?}"),
    );
    log.ensure(
        sent.contains("cus_fixture") && sent.contains("remittance"),
        "the rest of the tool result reached the provider unchanged",
    );

    // Trusted-local: the provider's answer names the tokens; the agent gets
    // the values.
    log.ensure(
        answer.starts_with("HTTP 200\n"),
        "the agent got the provider's answer",
    );
    let body: Value =
        serde_json::from_str(answer.trim_start_matches("HTTP 200\n")).expect("a JSON answer");
    let text = body["content"][0]["text"].as_str().unwrap_or_default();
    for (label, value) in [
        ("IBAN", IBAN),
        ("routing", ROUTING),
        ("EIN", EIN),
        ("email", EMAIL),
    ] {
        log.ensure(
            text.contains(value),
            format!("the agent received the {label} restored"),
        );
    }
    log.ensure(
        tokens_in(text).is_empty(),
        "no token is left in what the agent received",
    );
}

/// **M7f named test.** One request carries a declared secret (the
/// `[secret-shielding]` engine) and an IBAN (a connector's department
/// pattern). In a trusted-local session the one response rehydrator restores
/// both tokens, through the real proxy process; in a `third_party_no_store`
/// session the components the launcher builds tokenize both on the request
/// and have no rehydrator, so neither is restored, while the trusted-local
/// components built by the same function restore both (control).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn department_and_secret_tokens_share_one_rehydrator() {
    let mut log = TestLog::new("department_and_secret_tokens_share_one_rehydrator");
    let iban_only = vec![ShieldPattern::Iban];
    let tool_result = format!("db password {SECRET}; payout IBAN {IBAN}");

    // ---- trusted-local, the real proxy process ----
    let provider = Provider::start().await;
    let mut flags = vec![
        "--secret-shield-mode".to_string(),
        "on".to_string(),
        "--shield-secret".to_string(),
        SECRET.to_string(),
    ];
    flags.extend(department_flags(&iban_only));
    let answer = run_session(&mut log, &provider, &flags, &conversation(&tool_result)).await;
    let bodies = provider.bodies();
    log.line(format!("provider received: {bodies:?}"));
    log.ensure(bodies.len() == 1, "the provider received the one request");
    for (label, value) in [("secret", SECRET), ("IBAN", IBAN)] {
        log.ensure(
            leaked_encodings(&bodies[0], value).is_empty(),
            format!("the {label} did not reach the provider"),
        );
    }
    let sent_tokens = tokens_in(&bodies[0]);
    log.ensure(
        sent_tokens.len() == 2,
        format!("one token for the secret and one for the IBAN: {sent_tokens:?}"),
    );
    let body: Value =
        serde_json::from_str(answer.trim_start_matches("HTTP 200\n")).expect("a JSON answer");
    let text = body["content"][0]["text"].as_str().unwrap_or_default().to_string();
    log.ensure(
        text.contains(SECRET) && text.contains(IBAN) && tokens_in(&text).is_empty(),
        format!("the one rehydrator restored both kinds of token: {text}"),
    );

    // ---- both classes, the components the launcher builds ----
    let launch = ShieldingLaunch {
        mode: Some("on".to_string()),
        secrets: vec![SECRET.to_string()],
        department_patterns: iban_only.clone(),
        ..Default::default()
    };
    let request = serde_json::to_vec(&conversation(&tool_result)).unwrap();
    for (label, presence) in [
        ("trusted-local", ThirdPartyGrantPresence::Absent),
        ("third-party-no-store", ThirdPartyGrantPresence::Present),
    ] {
        let class = SessionTrustClass::for_session(presence);
        let components = build_shielding_components(&launch, &class)
            .unwrap_or_else(|| panic!("{label}: shielding is active"));
        let shielded = match components.request_shield_runtime.shield_outbound(&request) {
            ShieldDecision::Forward { bytes, .. } => String::from_utf8(bytes).unwrap(),
            ShieldDecision::Blocked { reason } => panic!("{label}: blocked: {reason}"),
        };
        let tokens = tokens_in(&shielded);
        log.line(format!("{label}: request tokens {tokens:?}"));
        log.ensure(
            !shielded.contains(SECRET) && !shielded.contains(IBAN) && tokens.len() == 2,
            format!("{label}: the request side tokenized both, whatever the class"),
        );
        let provider_text = format!("Values: {}", tokens.join(" "));
        match (&components.response_rehydrator, presence) {
            (Some(rehydrator), ThirdPartyGrantPresence::Absent) => {
                let (restored, outcome) = rehydrator.rehydrate_bytes(provider_text.as_bytes());
                let restored = String::from_utf8(restored).unwrap();
                log.line(format!("{label}: restored {restored}"));
                log.ensure(
                    restored.contains(SECRET)
                        && restored.contains(IBAN)
                        && outcome.total_occurrences() == 2,
                    format!("{label}: the one rehydrator restores both"),
                );
            }
            (None, ThirdPartyGrantPresence::Present) => {
                log.ensure(
                    class.trusted_local().is_none(),
                    format!("{label}: there is no rehydrator, so neither token is restored"),
                );
            }
            (rehydrator, _) => log.ensure(
                false,
                format!(
                    "{label}: a rehydrator exists exactly for trusted-local (has one: {})",
                    rehydrator.is_some()
                ),
            ),
        }
    }
}

/// The department scan is fail-closed whatever `--secret-shield-mode` says:
/// with only department patterns configured the runtime is active and
/// `strict`, and a body it cannot scan (not JSON, nested deeper than the
/// walk's bound) is blocked rather than forwarded.
#[test]
fn department_patterns_fail_closed_on_an_unscannable_body() {
    let mut log = TestLog::new("department_patterns_fail_closed_on_an_unscannable_body");
    let class = SessionTrustClass::for_session(ThirdPartyGrantPresence::Absent);
    let components = build_shielding_components(
        &ShieldingLaunch {
            department_patterns: vec![ShieldPattern::Iban],
            ..Default::default()
        },
        &class,
    )
    .expect("department patterns alone activate shielding");
    let runtime = &components.request_shield_runtime;
    log.ensure(
        runtime.mode() == ah_config_types::secret_shielding::SecretShieldMode::Strict,
        "department patterns make the session strict",
    );
    // Deeper than the 128-level bound of both the JSON parser and the walk.
    let deep_body = format!("{}\"x\"{}", "[".repeat(200), "]".repeat(200));
    for (label, body) in [
        ("not JSON", format!("IBAN {IBAN}").into_bytes()),
        ("too deep", deep_body.into_bytes()),
    ] {
        let decision = runtime.shield_outbound(&body);
        log.line(format!("{label}: {decision:?}"));
        log.ensure(
            matches!(decision, ShieldDecision::Blocked { .. }),
            format!("{label}: blocked, not forwarded"),
        );
    }
    let fine = format!("{{\"text\":\"IBAN {IBAN}\"}}");
    log.ensure(
        matches!(
            runtime.shield_outbound(fine.as_bytes()),
            ShieldDecision::Forward { department, .. } if department.count(ShieldPattern::Iban) == 1
        ),
        "control: a scannable body is forwarded, tokenized",
    );
}

/// A body over the department scan bound (`MAX_SHIELD_INPUT_BYTES`, 8 MiB) is
/// blocked when department patterns are active, even though it is valid JSON
/// carrying a value the walk would tokenize: it is never parsed, so connector
/// data inside it cannot be sent unscanned. A body exactly at the bound is
/// scanned and forwarded tokenized (the boundary control).
#[test]
fn department_patterns_block_a_body_over_8_mib() {
    use ah_active_proxy::shield::MAX_SHIELD_INPUT_BYTES;

    let mut log = TestLog::new("department_patterns_block_a_body_over_8_mib");
    let class = SessionTrustClass::for_session(ThirdPartyGrantPresence::Absent);
    let components = build_shielding_components(
        &ShieldingLaunch {
            department_patterns: vec![ShieldPattern::Iban],
            ..Default::default()
        },
        &class,
    )
    .expect("department patterns alone activate shielding");
    let runtime = &components.request_shield_runtime;
    log.ensure(
        MAX_SHIELD_INPUT_BYTES == 8 * 1024 * 1024,
        "the department scan bound is 8 MiB",
    );
    // A JSON body of exactly `len` bytes whose one string carries an IBAN,
    // padded with spaces (which no detector claims).
    let body_of = |len: usize| -> Vec<u8> {
        let prefix = format!("{{\"text\":\"IBAN {IBAN} ");
        let suffix = "\"}";
        let pad = len - prefix.len() - suffix.len();
        let body = format!("{prefix}{}{suffix}", " ".repeat(pad));
        assert_eq!(body.len(), len);
        body.into_bytes()
    };

    let over = body_of(MAX_SHIELD_INPUT_BYTES + 1);
    match runtime.shield_outbound(&over) {
        ShieldDecision::Blocked { reason } => {
            log.line(format!("over the bound: blocked: {reason}"));
            log.ensure(
                reason.contains("shield_input_too_large"),
                "the reason names the bound",
            );
        }
        ShieldDecision::Forward { bytes, .. } => log.ensure(
            false,
            format!(
                "over the bound: forwarded {} bytes (IBAN in cleartext: {})",
                bytes.len(),
                String::from_utf8_lossy(&bytes).contains(IBAN)
            ),
        ),
    }

    let at = body_of(MAX_SHIELD_INPUT_BYTES);
    match runtime.shield_outbound(&at) {
        ShieldDecision::Forward {
            bytes, department, ..
        } => {
            let forwarded = String::from_utf8(bytes).unwrap();
            log.line(format!(
                "at the bound: forwarded, {} IBAN token(s)",
                department.count(ShieldPattern::Iban)
            ));
            log.ensure(
                department.count(ShieldPattern::Iban) == 1 && !forwarded.contains(IBAN),
                "control: a body at the bound is scanned and forwarded tokenized",
            );
        }
        ShieldDecision::Blocked { reason } => log.ensure(
            false,
            format!("control: a body at the bound was blocked: {reason}"),
        ),
    }
}
