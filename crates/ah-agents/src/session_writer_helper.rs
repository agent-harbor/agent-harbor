// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Running the SQLite session writers' foreign-database work in a helper
//! process (SDS3, `specs/Encrypted-Chat-History-Database.md` § "Page-level
//! encryption of the history database (SDS2, SDS3)", "Foreign opens leave the
//! daemon").
//!
//! The goose and opencode session writers parse SQLite databases they did
//! not create: [`AgentSessionWriter::trim_session_file`] reads the agent's own
//! store, and [`AgentSessionWriter::inject_message`] reads the database it is
//! handed and, for opencode, writes into it as a schema template. Both go
//! through `ah_foreign_sqlite`'s hardened opens. The history key must never
//! share a process with the parse of a foreign database (the SDS2 isolation
//! condition the `ah_foreign_sqlite::isolation` tripwire enforces), and the
//! daemon is the process that will hold it, so in the daemon these two
//! operations run in a helper process, the way the Apple Messages adapter
//! reads `chat.db` through `ah history read-apple-messages`:
//!
//! - **Located and spawned** like that helper: the running `ah` binary
//!   ([`SessionWriterHelper::current_ah`]) with the arguments
//!   [`HELPER_ARGS`] (`ah session-file writer-helper`), no inherited standard
//!   input other than the request, killed when the caller gives up.
//! - **Contract.** The request ([`WriterHelperRequest`]) is one JSON document
//!   on standard input, at most [`MAX_HELPER_REQUEST`] bytes. The answer
//!   ([`WriterHelperResponse`]) is one JSON document on standard output, at
//!   most [`MAX_HELPER_OUTPUT`] bytes: the written content, or the writer's
//!   own error message. The helper exits 0 in both cases; any other exit is
//!   the helper failing, reported with up to 4 KiB of its standard error.
//! - **Bounds.** One operation may take [`HELPER_TIMEOUT`], as one Apple
//!   Messages page may.
//! - **Errors** a writer reports come back as the same
//!   [`ah_core::Error::Generic`] message the in-process writer returns, so
//!   callers see the same errors.
//!
//! [`generate_session_file`](AgentSessionWriter::generate_session_file) stays
//! in the calling process: with the production writers it creates a fresh
//! database itself, which is not a foreign file.
//!
//! **Which process uses it.** The daemon installs the helper once at startup
//! ([`install_for_process`]); from then on every production writer set built
//! in that process ([`crate::session_writer_registry`]) routes goose and
//! opencode through [`HelperProcessSessionWriter`]. It is a process-wide
//! setting on purpose: the isolation rule is a property of the process, like
//! the tripwire's flags, and a writer set built anywhere in the daemon (the
//! branch handler, the resume machinery, a queued delivery) must not parse a
//! foreign file in it. Other processes (the CLI, the helper itself) install
//! nothing and run the writers in-process.

use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use ah_core::{
    AgentSessionWriter, AgentType, ObservedEventTimeline, Result as AhResult, SessionFileContent,
    SessionFileIdentity, SessionMetadata,
};
use base64::Engine as _;
use serde::{Deserialize, Serialize};

use crate::goose::GooseSessionWriter;
use crate::opencode_session::OpenCodeSessionWriter;

/// The arguments, after the program, that select the helper.
pub const HELPER_ARGS: [&str; 2] = ["session-file", "writer-helper"];
/// The largest request the helper reads (512 MiB).
pub const MAX_HELPER_REQUEST: usize = 512 * 1024 * 1024;
/// The largest answer the caller accepts from the helper (512 MiB).
pub const MAX_HELPER_OUTPUT: usize = 512 * 1024 * 1024;
/// How long one operation of the helper may take.
pub const HELPER_TIMEOUT: Duration = Duration::from_secs(120);
/// How much of the helper's standard error a failure report carries.
const MAX_HELPER_STDERR: u64 = 4096;
/// The MIME type of a SQLite session file (the goose and opencode writers').
const SQLITE_MIME_TYPE: &str = "application/x-sqlite3";

/// The helper program and the arguments that select it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionWriterHelper {
    /// The program (the `ah` binary).
    pub program: PathBuf,
    /// The arguments that select the helper ([`HELPER_ARGS`]).
    pub args: Vec<OsString>,
}

impl SessionWriterHelper {
    /// The running `ah` binary's helper.
    ///
    /// # Errors
    ///
    /// When the running binary's path is unknown.
    pub fn current_ah() -> std::io::Result<Self> {
        Ok(Self::with_program(std::env::current_exe()?))
    }

