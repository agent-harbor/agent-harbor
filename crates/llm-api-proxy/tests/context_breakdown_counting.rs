// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The offline tokenizers of the context breakdown, end to end through the
//! holder (`just test-rust-package llm-api-proxy context_breakdown_counting`;
//! `specs/LLM-Request-Capture.md` LRC-AREQ4, "Counting"; milestone M4 of
//! `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`).
//!
//! No mocks. The tokenizers are the real ones (tiktoken-rs's embedded
//! encodings, the vendored legacy Claude vocabulary), the requests are the
//! captured ones (`crates/ah-llm-cost/tests/fixtures/context-requests/`), and
//! the holder is the proxy's own. The expected token counts are **not** this
//! code's output: they were produced by the reference implementations, so a
//! bug here cannot make them agree.
//!
//! - OpenAI: Python `tiktoken` 0.x (`encoding.encode(text,
//!   disallowed_special=())`) for `cl100k_base` and `o200k_base`, and
//!   `tiktoken.encoding_for_model` for the model-to-encoding table;
//! - Claude: `countTokens` of the npm package `@anthropic-ai/tokenizer` 0.0.4
//!   itself (the vocabulary this build vendors), run in Node.
//!
//! The sandbox test runs the counting in a process whose network namespace
//! has no route (`unshare --user --map-root-user --net`), with a decoy
//! listener on the loopback standing for every provider host; the one thing it
//! stands in for is the provider, which is the point of the test.

use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ah_llm_cost::context_breakdown::{CharsOverFour, CountingMethod, CountingReason, TokenCounter};
// Used only by the Linux network-namespace sandbox test below; unconditional,
// it fails clippy's `unused_imports` on every other host.
#[cfg(target_os = "linux")]
use ah_process_output::ReliableOutput;
use llm_api_proxy::context_breakdown::tokenizers::{
    ClaudeLegacyBpe, Family, Tokenizers, family_of,
};
use llm_api_proxy::context_breakdown::{ContextAsk, ContextHolder, HoldCompleted};

