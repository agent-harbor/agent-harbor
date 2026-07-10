// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Native-TUI question-pipe wiring tests (Agent-Question-Automation M12).
//!
//! These drive a **synthetic** PTY screen through the full
//! [`PtyRunningAgent`](ah_agents::pty_running_agent::PtyRunningAgent) pipe — vt100
//! screen emulation → `recognize()` → park via the M4 seam
//! (`SessionAwaitingInput` + `SessionEvent::AgentQuestion`) → answer via the
//! deliver path → `drive()`/`keystrokes_to_bytes()` into the PTY (asserting the
//! exact injected bytes) → `confirm_landed()` on the re-read screen → resume —
//! for the free-form / single-choice / multi-choice / confirmation kinds, and the
//! `respond_to_permission` confirmation case. No real agent is launched: the
//! only mocked boundary is the raw PTY byte stream.
//!
//! @tag agent-question
//! @spec specs/Public/Agent-Question-Automation.md

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_agents::pty_running_agent::PtyRunningAgent;
use ah_core::task_manager::SessionEvent;
use ah_rest_api_contract::{SessionDeliverer, SessionEvent as ContractSessionEvent, SessionStatus};
use ah_running_agent::{RunningAgent, Session, SessionLifecycleSink};
use ah_scenario_format::agent_question::QuestionAgent;
use tokio::io::{AsyncReadExt, DuplexStream};
use tokio::sync::Mutex as TokioMutex;

// ---------------------------------------------------------------------------
// Synthetic screen frames (raw PTY bytes). `\xe2\x80\xba` = `›` (Codex cursor),
// `\xe2\x9d\xaf` = `❯` (Gemini focus cursor). `\x1b[2J\x1b[H` clears + homes the
// screen the way a TUI redraw does, so an appended frame replaces the prior one
// in the emulator.
// ---------------------------------------------------------------------------

const CLEAR: &[u8] = b"\x1b[2J\x1b[H";

/// Codex numbered single-choice; the selection cursor `›` is on option 2.
const CODEX_Q: &[u8] =
    b"Which auth method?\r\n\r\n  1. JWT (Recommended)\r\n\xe2\x80\xba 2. Session cookies\r\n\r\nPress arrows to move\r\n";

/// Codex frame after the cursor moved up onto option 1 (JWT) — the confirming
/// redraw for the single-choice answer.
const CODEX_Q_ON_JWT: &[u8] =
    b"Which auth method?\r\n\r\n\xe2\x80\xba 1. JWT (Recommended)\r\n  2. Session cookies\r\n\r\nPress arrows to move\r\n";

/// Gemini checkbox multi-choice; focus `❯` on the first (unchecked) option.
const GEMINI_Q: &[u8] =
    b"Pick features?\r\n\xe2\x9d\xaf [ ] Auth\r\n  [ ] Logging\r\n  [x] Metrics\r\n";

/// Approval-gate free-form prompt (inline, ends with `:`) — the generic consent
/// surface for the no-structured-tool agents (Copilot/Cursor/Amp).
const APPROVAL_FREEFORM_Q: &[u8] = b"Enter your name:\r\n";

/// Approval-gate confirmation prompt (`(Y)es/(N)o`).
const APPROVAL_CONFIRM_Q: &[u8] = b"Apply the changes? (Y)es/(N)o [Yes]:\r\n";

/// A settled post-answer screen with no question on it (the agent accepted the
/// answer and advanced).
const ANSWERED: &[u8] = b"Working on it...\r\n";

/// A recording [`SessionLifecycleSink`] capturing every emitted contract event.
#[derive(Default, Clone)]
struct RecordingSink {
    events: Arc<Mutex<Vec<ContractSessionEvent>>>,
    statuses: Arc<Mutex<Vec<SessionStatus>>>,
}

impl SessionLifecycleSink for RecordingSink {
    fn record_event(&self, _session_id: &str, event: ContractSessionEvent) {
        self.events.lock().unwrap().push(event);
    }
    fn persist_status(&self, _session_id: &str, status: SessionStatus) {
        self.statuses.lock().unwrap().push(status);
    }
}