    /// The helper of the `ah` binary at `program`.
    pub fn with_program(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: HELPER_ARGS.iter().map(OsString::from).collect(),
        }
    }
}

static PROCESS_HELPER: OnceLock<SessionWriterHelper> = OnceLock::new();

/// Make every production writer set built in this process run the goose and
/// opencode writers' foreign-database work through `helper`. Called once by
/// the daemon at startup; a second call keeps the first helper and returns
/// `false`.
pub fn install_for_process(helper: SessionWriterHelper) -> bool {
    PROCESS_HELPER.set(helper).is_ok()
}

/// The helper this process installed, if any.
pub fn process_helper() -> Option<&'static SessionWriterHelper> {
    PROCESS_HELPER.get()
}

/// Whether `agent`'s production writer parses SQLite databases it did not
/// create, and so runs in the helper in a process that installed one.
pub fn writer_parses_foreign_sqlite(agent: &AgentType) -> bool {
    match agent {
        AgentType::Goose | AgentType::OpenCode => true,
        // The ZCode writer opens a recorded ZCode store (`trim_session_file`).
        AgentType::Zcode => cfg!(feature = "zcode"),
        _ => false,
    }
}

/// A session file's content on the wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WireContent {
    /// The bytes, base64 (standard alphabet, padded).
    pub bytes: String,
    /// The MIME type.
    pub mime_type: String,
    /// The SHA-256 hex checksum.
    pub checksum: String,
    /// The agent-native session ID, when the writer chose one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_session_id: Option<String>,
}

impl WireContent {
    /// `content` for the wire.
    pub fn of(content: &SessionFileContent) -> Self {
        Self {
            bytes: base64::engine::general_purpose::STANDARD.encode(&content.bytes),
            mime_type: content.mime_type.to_string(),
            checksum: content.checksum.clone(),
            native_session_id: content.native_session_id.clone(),
        }
    }

    /// The content this describes. Only the SQLite MIME type is accepted: it
    /// is the only one the writers that run in the helper produce.
    ///
    /// # Errors
    ///
    /// Bytes that are not base64, or another MIME type.
    pub fn into_content(self) -> Result<SessionFileContent, String> {
        if self.mime_type != SQLITE_MIME_TYPE {
            return Err(format!(
                "the session writer helper answered MIME type {:?}",
                self.mime_type
            ));
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(self.bytes.as_bytes())
            .map_err(|error| format!("the session writer helper's bytes: {error}"))?;
        Ok(SessionFileContent {
            bytes,
            mime_type: SQLITE_MIME_TYPE,
            checksum: self.checksum,
            native_session_id: self.native_session_id,
        })
    }
}

/// One operation for the helper.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "kebab-case", deny_unknown_fields)]
pub enum WriterHelperRequest {
    /// [`AgentSessionWriter::trim_session_file`].
    Trim {
        /// The writer's agent.
        agent: AgentType,
        /// The session file to trim.
        original_path: PathBuf,
        /// Keep the events before this index.
        up_to_event_index: usize,
        /// The timeline the caller passed.
        timeline: ObservedEventTimeline,
    },
    /// [`AgentSessionWriter::inject_message`], or
    /// [`AgentSessionWriter::inject_message_for`] when `session` is given.
    Inject {
        /// The writer's agent.
        agent: AgentType,
        /// The content to append to.
        content: WireContent,
        /// The user message to append.
        message: String,
        /// The session the appended turn names, when the caller gave one.
        /// Absent from the request otherwise, so a request without it is
        /// the one a helper that predates it reads.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<WireSessionIdentity>,
    },
}

/// A [`SessionFileIdentity`] on the wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WireSessionIdentity {
    /// [`SessionFileIdentity::session_id`].
    pub session_id: String,
    /// [`SessionFileIdentity::cwd`].
    pub cwd: PathBuf,
}

impl WireSessionIdentity {
    /// `session` for the wire.
    pub fn of(session: SessionFileIdentity<'_>) -> Self {
        Self {
            session_id: session.session_id.to_string(),
            cwd: session.cwd.to_path_buf(),
        }
    }

    /// The identity this describes.
    pub fn identity(&self) -> SessionFileIdentity<'_> {
        SessionFileIdentity::new(&self.session_id, &self.cwd)
    }
}

/// The helper's answer.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum WriterHelperResponse {
    /// The written content.
    Content(WireContent),
    /// The writer failed; its error message.
    Error(String),
}

