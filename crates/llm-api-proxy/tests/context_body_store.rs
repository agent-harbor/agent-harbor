// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The in-memory store of the latest request bodies and the bound on them
//! (`just test-rust-package llm-api-proxy context_body_store`;
//! `specs/LLM-Request-Capture.md` LRC-AREQ4, "Where it is computed, and what
//! is held"; milestone M4 of
//! `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`).
//!
//! No mocks: the real [`BodyStore`] with the production bounds (16 MiB per
//! body, 256 MiB per proxy, 2 hours idle) and the real [`ContextHolder`] that
//! answers from it, over valid captured-shape requests. The "nothing is
//! written" test runs the scenario in a child process of this test binary with
//! a fresh `TMPDIR`, `HOME` and working directory and its logs (every level,
//! on standard error) captured, and looks for the body's needles in all of
//! them; it also runs a child that writes a needle to a log line on purpose, to
//! show the check would have caught it. The proxy's metrics exposition and
//! state directory are checked against the same needles in the end-to-end test
//! with the real `serve-remote` process
//! (`crates/ah-cli/tests/remote_llm_proxy_e2e.rs`), since the store has none
//! of its own.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ah_process_output::ReliableOutput;
use llm_api_proxy::context_breakdown::store::{
    BODY_MAX_BYTES, CompletedRequest, IDLE_TTL, PROXY_BYTES_MAX,
};
use llm_api_proxy::context_breakdown::{
    BodyStore, ContextAsk, ContextFailure, ContextHolder, HoldCompleted, Unavailable,
};

/// A valid Anthropic Messages request of exactly `size` bytes: a short
/// system prompt, one tool, and a user message padded to the size.
fn request_of(size: usize, marker: &str) -> Vec<u8> {
    let head = format!(
        "{{\"model\":\"claude-sonnet-4-5\",\"max_tokens\":1,\"system\":\"s\",\"tools\":[{{\"name\":\"Read\"}}],\"messages\":[{{\"role\":\"user\",\"content\":\"{marker}"
    );
    let tail = "\"}]}";
    let pad = size.checked_sub(head.len() + tail.len()).expect("size fits the request");
    let mut body = Vec::with_capacity(size);
    body.extend_from_slice(head.as_bytes());
    body.resize(head.len() + pad, b'x');
    body.extend_from_slice(tail.as_bytes());
    assert_eq!(body.len(), size);
    body
}

fn completed<'a>(request_id: &'a str, body: &'a [u8]) -> CompletedRequest<'a> {
    CompletedRequest {
        request_id,
        body,
        path: "/v1/messages",
        user_agent: "claude-cli/2.1.312",
        model: "claude-sonnet-4-5",
        usage: ah_llm_cost::usage::UsageBreakdown {
            uncached_input: 3,
            cache_read: 1000,
            ..Default::default()
        },
        completed_at_ms: 1_000,
        context_window_tokens: None,
    }
}

fn record(request_id: &str) -> ah_rest_api_contract::SessionLlmUsageEvent {
    let raw =
        serde_json::json!({"input_tokens": 3, "cache_read_input_tokens": 1000, "output_tokens": 5})
            .to_string();
    ah_llm_usage::usage_event(
        &ah_llm_usage::CapturedUsage {
            request_id: request_id.as_bytes(),
            role: b"main",
            model: b"claude-sonnet-4-5",
            raw_usage_json: raw.as_bytes(),
            input_tokens: 3,
            output_tokens: 5,
            session_id: b"ses-1",
            completed_at_ns: 2_000_000_000,
            ..Default::default()
        },
        ah_llm_usage::UsageSource::RemoteProxy,
    )
}

fn hold(holder: &ContextHolder, session: &str, request_id: &str, body: &[u8]) -> bool {
    holder.hold_completed(&HoldCompleted {
        session,
        record: &record(request_id),
        body,
        path: "/v1/messages",
        user_agent: "claude-cli/2.1.312",
    })
}

async fn ask(
    holder: &ContextHolder,
    session: &str,
    request_id: Option<&str>,
    refresh: bool,
) -> Result<ah_llm_cost::context_breakdown::ContextBreakdown, ContextFailure> {
    holder
        .answer(&ContextAsk {
            session: session.to_string(),
            ah_session_id: "ses-1".into(),
            request_id: request_id.map(str::to_string),
            refresh,
        })
        .await
}

// ---------------------------------------------------------------------------
// The two bodies of a session
// ---------------------------------------------------------------------------