impl RecordingSink {
    fn events(&self) -> Vec<ContractSessionEvent> {
        self.events.lock().unwrap().clone()
    }
    fn count<F: Fn(&ContractSessionEvent) -> bool>(&self, pred: F) -> usize {
        self.events().iter().filter(|e| pred(e)).count()
    }
}

/// Build a `new`-wrapped `PtyRunningAgent` for `agent`, with a dormant `Session`
/// (recording sink attached) wired in as the M4 park/release seam.
async fn make_pipe(agent: QuestionAgent) -> (PtyRunningAgent, DuplexStream, RecordingSink) {
    let (writer_end, reader_end) = tokio::io::duplex(4096);
    let pty = PtyRunningAgent::new("native-tui-q", Box::new(writer_end)).with_question_agent(agent);

    let sink = RecordingSink::default();
    let mut session = Session::dormant("native-tui-q");
    session.set_lifecycle_sink(Arc::new(sink.clone()));
    pty.set_session(Arc::new(TokioMutex::new(session))).await;

    (pty, reader_end, sink)
}

/// Read exactly the bytes currently buffered on the PTY reader end (the injected
/// keystrokes).
async fn read_injected(reader: &mut DuplexStream) -> Vec<u8> {
    let mut buf = vec![0u8; 256];
    let n = tokio::time::timeout(Duration::from_millis(500), reader.read(&mut buf))
        .await
        .expect("keystrokes injected in time")
        .expect("read pty");
    buf.truncate(n);
    buf
}

/// The M12 complement: full recognize → park → answer → drive → confirm → resume
/// pipe across every question kind, asserting the emitted park events and the
/// exact injected keystroke bytes.
#[tokio::test]
async fn test_native_tui_recognize_park_answer_confirm_pipe() {
    single_choice_codex().await;
    multi_choice_gemini().await;
    free_form_approval_prompt().await;
    confirmation_approval_prompt().await;
}

async fn single_choice_codex() {
    let (pty, mut reader, sink) = make_pipe(QuestionAgent::Codex).await;
    let mut events = pty.subscribe_events();

    // 1. Emulate the screen from PTY bytes and park on the recognized question.
    pty.feed_output(CODEX_Q).await;
    let recognized = pty.park_question("codex-req-1").await.expect("codex question recognized");
    assert_eq!(recognized.prompt, "Which auth method?");
    assert_eq!(
        recognized.focused_index(),
        Some(1),
        "cursor starts on option 2"
    );

    // 2. Park emits SessionAwaitingInput + AgentQuestion via the M4 seam...
    assert_eq!(
        sink.count(|e| matches!(e, ContractSessionEvent::SessionAwaitingInput(_))),
        1,
        "park must emit SessionAwaitingInput"
    );
    assert_eq!(
        sink.count(|e| matches!(e, ContractSessionEvent::AgentQuestion(_))),
        1,
        "park must emit the first-class AgentQuestion"
    );
    // ...correlated by the same request id.
    let q = sink
        .events()
        .into_iter()
        .find_map(|e| match e {
            ContractSessionEvent::AgentQuestion(q) => Some(q),
            _ => None,
        })
        .expect("AgentQuestion recorded");
    assert_eq!(String::from_utf8(q.request.clone()).unwrap(), "codex-req-1");

    // ...and the question also surfaces on the PTY event channel.
    let evt = tokio::time::timeout(Duration::from_millis(500), events.recv())
        .await
        .expect("event")
        .expect("recv");
    match evt {
        SessionEvent::AgentQuestion {
            request,
            prompt,
            options,
            ..
        } => {
            assert_eq!(request, "codex-req-1");
            assert_eq!(prompt, "Which auth method?");
            assert_eq!(options.len(), 2);
        }
        other => panic!("expected AgentQuestion, got {other:?}"),
    }

    // 3. The agent's redraw moves the cursor onto JWT (still visible); deliver
    //    the answer -> drive() Up+Enter into the PTY -> confirm_landed().
    pty.feed_output(CLEAR).await;
    pty.feed_output(CODEX_Q_ON_JWT).await;
    // Assert the exact keystroke bytes the pipe computed before injecting.
    assert_eq!(
        pty.answer_keystroke_bytes("JWT (Recommended)").await.unwrap(),
        b"\x1b[A\r".to_vec(),
        "single Up (cursor 2->1) + Enter"
    );
    let confirmed = pty
        .deliver_answer("JWT (Recommended)", SessionDeliverer::Manager)
        .await
        .expect("deliver");
    assert!(
        confirmed,
        "confirm_landed must verify the cursor landed on JWT"
    );
    assert_eq!(read_injected(&mut reader).await, b"\x1b[A\r".to_vec());

    // 4. A Manager release resumes the session (counts as a manager_resume).
    assert_eq!(
        sink.count(|e| matches!(e, ContractSessionEvent::SessionResumed(_))),
        1,
        "a confirmed answer resumes the session"
    );
    assert!(
        pty.parked_question().await.is_none(),
        "park cleared after resume"
    );
}