fn fixture(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../ah-llm-cost/tests/fixtures/context-requests")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

const CLAUDE_FIXTURE: &str = "claude-code-2.1.312-sdk-tools-turn4.json";
const CODEX_FIXTURE: &str = "codex-0.165.0-exec-command-turn4.json";

/// A usage record of a completed `main` request, as the proxy builds it.
fn main_record(
    request_id: &str,
    model: &str,
    input: u64,
    cache_read: u64,
) -> ah_rest_api_contract::SessionLlmUsageEvent {
    let raw = serde_json::json!({
        "input_tokens": input, "cache_read_input_tokens": cache_read,
        "cache_creation_input_tokens": 0, "output_tokens": 50
    })
    .to_string();
    ah_llm_usage::usage_event(
        &ah_llm_usage::CapturedUsage {
            request_id: request_id.as_bytes(),
            role: b"main",
            model: model.as_bytes(),
            raw_usage_json: raw.as_bytes(),
            input_tokens: input,
            output_tokens: 50,
            session_id: b"ses-1",
            started_at_ns: 1_000_000_000,
            completed_at_ns: 2_000_000_000,
            ..Default::default()
        },
        ah_llm_usage::UsageSource::RemoteProxy,
    )
}

fn hold(
    holder: &ContextHolder,
    session: &str,
    model: &str,
    body: &[u8],
    path: &str,
    user_agent: &str,
) {
    let record = main_record("req_1", model, 3, 21_054);
    assert!(holder.hold_completed(&HoldCompleted {
        session,
        record: &record,
        body,
        path,
        user_agent,
    }));
}

async fn answer(
    holder: &ContextHolder,
    session: &str,
) -> ah_llm_cost::context_breakdown::ContextBreakdown {
    holder
        .answer(&ContextAsk {
            session: session.to_string(),
            ah_session_id: "ses-1".to_string(),
            request_id: None,
            refresh: false,
        })
        .await
        .unwrap_or_else(|failure| panic!("an answer, got {failure:?}"))
}

// ---------------------------------------------------------------------------
// OpenAI: tiktoken, locally
// ---------------------------------------------------------------------------

/// `(text, cl100k_base, o200k_base)` token counts from Python `tiktoken`.
const OPENAI_PUBLISHED: [(&str, u64, u64); 9] = [
    ("tiktoken is great!", 6, 6),
    ("hello world", 2, 2),
    ("Hello, world!", 4, 4),
    ("fn main() { println!(\"hi\"); }", 9, 9),
    ("Привет, мир! 你好，世界 こんにちは", 16, 11),
    ("The quick brown fox jumps over the lazy dog.", 10, 10),
    ("   \n\n  indented  line", 6, 6),
    ("<|endoftext|> inside text", 9, 9),
    ("émoji 😀 test", 5, 5),
];

#[test]
fn counting_openai_models_are_counted_with_the_encoding_of_their_model() {
    let tokenizers = Tokenizers::new();
    // Python `tiktoken.encoding_for_model`: gpt-5, gpt-4o, gpt-4.1, o3 and
    // o4-mini are o200k_base; gpt-4 and gpt-3.5-turbo are cl100k_base.
    for (model, o200k) in [
        ("gpt-5", true),
        ("gpt-4o", true),
        ("gpt-4.1", true),
        ("o3", true),
        ("o4-mini", true),
        ("gpt-4", false),
        ("gpt-3.5-turbo", false),
    ] {
        let chosen = tokenizers.choose(model);
        assert_eq!(chosen.method, CountingMethod::Tiktoken, "{model}");
        assert_eq!(chosen.reason, CountingReason::Ok, "{model}");
        for (text, cl100k_count, o200k_count) in OPENAI_PUBLISHED {
            let expected = if o200k { o200k_count } else { cl100k_count };
            assert_eq!(chosen.counter.count(text), expected, "{model}: {text:?}");
        }
    }
    // A provider-prefixed id names its model.
    let chosen = tokenizers.choose("openai/gpt-5");
    assert_eq!(chosen.method, CountingMethod::Tiktoken);
    // The two encodings really differ on the multilingual string (16 vs 11),
    // so the model's encoding, not any encoding, was used.
    assert_ne!(
        tokenizers.choose("gpt-4").counter.count(OPENAI_PUBLISHED[4].0),
        tokenizers.choose("gpt-5").counter.count(OPENAI_PUBLISHED[4].0)
    );
}

#[test]
fn counting_a_model_newer_than_the_pinned_tiktoken_table_is_estimated_not_refused() {
    let tokenizers = Tokenizers::new();
    for model in ["gpt-9-ultra", "o5-mini", "codex-future"] {
        // `codex-future` matches the crate's own `codex-mini` prefix? it does
        // not: only `codex-mini` is in the table.
        let chosen = tokenizers.choose(model);
        assert_eq!(family_of(model), Family::OpenAi, "{model}");
        assert_eq!(chosen.method, CountingMethod::Estimated, "{model}");
        assert_eq!(chosen.reason, CountingReason::UnsupportedModel, "{model}");
        assert_eq!(
            chosen.counter.count("abcdefgh"),
            2,
            "the scaled estimate: characters over four"
        );
    }
}

// ---------------------------------------------------------------------------
// Claude: the legacy BPE
// ---------------------------------------------------------------------------

/// `(text, count)` from `countTokens` of `@anthropic-ai/tokenizer` 0.0.4.
const CLAUDE_PUBLISHED: [(&str, u64); 12] = [
    ("", 0),
    ("hello world", 2),
    ("Hello, world!", 4),
    ("tiktoken is great!", 6),
    ("The quick brown fox jumps over the lazy dog.", 10),
    ("fn main() { println!(\"hi\"); }", 11),
    ("café naïve ＡＢＣ ①", 7),
    ("   \n\n  indented  line", 5),
    ("Привет, мир! 你好，世界 こんにちは", 21),
    ("<EOT> inside text", 3),
    ("A\tB\r\nC", 6),
    ("ﬁne ﬂow ½ ² ㎏", 7),
];

#[test]
fn counting_claude_models_use_the_legacy_bpe_and_are_always_proportional_estimates() {
    let tokenizers = Tokenizers::new();
    for model in [
        "claude-sonnet-4-5",
        "claude-opus-5-5",
        "claude-sonnet-4-5[1m]",
        "anthropic.claude-3-5-sonnet",
        "us.anthropic.claude-opus-4",
    ] {
        let chosen = tokenizers.choose(model);
        assert_eq!(family_of(model), Family::Claude, "{model}");
        assert_eq!(chosen.method, CountingMethod::ClaudeLegacyBpe, "{model}");
        // Never exact for a Claude model.
        assert_eq!(chosen.reason, CountingReason::Proportional, "{model}");
        for (text, expected) in CLAUDE_PUBLISHED {
            assert_eq!(chosen.counter.count(text), expected, "{model}: {text:?}");
        }
    }
}

#[test]
fn counting_a_malformed_claude_vocabulary_is_an_error_not_a_panic() {
    assert!(ClaudeLegacyBpe::from_json(b"not json").is_err());
    assert!(
        ClaudeLegacyBpe::from_json(
            b"{\"bpe_ranks\": \"! x\", \"special_tokens\": {}, \"pat_str\": \"a\"}"
        )
        .is_err()
    );
    assert!(
        ClaudeLegacyBpe::from_json(
            b"{\"bpe_ranks\": \"? 0 YQ==\", \"special_tokens\": {}, \"pat_str\": \"a\"}"
        )
        .is_err()
    );
    // A repeated token would make the decoder shorter than the encoder.
    assert!(
        ClaudeLegacyBpe::from_json(
            b"{\"bpe_ranks\": \"! 0 YQ== YQ==\", \"special_tokens\": {}, \"pat_str\": \"a\"}"
        )
        .is_err()
    );
    // A tiny valid one reads.
    let tiny = ClaudeLegacyBpe::from_json(b"{\"bpe_ranks\": \"! 0 YQ== Yg==\", \"special_tokens\": {\"<S>\": 5}, \"pat_str\": \"[ab]\"}")
        .expect("a valid vocabulary");
    assert_eq!(tiny.count("ab"), 2);
}

// ---------------------------------------------------------------------------
// Gemini and everything else: the scaled estimate
// ---------------------------------------------------------------------------

#[test]
fn counting_gemini_and_unknown_families_use_the_scaled_estimate() {
    let tokenizers = Tokenizers::new();
    for model in [
        "gemini-2.5-pro",
        "models/gemini-2.5-flash",
        "gemini-3-ultra",
        "llama-3.3-70b",
        "qwen3-coder",
        "fake-model",
    ] {
        let chosen = tokenizers.choose(model);
        // No Gemma tokenizer is bundled (operator decision, LRC-AREQ4), so
        // Gemini is `no_tokenizer`, like any other family without one.
        assert_eq!(chosen.method, CountingMethod::Estimated, "{model}");
        assert_eq!(chosen.reason, CountingReason::NoTokenizer, "{model}");
        assert_eq!(
            chosen.counter.count("abcdefghi"),
            3,
            "{model}: characters over four, rounded up"
        );
        assert_eq!(chosen.counter.count(""), 0);
    }
}

// ---------------------------------------------------------------------------
// Through the holder: three families, three proportions, one sum
// ---------------------------------------------------------------------------

#[tokio::test]
async fn counting_the_same_request_under_three_families_gives_three_proportions_and_the_providers_sum()
 {
    let body = fixture(CLAUDE_FIXTURE);
    let holder = ContextHolder::new();
    let mut proportions: Vec<(String, Vec<u64>)> = Vec::new();
    for (model, method, reason) in [
        ("claude-sonnet-4-5", "claude-legacy-bpe", "proportional"),
        ("gpt-5", "tiktoken", "ok"),
        ("gemini-2.5-pro", "estimated", "no_tokenizer"),
    ] {
        let session = format!("cs-{model}");
        hold(
            &holder,
            &session,
            model,
            &body,
            "/v1/messages",
            "claude-cli/2.1.312 (external, sdk-cli)",
        );
        let answer = answer(&holder, &session).await;
        let json = serde_json::to_value(&answer).expect("JSON");
        assert_eq!(json["counting"]["method"], method, "{model}");
        assert_eq!(json["counting"]["reason"], reason, "{model}");
        // The provider's total is the authority, whatever counted.
        assert_eq!(answer.prompt.tokens, 21_057, "{model}");
        assert_eq!(
            answer.parts.iter().map(|p| p.tokens).sum::<u64>(),
            21_057,
            "{model}"
        );
        // `estimated` is false only under tiktoken.
        assert_eq!(answer.counting.estimated, model != "gpt-5", "{model}");
        assert_eq!(
            answer.parts.iter().all(|p| p.estimated),
            model != "gpt-5",
            "{model}"
        );
        proportions.push((
            model.to_string(),
            answer.parts.iter().map(|p| p.tokens).collect(),
        ));
    }
    // Three tokenizers give three different per-part proportions of the same
    // request (the guard against a counter that ignores the model).
    assert_ne!(proportions[0].1, proportions[1].1, "{proportions:?}");
    assert_ne!(proportions[1].1, proportions[2].1, "{proportions:?}");
    assert_ne!(proportions[0].1, proportions[2].1, "{proportions:?}");
}

#[tokio::test]
async fn counting_a_codex_request_with_an_openai_model_is_exact_and_names_its_files() {
    let holder = ContextHolder::new();
    let record = {
        let raw = serde_json::json!({
            "input_tokens": 5_100, "input_tokens_details": {"cached_tokens": 5_000}, "output_tokens": 30
        })
        .to_string();
        ah_llm_usage::usage_event(
            &ah_llm_usage::CapturedUsage {
                request_id: b"resp_1",
                role: b"main",
                model: b"gpt-5",
                raw_usage_json: raw.as_bytes(),
                input_tokens: 5_100,
                output_tokens: 30,
                session_id: b"ses-1",
                completed_at_ns: 2_000_000_000,
                ..Default::default()
            },
            ah_llm_usage::UsageSource::RemoteProxy,
        )
    };
    let body = fixture(CODEX_FIXTURE);
    assert!(holder.hold_completed(&HoldCompleted {
        session: "cs-codex",
        record: &record,
        body: &body,
        path: "/v1/responses",
        user_agent: "codex_exec/0.165.0 (NixOS 26.5.0; x86_64) tmux-256color (codex_exec; 0.165.0)",
    }));
    let answer = answer(&holder, "cs-codex").await;
    assert!(!answer.counting.estimated);
    assert_eq!(answer.parts.iter().map(|p| p.tokens).sum::<u64>(), 5_100);
    // The extractor of the agent named by its user agent ran: `sed -n
    // '10,40p' src/a.rs` is lines 10-40 and the AGENTS.md instructions are
    // a memory file.
    let a = answer.files.iter().find(|f| f.path == "src/a.rs").expect("src/a.rs");
    let ranges: Vec<(u32, u32)> =
        a.ranges.as_ref().expect("ranges").iter().map(|r| (r.start, r.end)).collect();
    assert_eq!(ranges, [(1, 5), (10, 40)]);
    assert!(
        answer
            .files
            .iter()
            .any(|f| f.access == ["memory"] && f.path.ends_with("AGENTS.md"))
    );
}

// ---------------------------------------------------------------------------
// No network, ever
// ---------------------------------------------------------------------------

const SANDBOX_CHILD_ENV: &str = "AH_CONTEXT_COUNTING_SANDBOX_CHILD";

/// A counter that reaches for a provider endpoint: the negative control that
/// shows the decoy would notice.
struct CallsAProvider {
    endpoint: SocketAddr,
}

impl TokenCounter for CallsAProvider {
    fn count(&self, text: &str) -> u64 {
        // What `POST /v1/messages/count_tokens` would do: open a connection to
        // the provider (every provider host name resolves to the decoy).
        let _ = TcpStream::connect_timeout(&self.endpoint, Duration::from_secs(2));
        CharsOverFour.count(text)
    }
}

/// Bring the loopback interface of this (new) network namespace up, so a
/// decoy can listen on it: `SIOCSIFFLAGS` on `lo`.
#[cfg(target_os = "linux")]
fn bring_loopback_up() {
    // SAFETY: plain socket and ioctl calls on a local `ifreq` this function
    // owns; every return value is checked.
    unsafe {
        let socket = libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0);
        assert!(socket >= 0, "socket: {}", std::io::Error::last_os_error());
        let mut request: libc::ifreq = std::mem::zeroed();
        for (slot, byte) in request.ifr_name.iter_mut().zip(b"lo\0") {
            *slot = *byte as libc::c_char;
        }
        assert_eq!(
            libc::ioctl(socket, libc::SIOCGIFFLAGS, &mut request),
            0,
            "SIOCGIFFLAGS"
        );
        request.ifr_ifru.ifru_flags |= (libc::IFF_UP | libc::IFF_RUNNING) as libc::c_short;
        assert_eq!(
            libc::ioctl(socket, libc::SIOCSIFFLAGS, &request),
            0,
            "SIOCSIFFLAGS"
        );
        libc::close(socket);
    }
}