#[test]
fn context_body_store_keeps_at_most_two_bodies_per_session_the_latest_completed_and_the_one_in_flight()
 {
    let store = BodyStore::new();
    let (a, b, c, d) = (
        request_of(1000, "a"),
        request_of(2000, "b"),
        request_of(3000, "c"),
        request_of(4000, "d"),
    );
    let t = Instant::now();

    store.begin_at("s", &a, t);
    assert_eq!(store.held_bytes(), 1000, "the request in flight");
    // Its usage completes: the in-flight copy is promoted, not copied again.
    assert!(store.complete_at("s", completed("req_a", &a), t));
    assert_eq!(store.held_bytes(), 1000, "one copy of the latest");
    assert_eq!(store.latest_at("s", t).expect("a body").request_id, "req_a");

    store.begin_at("s", &b, t);
    assert_eq!(
        store.held_bytes(),
        3000,
        "the latest and the one in flight: two bodies"
    );
    assert!(store.complete_at("s", completed("req_b", &b), t));
    assert_eq!(store.held_bytes(), 2000, "the earlier latest is dropped");
    assert_eq!(store.latest_at("s", t).expect("a body").request_id, "req_b");

    // A newer request in flight replaces the earlier in-flight one: still two.
    store.begin_at("s", &c, t);
    store.begin_at("s", &d, t);
    assert_eq!(store.held_bytes(), 2000 + 4000);
    // A request whose body is not the one in flight is held from its own bytes.
    assert!(store.complete_at("s", completed("req_c", &c), t));
    assert_eq!(store.held_bytes(), 3000 + 4000);
    assert_eq!(store.latest_at("s", t).expect("a body").request_id, "req_c");
}

#[test]
fn context_body_store_a_body_over_16_mib_is_not_held_and_answers_too_large() {
    let store = BodyStore::new();
    let t = Instant::now();
    let fine = request_of(1000, "fine");
    assert!(store.complete_at("s", completed("req_1", &fine), t));
    let huge = request_of(BODY_MAX_BYTES + 1, "huge");
    store.begin_at("s", &huge, t);
    assert_eq!(
        store.held_bytes(),
        1000,
        "an over-cap body in flight is not held"
    );
    // The newest completed request is the too large one: the earlier one is not
    // served in its place (the viewer would read the wrong request).
    assert!(!store.complete_at("s", completed("req_2", &huge), t));
    assert_eq!(store.latest_at("s", t).unwrap_err(), Unavailable::TooLarge);
    assert_eq!(store.held_bytes(), 0);
    // A body of exactly the cap is held.
    let exact = request_of(BODY_MAX_BYTES, "exact");
    assert!(store.complete_at("s", completed("req_3", &exact), t));
    assert_eq!(store.held_bytes(), BODY_MAX_BYTES);
    assert!(store.latest_at("s", t).is_ok());
}

// ---------------------------------------------------------------------------
// The proxy's bound, least recently used first
// ---------------------------------------------------------------------------

#[tokio::test]
async fn context_body_store_the_257th_mib_evicts_the_oldest_session_and_the_others_still_answer() {
    let holder = ContextHolder::new();
    let mib = 1024 * 1024;
    // 256 sessions of 1 MiB fill the proxy's 256 MiB exactly.
    for index in 0..256 {
        assert!(hold(
            &holder,
            &format!("s{index}"),
            &format!("req_{index}"),
            &request_of(mib, &format!("m{index}"))
        ));
    }
    assert_eq!(holder.store().held_bytes(), PROXY_BYTES_MAX);
    assert_eq!(holder.store().sessions(), 256);
    for index in [0, 100, 255] {
        assert!(
            ask(&holder, &format!("s{index}"), None, false).await.is_ok(),
            "s{index} answers while the bound holds"
        );
    }

    // One more MiB: the least recently used session, the oldest not asked
    // about since, goes. (s0 was asked about above, so s1 is the oldest.)
    assert!(hold(&holder, "s256", "req_256", &request_of(mib, "m256")));
    assert_eq!(
        holder.store().held_bytes(),
        PROXY_BYTES_MAX,
        "the bound holds"
    );
    assert_eq!(
        ask(&holder, "s1", None, false).await.unwrap_err(),
        ContextFailure::BodyUnavailable(Unavailable::Evicted),
        "the oldest session was evicted"
    );
    for index in [0, 2, 100, 255, 256] {
        assert!(
            ask(&holder, &format!("s{index}"), None, false).await.is_ok(),
            "s{index} still answers"
        );
    }
    // The next one evicts the next oldest, never one that was just used.
    assert!(hold(&holder, "s257", "req_257", &request_of(mib, "m257")));
    assert_eq!(
        ask(&holder, "s3", None, false).await.unwrap_err(),
        ContextFailure::BodyUnavailable(Unavailable::Evicted)
    );
    assert!(
        ask(&holder, "s0", None, false).await.is_ok(),
        "s0 was used after s3, so it stays"
    );
}