async fn multi_choice_gemini() {
    let (pty, mut reader, sink) = make_pipe(QuestionAgent::Gemini).await;

    pty.feed_output(GEMINI_Q).await;
    let recognized = pty.park_question("gem-req-1").await.expect("gemini question recognized");
    assert_eq!(recognized.prompt, "Pick features?");
    // The emitted contract kind is multi_choice.
    let q = sink
        .events()
        .into_iter()
        .find_map(|e| match e {
            ContractSessionEvent::AgentQuestion(q) => Some(q),
            _ => None,
        })
        .expect("AgentQuestion recorded");
    assert_eq!(
        q.kind,
        ah_rest_api_contract::types::SessionAgentQuestionKind::MultiChoice
    );

    // Toggle Auth (focused) + Logging (one Down away), then submit.
    assert_eq!(
        pty.answer_keystroke_bytes("Auth,Logging").await.unwrap(),
        b" \x1b[B \r".to_vec(),
        "Space (toggle Auth) + Down + Space (toggle Logging) + Enter"
    );

    // The agent accepts and advances off the question screen.
    pty.feed_output(CLEAR).await;
    pty.feed_output(ANSWERED).await;
    let confirmed = pty
        .deliver_answer("Auth,Logging", SessionDeliverer::Human)
        .await
        .expect("deliver");
    assert!(
        confirmed,
        "an advanced screen confirms the multi-choice answer landed"
    );
    assert_eq!(read_injected(&mut reader).await, b" \x1b[B \r".to_vec());
    assert_eq!(
        sink.count(|e| matches!(e, ContractSessionEvent::SessionResumed(_))),
        1
    );
}

async fn free_form_approval_prompt() {
    let (pty, mut reader, sink) = make_pipe(QuestionAgent::Copilot).await;

    pty.feed_output(APPROVAL_FREEFORM_Q).await;
    pty.park_question("approval-ff-1").await.expect("free-form prompt recognized");
    let q = sink
        .events()
        .into_iter()
        .find_map(|e| match e {
            ContractSessionEvent::AgentQuestion(q) => Some(q),
            _ => None,
        })
        .expect("AgentQuestion recorded");
    assert_eq!(
        q.kind,
        ah_rest_api_contract::types::SessionAgentQuestionKind::FreeForm
    );

    assert_eq!(
        pty.answer_keystroke_bytes("Alice").await.unwrap(),
        b"Alice\r".to_vec()
    );
    pty.feed_output(CLEAR).await;
    pty.feed_output(ANSWERED).await;
    let confirmed = pty.deliver_answer("Alice", SessionDeliverer::Human).await.expect("deliver");
    assert!(confirmed);
    assert_eq!(read_injected(&mut reader).await, b"Alice\r".to_vec());
    assert_eq!(
        sink.count(|e| matches!(e, ContractSessionEvent::SessionResumed(_))),
        1
    );
}