/// The in-process production writer of `agent`, for the helper itself.
fn in_process_writer(agent: &AgentType) -> Result<Box<dyn AgentSessionWriter>, String> {
    match agent {
        AgentType::Goose => Ok(Box::new(GooseSessionWriter::new())),
        AgentType::OpenCode => Ok(Box::new(OpenCodeSessionWriter::new())),
        #[cfg(feature = "zcode")]
        AgentType::Zcode => Ok(Box::new(crate::zcode_session::ZcodeSessionWriter::new())),
        other => Err(format!(
            "the session writer helper has no writer for {other:?}"
        )),
    }
}

/// The message of a writer error, without the `Generic error: ` prefix its
/// display adds, so the caller can rebuild the same error.
fn writer_error_message(error: ah_core::Error) -> String {
    match error {
        ah_core::Error::Generic(message) => message,
        other => other.to_string(),
    }
}

/// Run one request in this process: what `ah session-file writer-helper`
/// does with the request it reads.
pub fn serve(request: WriterHelperRequest) -> WriterHelperResponse {
    let outcome = match request {
        WriterHelperRequest::Trim {
            agent,
            original_path,
            up_to_event_index,
            timeline,
        } => in_process_writer(&agent).and_then(|writer| {
            writer
                .trim_session_file(&original_path, up_to_event_index, &timeline)
                .map_err(writer_error_message)
        }),
        WriterHelperRequest::Inject {
            agent,
            content,
            message,
            session,
        } => in_process_writer(&agent).and_then(|writer| {
            let mut content = content.into_content()?;
            match &session {
                Some(session) => {
                    writer.inject_message_for(&mut content, &message, session.identity())
                }
                None => writer.inject_message(&mut content, &message),
            }
            .map_err(writer_error_message)?;
            Ok(content)
        }),
    };
    match outcome {
        Ok(content) => WriterHelperResponse::Content(WireContent::of(&content)),
        Err(message) => WriterHelperResponse::Error(message),
    }
}

/// Read a request from `input` (at most [`MAX_HELPER_REQUEST`] bytes), serve
/// it, and write the answer to `output`. The body of `ah session-file
/// writer-helper`.
///
/// # Errors
///
/// A request that cannot be read or parsed, or an answer that cannot be
/// written; the helper then exits non-zero.
pub fn serve_stream(input: impl Read, mut output: impl Write) -> std::io::Result<()> {
    let mut raw = Vec::new();
    input.take(MAX_HELPER_REQUEST as u64 + 1).read_to_end(&mut raw)?;
    if raw.len() > MAX_HELPER_REQUEST {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("the request is larger than {MAX_HELPER_REQUEST} bytes"),
        ));
    }
    let request: WriterHelperRequest = serde_json::from_slice(&raw)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    serde_json::to_writer(&mut output, &serve(request))?;
    output.write_all(b"\n")?;
    output.flush()
}

/// Run `request` in the helper process and return its content.
///
/// # Errors
///
/// The writer's own error, rebuilt as the same [`ah_core::Error::Generic`];
/// or a generic error when the helper cannot be started, exceeds
/// [`HELPER_TIMEOUT`] or [`MAX_HELPER_OUTPUT`], exits non-zero, or answers
/// something that does not parse.
pub fn run_in_helper(
    helper: &SessionWriterHelper,
    request: &WriterHelperRequest,
) -> AhResult<SessionFileContent> {
    let fail =
        |detail: String| ah_core::Error::generic(format!("the session writer helper {detail}"));
    let body = serde_json::to_vec(request).map_err(|error| fail(format!("request: {error}")))?;
    if body.len() > MAX_HELPER_REQUEST {
        return Err(fail(format!(
            "request is larger than {MAX_HELPER_REQUEST} bytes"
        )));
    }
    let mut command = std::process::Command::new(&helper.program);
    command
        .args(&helper.args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = ah_process_output::spawn(&mut command)
        .map_err(|error| fail(format!("did not start: {error}")))?;
    let started = Instant::now();

    let stdin = child.stdin.take();
    let writer = std::thread::spawn(move || {
        // A helper that exits early closes its end; the exit status reports it.
        if let Some(mut stdin) = stdin {
            let _ = stdin.write_all(&body);
        }
    });
    let stdout = child.stdout.take();
    let reader = std::thread::spawn(move || -> Result<Vec<u8>, String> {
        let Some(stdout) = stdout else {
            return Err("has no output".to_string());
        };
        let mut out = Vec::new();
        stdout
            .take(MAX_HELPER_OUTPUT as u64 + 1)
            .read_to_end(&mut out)
            .map_err(|error| format!("output: {error}"))?;
        if out.len() > MAX_HELPER_OUTPUT {
            return Err(format!("answer is larger than {MAX_HELPER_OUTPUT} bytes"));
        }
        Ok(out)
    });
    let stderr = child.stderr.take();
    let errors = std::thread::spawn(move || {
        let mut text = Vec::new();
        if let Some(stderr) = stderr {
            let mut limited = stderr.take(MAX_HELPER_STDERR);
            let _ = limited.read_to_end(&mut text);
            // Drain the rest so the helper never blocks on a full pipe.
            let _ = std::io::copy(&mut limited.into_inner(), &mut std::io::sink());
        }
        text
    });

    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() >= HELPER_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(fail(format!(
                    "timed out after {} seconds",
                    HELPER_TIMEOUT.as_secs()
                )));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            Err(error) => {
                let _ = child.kill();
                return Err(fail(format!("could not be waited for: {error}")));
            }
        }
    };
    let _ = writer.join();
    let output = reader
        .join()
        .unwrap_or_else(|_| Err("output reader panicked".to_string()))
        .map_err(fail)?;
    let errors = errors.join().unwrap_or_default();
    if !status.success() {
        return Err(fail(format!(
            "failed ({status}): {}",
            String::from_utf8_lossy(&errors).trim()
        )));
    }
    match serde_json::from_slice::<WriterHelperResponse>(&output)
        .map_err(|error| fail(format!("answer: {error}")))?
    {
        WriterHelperResponse::Content(content) => content.into_content().map_err(fail),
        WriterHelperResponse::Error(message) => Err(ah_core::Error::generic(message)),
    }
}