/// Set an environment variable of this process. `unsafe` since edition 2024
/// (the environment is process-global); the child process runs this one test,
/// so nothing reads it concurrently.
#[allow(unused_unsafe)]
fn set_env(name: &str, value: &str) {
    // SAFETY: see above.
    unsafe { std::env::set_var(name, value) };
}

/// A listener that counts the connections it accepts.
struct Decoy {
    addr: SocketAddr,
    seen: Arc<AtomicUsize>,
}

impl Decoy {
    fn bind() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind the decoy");
        listener.set_nonblocking(true).expect("nonblocking");
        let addr = listener.local_addr().expect("addr");
        let seen = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&seen);
        std::thread::spawn(move || {
            loop {
                match listener.accept() {
                    Ok(_) => {
                        counter.fetch_add(1, Ordering::SeqCst);
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => return,
                }
            }
        });
        Self { addr, seen }
    }

    fn connections(&self) -> usize {
        // Let an accept in flight land.
        std::thread::sleep(Duration::from_millis(300));
        self.seen.load(Ordering::SeqCst)
    }
}

/// Count captured requests of every family and read what the decoy saw.
async fn count_everything(decoy: &Decoy) {
    let holder = ContextHolder::new();
    let claude = fixture(CLAUDE_FIXTURE);
    let codex = fixture(CODEX_FIXTURE);
    for (model, body, path, agent) in [
        (
            "claude-sonnet-4-5",
            &claude,
            "/v1/messages",
            "claude-cli/2.1.312 (external, sdk-cli)",
        ),
        ("gpt-5", &codex, "/v1/responses", "codex_exec/0.165.0"),
        (
            "gemini-2.5-pro",
            &claude,
            "/v1/messages",
            "claude-cli/2.1.312",
        ),
        ("gpt-9-ultra", &codex, "/v1/responses", "codex_exec/0.165.0"),
    ] {
        let session = format!("cs-{model}");
        hold(&holder, &session, model, body, path, agent);
        let answer = answer(&holder, &session).await;
        assert_eq!(answer.parts.iter().map(|p| p.tokens).sum::<u64>(), 21_057);
    }
    assert_eq!(decoy.connections(), 0, "counting must not reach a provider");
}