#[test]
fn context_body_store_a_session_idle_for_two_hours_is_dropped() {
    let store = BodyStore::new();
    let t0 = Instant::now();
    let body = request_of(1000, "idle");
    assert!(store.complete_at("idle", completed("req_1", &body), t0));
    assert!(store.complete_at("busy", completed("req_2", &body), t0));
    // Just under two hours: both are held, and a use of `busy` restarts its
    // idle clock.
    let almost = t0 + IDLE_TTL - Duration::from_secs(1);
    assert!(
        store.latest_at("busy", almost).is_ok(),
        "a use restarts the clock"
    );
    assert_eq!(store.held_bytes(), 2000);
    // Past two hours since `idle`'s last request: it is dropped and answers
    // `evicted`; `busy` was used a second ago.
    let past = t0 + IDLE_TTL + Duration::from_secs(1);
    assert_eq!(
        store.latest_at("idle", past).unwrap_err(),
        Unavailable::Evicted,
        "two hours without a request"
    );
    assert!(store.latest_at("busy", past).is_ok());
    assert_eq!(
        store.held_bytes(),
        1000,
        "the idle session's bytes were released"
    );
    // A sweep drops what is left without a read.
    store.sweep_at(past + IDLE_TTL);
    assert_eq!(store.sessions(), 0);
    assert_eq!(store.held_bytes(), 0);
    assert_eq!(
        store.latest_at("busy", past + IDLE_TTL).unwrap_err(),
        Unavailable::Evicted
    );
}

#[tokio::test]
async fn context_body_store_ending_the_capture_session_drops_its_bodies_for_ever() {
    let holder = ContextHolder::new();
    assert!(hold(&holder, "cs", "req_1", &request_of(2000, "m")));
    holder.store().begin("cs", &request_of(3000, "in flight"));
    assert!(ask(&holder, "cs", None, false).await.is_ok());
    holder.end_session("cs");
    assert_eq!(holder.store().held_bytes(), 0);
    assert_eq!(
        ask(&holder, "cs", None, false).await.unwrap_err(),
        ContextFailure::BodyUnavailable(Unavailable::SessionEnded)
    );
    // For ever: a later ask is still `session_ended`, a session never seen is
    // `not_captured`.
    assert_eq!(
        ask(&holder, "cs", Some("req_1"), true).await.unwrap_err(),
        ContextFailure::BodyUnavailable(Unavailable::SessionEnded)
    );
    assert_eq!(
        ask(&holder, "never-seen", None, false).await.unwrap_err(),
        ContextFailure::BodyUnavailable(Unavailable::NotCaptured)
    );
}

// ---------------------------------------------------------------------------
// What the holder answers from the store
// ---------------------------------------------------------------------------

#[tokio::test]
async fn context_body_store_answers_are_cached_per_request_and_dropped_with_the_body() {
    let holder = ContextHolder::new();
    assert!(hold(&holder, "cs", "req_1", &request_of(5000, "first")));
    let first = ask(&holder, "cs", None, false).await.expect("an answer");
    assert_eq!(first.request_id, "req_1");
    tokio::time::sleep(Duration::from_millis(20)).await;
    let again = ask(&holder, "cs", Some("req_1"), false).await.expect("an answer");
    // From the cache: the counting was not redone, the answer's clock moved.
    assert_eq!(again.computed_at_ms, first.computed_at_ms);
    assert!(again.answered_at_ms > first.answered_at_ms);
    // A refresh recomputes (the first one of the minute)...
    tokio::time::sleep(Duration::from_millis(20)).await;
    let refreshed = ask(&holder, "cs", Some("req_1"), true).await.expect("an answer");
    assert!(refreshed.computed_at_ms > first.computed_at_ms);
    // ... and a second inside the minute is answered from the cache.
    tokio::time::sleep(Duration::from_millis(20)).await;
    let limited = ask(&holder, "cs", Some("req_1"), true).await.expect("an answer");
    assert_eq!(
        limited.computed_at_ms, refreshed.computed_at_ms,
        "refresh is limited to once a minute per session"
    );

    // A request other than the held one is `superseded`, naming the held one.
    assert_eq!(
        ask(&holder, "cs", Some("req_0"), false).await.unwrap_err(),
        ContextFailure::Superseded {
            latest_request_id: "req_1".into()
        }
    );
    // A newer main request replaces the body and its cache.
    assert!(hold(&holder, "cs", "req_2", &request_of(5000, "second")));
    assert_eq!(
        ask(&holder, "cs", Some("req_1"), false).await.unwrap_err(),
        ContextFailure::Superseded {
            latest_request_id: "req_2".into()
        }
    );
    let second = ask(&holder, "cs", Some("req_2"), false).await.expect("an answer");
    assert_eq!(second.request_id, "req_2");
    assert!(second.computed_at_ms >= refreshed.computed_at_ms);
}