/// A production writer whose foreign-database work runs in the helper
/// process; everything else is the wrapped writer's.
pub struct HelperProcessSessionWriter {
    inner: Arc<dyn AgentSessionWriter>,
    helper: SessionWriterHelper,
}

impl HelperProcessSessionWriter {
    /// `inner`, with [`AgentSessionWriter::trim_session_file`] and
    /// [`AgentSessionWriter::inject_message`] run by `helper`.
    pub fn new(inner: Arc<dyn AgentSessionWriter>, helper: SessionWriterHelper) -> Self {
        Self { inner, helper }
    }

    /// Append the user turn `message` in the helper, naming `session` when
    /// it is given ([`AgentSessionWriter::inject_message_for`]).
    fn inject_in_helper(
        &self,
        session_content: &mut SessionFileContent,
        message: &str,
        session: Option<SessionFileIdentity<'_>>,
    ) -> AhResult<()> {
        *session_content = run_in_helper(
            &self.helper,
            &WriterHelperRequest::Inject {
                agent: self.inner.agent_type(),
                content: WireContent::of(session_content),
                message: message.to_string(),
                session: session.map(WireSessionIdentity::of),
            },
        )?;
        Ok(())
    }
}

impl AgentSessionWriter for HelperProcessSessionWriter {
    fn agent_type(&self) -> AgentType {
        self.inner.agent_type()
    }

    fn generate_session_file(
        &self,
        timeline: &ObservedEventTimeline,
        up_to_event_index: usize,
        session_metadata: &SessionMetadata,
    ) -> AhResult<SessionFileContent> {
        // Builds a fresh database in this process: not a foreign file.
        self.inner.generate_session_file(timeline, up_to_event_index, session_metadata)
    }

    fn trim_session_file(
        &self,
        original_path: &Path,
        up_to_event_index: usize,
        timeline: &ObservedEventTimeline,
    ) -> AhResult<SessionFileContent> {
        run_in_helper(
            &self.helper,
            &WriterHelperRequest::Trim {
                agent: self.inner.agent_type(),
                original_path: original_path.to_path_buf(),
                up_to_event_index,
                timeline: timeline.clone(),
            },
        )
    }

    fn inject_message(
        &self,
        session_content: &mut SessionFileContent,
        message: &str,
    ) -> AhResult<()> {
        self.inject_in_helper(session_content, message, None)
    }

    fn inject_message_for(
        &self,
        session_content: &mut SessionFileContent,
        message: &str,
        session: SessionFileIdentity<'_>,
    ) -> AhResult<()> {
        self.inject_in_helper(session_content, message, Some(session))
    }