async fn confirmation_approval_prompt() {
    let (pty, mut reader, sink) = make_pipe(QuestionAgent::Cursor).await;

    pty.feed_output(APPROVAL_CONFIRM_Q).await;
    pty.park_question("approval-cf-1")
        .await
        .expect("confirmation prompt recognized");
    let q = sink
        .events()
        .into_iter()
        .find_map(|e| match e {
            ContractSessionEvent::AgentQuestion(q) => Some(q),
            _ => None,
        })
        .expect("AgentQuestion recorded");
    assert_eq!(
        q.kind,
        ah_rest_api_contract::types::SessionAgentQuestionKind::Confirmation
    );

    assert_eq!(
        pty.answer_keystroke_bytes("yes").await.unwrap(),
        b"y\r".to_vec()
    );
    pty.feed_output(CLEAR).await;
    pty.feed_output(ANSWERED).await;
    let confirmed = pty.deliver_answer("yes", SessionDeliverer::Human).await.expect("deliver");
    assert!(confirmed);
    assert_eq!(read_injected(&mut reader).await, b"y\r".to_vec());
    assert_eq!(
        sink.count(|e| matches!(e, ContractSessionEvent::SessionResumed(_))),
        1
    );
}

/// M12: `respond_to_permission` no longer returns `NotSupported`; it recognizes
/// the on-screen confirmation prompt, drives the answering keystrokes, and
/// confirms from the re-read screen — for both the allow and deny cases.
#[tokio::test]
async fn test_pty_running_agent_respond_to_permission_wired() {
    // ALLOW: respond_to_permission recognizes the on-screen confirmation prompt,
    // parks internally, drives `y`+Enter, and confirms from the agent's redraw
    // (fed asynchronously to model the real repaint after keystrokes land).
    let pty = Arc::new({
        let (writer_end, reader_end) = tokio::io::duplex(4096);
        let pty = PtyRunningAgent::new("perm", Box::new(writer_end))
            .with_question_agent(QuestionAgent::Copilot);
        (pty, TokioMutex::new(reader_end))
    });
    pty.0.feed_output(APPROVAL_CONFIRM_Q).await;
    // Model the agent's async redraw: after a brief delay clear the prompt.
    let redraw = Arc::clone(&pty);
    let feeder = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(40)).await;
        redraw.0.feed_output(CLEAR).await;
        redraw.0.feed_output(ANSWERED).await;
    });
    pty.0
        .respond_to_permission("perm-allow", true)
        .await
        .expect("allow wired, not NotSupported");
    feeder.await.unwrap();
    {
        let mut reader = pty.1.lock().await;
        assert_eq!(read_injected(&mut reader).await, b"y\r".to_vec());
    }
    assert!(
        pty.0.parked_question().await.is_none(),
        "permission answered + un-parked"
    );

    // DENY: the same prompt answered `n`.
    let pty = Arc::new({
        let (writer_end, reader_end) = tokio::io::duplex(4096);
        let pty = PtyRunningAgent::new("perm2", Box::new(writer_end))
            .with_question_agent(QuestionAgent::Copilot);
        (pty, TokioMutex::new(reader_end))
    });
    pty.0.feed_output(APPROVAL_CONFIRM_Q).await;
    let redraw = Arc::clone(&pty);
    let feeder = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(40)).await;
        redraw.0.feed_output(CLEAR).await;
        redraw.0.feed_output(ANSWERED).await;
    });
    pty.0.respond_to_permission("perm-deny", false).await.expect("deny wired");
    feeder.await.unwrap();
    {
        let mut reader = pty.1.lock().await;
        assert_eq!(read_injected(&mut reader).await, b"n\r".to_vec());
    }

    // No QuestionAgent identity -> honestly NotSupported (not a silent success).
    let (writer_end, _r) = tokio::io::duplex(64);
    let bare = PtyRunningAgent::new("bare", Box::new(writer_end));
    let err = bare.respond_to_permission("x", true).await.expect_err("must reject");
    assert!(matches!(
        err,
        ah_running_agent::RunningAgentError::NotSupported(_)
    ));
}