#[tokio::test]
async fn context_body_store_only_a_main_request_with_usage_is_held() {
    let holder = ContextHolder::new();
    let body = request_of(2000, "m");
    // Other roles are not the subject of a breakdown.
    for role in ["subagent", "compaction", "auxiliary"] {
        let mut record = record("req_x");
        record.role = role.as_bytes().to_vec();
        assert!(
            !holder.hold_completed(&HoldCompleted {
                session: "cs",
                record: &record,
                body: &body,
                path: "/v1/messages",
                user_agent: "claude-cli/2.1.312",
            }),
            "{role}"
        );
    }
    // A record with no usage, and one with no request id, are not held either.
    let mut no_usage = record("req_x");
    no_usage.usage = None;
    assert!(!holder.hold_completed(&HoldCompleted {
        session: "cs",
        record: &no_usage,
        body: &body,
        path: "/v1/messages",
        user_agent: ""
    }));
    let mut anonymous = record("req_x");
    anonymous.request_id = Vec::new();
    assert!(!holder.hold_completed(&HoldCompleted {
        session: "cs",
        record: &anonymous,
        body: &body,
        path: "/v1/messages",
        user_agent: ""
    }));
    assert_eq!(holder.store().held_bytes(), 0);
    assert_eq!(
        ask(&holder, "cs", None, false).await.unwrap_err(),
        ContextFailure::BodyUnavailable(Unavailable::NotCaptured)
    );
    // A body that is not a request is held (it was a main request) and then
    // refused as unparseable when asked about.
    assert!(hold(&holder, "cs2", "req_1", b"{\"not\":\"a request\"}"));
    assert_eq!(
        ask(&holder, "cs2", None, false).await.unwrap_err(),
        ContextFailure::Unparseable
    );
    holder.hold_in_flight("cs3", b"not json at all");
    assert_eq!(
        holder.store().held_bytes(),
        19,
        "only the body of cs2; text that is not an object is not held in flight"
    );
}

// ---------------------------------------------------------------------------
// Nothing body-derived reaches a disk, a log or the process's other outputs
// ---------------------------------------------------------------------------

const CHILD_ENV: &str = "AH_CONTEXT_BODY_STORE_CHILD";
const NEEDLE_TEXT_ENV: &str = "AH_CONTEXT_BODY_STORE_TEXT_NEEDLE";
const NEEDLE_PATH_ENV: &str = "AH_CONTEXT_BODY_STORE_PATH_NEEDLE";

/// Run the scenario in a child process of this test binary and return what it
/// left behind: the files of its fresh directories and its standard streams.
struct Left {
    files: Vec<(PathBuf, Vec<u8>)>,
    streams: String,
}

fn files_under(dir: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files_under(&path, out);
        } else {
            out.push((path.clone(), std::fs::read(&path).unwrap_or_default()));
        }
    }
}