    fn file_extension(&self) -> &'static str {
        self.inner.file_extension()
    }

    fn storage_pattern(&self, project_path: &Path) -> PathBuf {
        self.inner.storage_pattern(project_path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_sqlite_writers_run_in_the_helper() {
        assert!(writer_parses_foreign_sqlite(&AgentType::Goose));
        assert!(writer_parses_foreign_sqlite(&AgentType::OpenCode));
        assert_eq!(
            writer_parses_foreign_sqlite(&AgentType::Zcode),
            cfg!(feature = "zcode")
        );
        assert!(!writer_parses_foreign_sqlite(&AgentType::ClaudeCode));
        assert!(!writer_parses_foreign_sqlite(&AgentType::Codex));
    }

    #[test]
    fn wire_content_round_trips_and_refuses_other_mime_types() {
        let content = SessionFileContent::with_auto_checksum(vec![0, 1, 2, 255], SQLITE_MIME_TYPE)
            .with_native_session_id("ses_x");
        let back = WireContent::of(&content).into_content().expect("round trip");
        assert_eq!(back, content);
        let mut other = WireContent::of(&content);
        other.mime_type = "application/x-jsonlines".to_string();
        assert!(other.into_content().is_err());
    }

    #[test]
    fn a_writer_error_keeps_its_message() {
        let response = serve(WriterHelperRequest::Inject {
            agent: AgentType::Goose,
            content: WireContent::of(&SessionFileContent::with_auto_checksum(
                b"not a database".to_vec(),
                SQLITE_MIME_TYPE,
            )),
            message: "hi".to_string(),
            session: None,
        });
        let in_process = GooseSessionWriter::new()
            .inject_message(
                &mut SessionFileContent::with_auto_checksum(
                    b"not a database".to_vec(),
                    SQLITE_MIME_TYPE,
                ),
                "hi",
            )
            .expect_err("not a database");
        match response {
            WriterHelperResponse::Error(message) => {
                // The writers stage the bytes in a fresh temporary directory
                // per call, whose name the message carries.
                let without_temp_names = |text: &str| -> String {
                    text.split('/')
                        .map(|part| {
                            if part.starts_with(".tmp") {
                                ".tmp*"
                            } else {
                                part
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("/")
                };
                assert_eq!(
                    without_temp_names(&ah_core::Error::generic(message).to_string()),
                    without_temp_names(&in_process.to_string())
                );
            }
            other => panic!("expected an error, got {other:?}"),
        }
    }

    #[test]
    fn the_helper_refuses_an_agent_it_has_no_writer_for() {
        let response = serve(WriterHelperRequest::Inject {
            agent: AgentType::ClaudeCode,
            content: WireContent::of(&SessionFileContent::with_auto_checksum(
                Vec::new(),
                SQLITE_MIME_TYPE,
            )),
            message: "hi".to_string(),
            session: None,
        });
        assert!(matches!(response, WriterHelperResponse::Error(_)));
    }

    /// A turn injected for a session in the helper names that session, as
    /// in-process (`inject_message_for`), and a request without one is the
    /// request a helper that predates the field reads.
    #[test]
    fn the_helper_injects_for_the_session_it_is_given() {
        let timeline = {
            let metadata = SessionMetadata::new(
                "20260101_1".to_string(),
                PathBuf::from("/home/user/project"),
            );
            ObservedEventTimeline::new(AgentType::Goose, metadata)
        };
        let content = GooseSessionWriter::new()
            .generate_session_file(&timeline, 0, &timeline.session)
            .expect("generate");
        let session = SessionFileIdentity::new("20261210_1234567890", Path::new("/srv/fork"));
        let request = WriterHelperRequest::Inject {
            agent: AgentType::Goose,
            content: WireContent::of(&content),
            message: "hi".to_string(),
            session: Some(WireSessionIdentity::of(session)),
        };
        let request: WriterHelperRequest =
            serde_json::from_str(&serde_json::to_string(&request).expect("serialize"))
                .expect("round trip");
        let mut in_process = content.clone();
        GooseSessionWriter::new()
            .inject_message_for(&mut in_process, "hi", session)
            .expect("inject in process");
        match serve(request) {
            WriterHelperResponse::Content(wire) => {
                let injected = wire.into_content().expect("content");
                assert_eq!(
                    injected.native_session_id.as_deref(),
                    Some("20261210_1234567890")
                );
                assert_eq!(injected.native_session_id, in_process.native_session_id);
            }
            other => panic!("expected content, got {other:?}"),
        }

        let without = serde_json::to_value(WriterHelperRequest::Inject {
            agent: AgentType::Goose,
            content: WireContent::of(&content),
            message: "hi".to_string(),
            session: None,
        })
        .expect("serialize");
        assert!(without.get("session").is_none(), "{without}");
    }
}