/// The body of the sandbox test, run inside the namespace.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn counting_makes_no_network_connection_sandbox_child() {
    if std::env::var_os(SANDBOX_CHILD_ENV).is_none() {
        // Run by the parent below, inside the namespace; a plain run of this
        // test has nothing to do.
        return;
    }
    #[cfg(target_os = "linux")]
    bring_loopback_up();
    // The namespace has no route: an address outside the loopback is
    // unreachable, so a provider could not be reached even by name.
    let outside: SocketAddr = "1.1.1.1:443".parse().expect("addr");
    assert!(
        TcpStream::connect_timeout(&outside, Duration::from_secs(2)).is_err(),
        "the sandbox must have no route to the internet"
    );
    let decoy = Decoy::bind();
    // Every provider base URL and proxy variable names the decoy, as a decoy
    // listening on every provider host name would.
    for variable in [
        "HTTPS_PROXY",
        "HTTP_PROXY",
        "ALL_PROXY",
        "ANTHROPIC_BASE_URL",
        "OPENAI_BASE_URL",
        "GOOGLE_API_BASE_URL",
    ] {
        set_env(variable, &format!("http://{}", decoy.addr));
    }
    count_everything(&decoy).await;

    // The negative control: a counter that tries a provider endpoint is seen by
    // the very same decoy, so the 0 above means something.
    let guilty = CallsAProvider {
        endpoint: decoy.addr,
    };
    assert_eq!(guilty.count("abcd"), 1);
    assert!(
        decoy.connections() >= 1,
        "the decoy must notice a counter that calls a provider"
    );
}