fn run_child(leak: bool, text_needle: &str, path_needle: &str) -> Left {
    let work = tempfile::tempdir().expect("a work directory");
    let tmp = work.path().join("tmp");
    let home = work.path().join("home");
    let cwd = work.path().join("cwd");
    for dir in [&tmp, &home, &cwd] {
        std::fs::create_dir_all(dir).expect("create a directory");
    }
    let output = std::process::Command::new(std::env::current_exe().expect("this test binary"))
        .args([
            "--exact",
            "context_body_store_nothing_is_written_child",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD_ENV, if leak { "leak" } else { "clean" })
        .env(NEEDLE_TEXT_ENV, text_needle)
        .env(NEEDLE_PATH_ENV, path_needle)
        .env("TMPDIR", &tmp)
        .env("HOME", &home)
        .env("RUST_LOG", "trace")
        .current_dir(&cwd)
        .reliable_output()
        .expect("run the child");
    assert!(
        output.status.success(),
        "the child failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let mut files = Vec::new();
    files_under(work.path(), &mut files);
    Left {
        files,
        streams: format!(
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    }
}

/// Where a needle shows up in what the child left.
fn findings(left: &Left, needles: &[&str]) -> Vec<String> {
    let mut found = Vec::new();
    for needle in needles {
        if left.streams.contains(needle) {
            found.push(format!("a log or output line carries `{needle}`"));
        }
        for (path, bytes) in &left.files {
            if String::from_utf8_lossy(bytes).contains(needle)
                || path.to_string_lossy().contains(needle)
            {
                found.push(format!("{} carries `{needle}`", path.display()));
            }
        }
    }
    found
}

/// The child's scenario: hold two requests carrying the needles, ask for a
/// breakdown several ways, end the session; with every log level on standard
/// error. In `leak` mode it also writes the text needle to a log line.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn context_body_store_nothing_is_written_child() {
    let Ok(mode) = std::env::var(CHILD_ENV) else {
        // Only the parent test runs this, in a child process.
        return;
    };
    let text_needle = std::env::var(NEEDLE_TEXT_ENV).expect("a text needle");
    let path_needle = std::env::var(NEEDLE_PATH_ENV).expect("a path needle");
    let _ = tracing_subscriber::fmt()
        .with_env_filter("trace")
        .with_writer(std::io::stderr)
        .try_init();

    let request = |id: &str| {
        serde_json::to_vec(&serde_json::json!({
            "model": "claude-sonnet-4-5", "max_tokens": 1, "system": "s", "tools": [{"name": "Read"}],
            "messages": [
                {"role": "user", "content": format!("please read {path_needle} {text_needle}")},
                {"role": "assistant", "content": [{"type": "tool_use", "id": id, "name": "Read", "input": {"file_path": path_needle}}]},
                {"role": "user", "content": [{"type": "tool_result", "tool_use_id": id, "content": format!("1\tlet secret = \"{text_needle}\";\n2\t")}]}
            ]
        }))
        .expect("serialise")
    };
    let holder = ContextHolder::new();
    holder.hold_in_flight("cs", &request("t1"));
    assert!(hold(&holder, "cs", "req_1", &request("t1")));
    let answer = ask(&holder, "cs", None, false).await.expect("an answer");
    let json = serde_json::to_string(&answer).expect("JSON");
    // The answer names the file and says nothing of its text.
    assert!(
        json.contains(&path_needle),
        "the file's path is what the answer is for"
    );
    assert!(
        !json.contains(&text_needle),
        "the answer carries text of the request"
    );
    let _ = ask(&holder, "cs", None, true).await;
    let _ = ask(&holder, "cs", Some("other"), false).await;
    holder.end_session("cs");
    let _ = ask(&holder, "cs", None, false).await;
    // Debug output of the store and the holder names sizes, never bodies.
    let debug = format!("{holder:?} {:?}", holder.store());
    assert!(
        !debug.contains(&text_needle) && !debug.contains(&path_needle),
        "{debug}"
    );
    if mode == "leak" {
        tracing::info!("{text_needle}");
    }
}

#[test]
fn context_body_store_nothing_derived_from_a_body_reaches_a_file_a_log_or_standard_output() {
    let suffix = format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    );
    let text_needle = format!("NEEDLE-TEXT-{suffix}");
    let path_needle = format!("/srv/needle/path-{suffix}/secret_file.rs");
    let needles = [text_needle.as_str(), path_needle.as_str(), "secret_file.rs"];

    // The honest run: the files its fresh TMPDIR, HOME and working directory
    // hold, and its logs at every level, have none of the needles. The check is
    // not vacuous: the run did log (the child's tracing output is on standard
    // error) and the holder did compute.
    let clean = run_child(false, &text_needle, &path_needle);
    assert_eq!(findings(&clean, &needles), Vec::<String>::new());
    assert!(
        clean.files.is_empty(),
        "the holder created files: {:?}",
        clean.files.iter().map(|(p, _)| p).collect::<Vec<_>>()
    );

    // The negative control: the same scenario writes the text needle to a log
    // line on purpose, and the check finds it.
    let leaking = run_child(true, &text_needle, &path_needle);
    let found = findings(&leaking, &needles);
    assert!(
        !found.is_empty(),
        "a needle written to a log line must be found"
    );
    assert!(found.iter().any(|f| f.contains(&text_needle)), "{found:?}");
}
