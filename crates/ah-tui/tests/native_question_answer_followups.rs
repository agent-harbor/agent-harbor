// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Exercises the public recorder pipe, real vt100 parsing, and keystroke
//! delivery. Only the PTY writer is a memory sink: no live provider is needed
//! to reproduce local cursor movement or an agent that ignores an answer.
use ah_agents::native_tui_question::ScreenSize;
use ah_scenario_format::agent_question::QuestionAgent;
use ah_tui::native_tui_question_pipe::RecorderQuestionPipe;
use std::io::Write;
use std::sync::{Arc, Mutex};

const CODEX_FRAME: &[u8] =
    b"Which auth method?\r\n\r\n  1. JWT (Recommended)\r\n\xe2\x80\xba 2. Session cookies\r\n";

type Sink = Arc<Mutex<Vec<u8>>>;
type Writer = Arc<Mutex<Option<Box<dyn Write + Send>>>>;
fn shared_writer(log: &TestLog) -> (Writer, Sink) {
    let sink = Arc::new(Mutex::new(Vec::new()));
    struct SinkWriter(Sink, std::fs::File);
    impl Write for SinkWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            writeln!(self.1, "Injected keystrokes: {bytes:?}")?;
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let writer: Box<dyn Write + Send> = Box::new(SinkWriter(
        Arc::clone(&sink),
        std::fs::OpenOptions::new().append(true).open(&log.0).unwrap(),
    ));
    (Arc::new(Mutex::new(Some(writer))), sink)
}

struct TestLog(std::path::PathBuf);
impl TestLog {
    fn record(&self, message: impl std::fmt::Debug) {
        writeln!(
            std::fs::OpenOptions::new().append(true).open(&self.0).unwrap(),
            "{message:?}"
        )
        .unwrap();
    }
    fn observe(&self, pipe: &mut RecorderQuestionPipe, bytes: &[u8]) {
        self.record(String::from_utf8_lossy(bytes));
        pipe.observe(bytes);
    }
    fn settle(
        &self,
        pipe: &mut RecorderQuestionPipe,
    ) -> Vec<ah_rest_api_contract::types::SessionEvent> {
        let events = pipe.on_settled();
        self.record(&events);
        events
    }
    fn deliver(&self, pipe: &mut RecorderQuestionPipe, answer: &str) -> bool {
        let delivered = pipe.deliver_answer(answer);
        self.record((answer, delivered));
        delivered
    }
    fn new(name: &str) -> Self {
        let mut file = tempfile::Builder::new().prefix(name).suffix(".log").tempfile().unwrap();
        writeln!(
            file,
            "{name}\nInput frame: {}",
            String::from_utf8_lossy(CODEX_FRAME)
        )
        .unwrap();
        Self(file.keep().unwrap().1)
    }
}
impl Drop for TestLog {
    // A failing test's only pointer to its log; tests report on stderr.
    #[allow(clippy::disallowed_methods)]
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!(
                "log={} ({} bytes)",
                self.0.display(),
                std::fs::metadata(&self.0).unwrap().len()
            );
        }
    }
}

#[test]
fn human_answer_uses_latest_terminal_focus() {
    let log = TestLog::new("human_answer_uses_latest_terminal_focus");
    let (writer, sink) = shared_writer(&log);
    let mut pipe = RecorderQuestionPipe::new(
        QuestionAgent::Codex,
        writer,
        false,
        "focus",
        ScreenSize::default(),
    );
    log.observe(&mut pipe, CODEX_FRAME);
    assert_eq!(log.settle(&mut pipe).len(), 2);
    log.observe(&mut pipe, b"\x1b[2J\x1b[HWhich auth method?\r\n\r\n\xe2\x80\xba 1. JWT (Recommended)\r\n  2. Session cookies\r\n");
    assert!(log.settle(&mut pipe).is_empty());
    assert!(log.deliver(&mut pipe, "JWT (Recommended)"));
    assert_eq!(*sink.lock().unwrap(), b"\r");
}

#[test]
fn human_answer_rejects_an_option_scrolled_out_of_view() {
    let log = TestLog::new("human_answer_rejects_an_option_scrolled_out_of_view");
    let (writer, sink) = shared_writer(&log);
    let mut pipe = RecorderQuestionPipe::new(
        QuestionAgent::Codex,
        writer,
        false,
        "scroll",
        ScreenSize::default(),
    );
    log.observe(&mut pipe, CODEX_FRAME);
    assert_eq!(log.settle(&mut pipe).len(), 2);
    log.observe(
        &mut pipe,
        b"\x1b[2J\x1b[HWhich auth method?\r\n\r\n\xe2\x80\xba 2. Session cookies\r\n  3. Other\r\n",
    );
    assert!(log.settle(&mut pipe).is_empty());
    assert!(!log.deliver(&mut pipe, "JWT (Recommended)"));
    assert!(pipe.is_parked());
    assert!(sink.lock().unwrap().is_empty());
}

#[test]
fn human_answer_timeout_keeps_the_same_question_retryable() {
    let log = TestLog::new("human_answer_timeout_keeps_the_same_question_retryable");
    let (writer, _) = shared_writer(&log);
    let mut pipe = RecorderQuestionPipe::new(
        QuestionAgent::Codex,
        writer,
        false,
        "timeout",
        ScreenSize::default(),
    );
    log.observe(&mut pipe, CODEX_FRAME);
    assert_eq!(log.settle(&mut pipe).len(), 2);
    assert!(log.deliver(&mut pipe, "JWT (Recommended)"));
    std::thread::sleep(std::time::Duration::from_millis(3100));
    assert!(log.settle(&mut pipe).is_empty());
    assert!(
        pipe.is_parked(),
        "an unconfirmed POST must remain retryable"
    );
    assert!(
        log.settle(&mut pipe).is_empty(),
        "no duplicate question on retry"
    );
    assert!(log.deliver(&mut pipe, "JWT (Recommended)"));
}

#[test]
fn duplicate_answer_during_confirmation_preserves_the_park() {
    let log = TestLog::new("duplicate_answer_during_confirmation_preserves_the_park");
    let (writer, sink) = shared_writer(&log);
    let mut pipe = RecorderQuestionPipe::new(
        QuestionAgent::Codex,
        writer,
        false,
        "duplicate",
        ScreenSize::default(),
    );
    log.observe(&mut pipe, CODEX_FRAME);
    assert_eq!(log.settle(&mut pipe).len(), 2);
    assert!(log.deliver(&mut pipe, "JWT (Recommended)"));
    let first = sink.lock().unwrap().clone();
    assert!(!log.deliver(&mut pipe, "Session cookies"));
    assert!(pipe.is_parked());
    assert_eq!(*sink.lock().unwrap(), first);
}