#[test]
fn counting_makes_no_network_connection_and_the_decoy_sees_none() {
    #[cfg(not(target_os = "linux"))]
    {
        ci_skip_tracker::skip_void!("the network-less sandbox needs Linux network namespaces");
    }
    #[cfg(target_os = "linux")]
    {
        // A host that forbids unprivileged user namespaces cannot run the
        // sandbox: a recorded skip, not a pass.
        let probe = std::process::Command::new("unshare")
            .args(["--user", "--map-root-user", "--net", "true"])
            .status();
        if !probe.is_ok_and(|status| status.success()) {
            ci_skip_tracker::skip_void!(
                "unprivileged user and network namespaces are not available on this host"
            );
        }
        let exe = std::env::current_exe().expect("this test binary");
        let log = tempfile::NamedTempFile::new().expect("a log file");
        let output = std::process::Command::new("unshare")
            .args(["--user", "--map-root-user", "--net", "--"])
            .arg(&exe)
            .args([
                "--exact",
                "counting_makes_no_network_connection_sandbox_child",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(SANDBOX_CHILD_ENV, "1")
            .reliable_output()
            .expect("run the sandbox child");
        std::fs::write(
            log.path(),
            [
                output.stdout.as_slice(),
                b"\n---- stderr ----\n",
                output.stderr.as_slice(),
            ]
            .concat(),
        )
        .expect("write the log");
        assert!(
            output.status.success(),
            "the sandboxed counting failed; its output is in {} ({} bytes)",
            log.path().display(),
            std::fs::metadata(log.path()).map_or(0, |m| m.len())
        );
        // The child really ran the test (and did not filter it away).
        assert!(
            String::from_utf8_lossy(&output.stdout)
                .contains("counting_makes_no_network_connection_sandbox_child ... ok"),
            "the child did not run: {}",
            log.path().display()
        );
        // Keep the log of a passing run out of the way.
        let _ = log.close();
    }
}
