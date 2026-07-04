// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! ACP Client implementation for the REST Server.
//!
//! This module implements the `agent_client_protocol::Client` trait that enables the
//! REST Server to act as an ACP Client connecting to ACP-compatible agents (like mock-agent
//! or real LLM agents).
//!
//! # Architecture
//!
//! The REST Server has two roles:
//! 1. HTTP server for RestTaskManager clients (handled by axum routes)
//! 2. ACP Client that connects to agents and handles their requests
//!
//! This module provides the second capability - when an agent requests to read files,
//! write files, create terminals, or request permissions, this client implementation
//! handles those requests.
//!
//! # Session Isolation
//!
//! Each ACP session operates in an isolated working directory (sandbox). All file
//! operations are validated to ensure they stay within the session's workspace.
//! Terminal processes are spawned with this directory as their working directory.
//!
//! # Permission Handling
//!
//! For testing purposes, this implementation auto-approves permission requests by
//! selecting the first available option. In production, this could be extended to
//! support policy-based permission handling.
//!
//! # References
//!
//! - ACP Protocol: `resources/acp-specs/docs/protocol/overview.mdx`
//! - TestAcpClient: `tests/e2e-tests/acp-client-runs-scenario/src/client.rs`
//! - TUI ACP Client: `crates/ah-tui/src/acp_client.rs`

use agent_client_protocol as acp;
use ah_rest_api_contract::{SessionAgentQuestionKind, SessionAgentQuestionOption};
use anyhow::Result;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, RwLock, oneshot};
use tracing::{debug, error, info, warn};

/// A terminal process managed by the ACP Client.
///
/// Wraps a tokio child process and tracks its state including accumulated output,
/// exit status, and output byte limits.
struct ManagedTerminal {
    /// The underlying child process.
    /// None if the process has been killed or released.
    child: Option<Child>,

    /// Accumulated stdout/stderr output.
    output: String,

    /// Whether output has been truncated due to byte limit.
    truncated: bool,

    /// Maximum bytes of output to retain (tail of output kept).
    output_byte_limit: Option<u64>,

    /// Exit status if the process has completed.
    exit_status: Option<acp::TerminalExitStatus>,

    /// Task handle for output reader (background task that streams output).
    /// Kept to ensure it's not dropped prematurely.
    #[allow(dead_code)]
    output_reader_handle: Option<tokio::task::JoinHandle<()>>,
}

/// Configuration for the REST Server ACP Client.
#[derive(Clone, Debug)]
pub struct RestAcpClientConfig {
    /// Default working directory for sessions without explicit workspace.
    /// If None, the current directory is used.
    pub default_working_dir: Option<PathBuf>,

    /// Whether to auto-approve permission requests.
    /// When true (default for tests), the first permission option is automatically selected.
    pub auto_approve_permissions: bool,

    /// Maximum output bytes per terminal (default 10MB).
    pub default_output_byte_limit: u64,
}

impl Default for RestAcpClientConfig {
    fn default() -> Self {
        Self {
            default_working_dir: None,
            auto_approve_permissions: true, // Default to auto-approve for testing
            default_output_byte_limit: 10 * 1024 * 1024, // 10MB
        }
    }
}

/// ACP Client implementation for the REST Server.
///
/// This client handles requests from ACP agents including:
/// - File operations (read/write) scoped to session working directories
/// - Terminal operations (create, output, wait, kill, release)
/// - Permission requests (auto-approve or policy-based)
///
/// # Thread Safety
///
/// This client is designed to be shared across async tasks. Internal state is protected
/// by appropriate synchronization primitives (Mutex for terminals, RwLock for sessions).
pub struct RestAcpClient {
    /// Configuration for this client.
    config: RestAcpClientConfig,

    /// Active terminals keyed by terminal ID.
    terminals: Mutex<HashMap<String, ManagedTerminal>>,

    /// Session working directories keyed by session ID.
    /// Each session operates in an isolated directory for security.
    session_working_dirs: RwLock<HashMap<String, PathBuf>>,

    /// Counter for generating unique terminal IDs.
    next_terminal_id: AtomicU64,

    /// Counter for tracking permission requests (for logging/debugging).
    permission_request_count: AtomicU64,

    /// Notification handler for session updates.
    /// This allows the client to forward session notifications to subscribers.
    notification_handler: Mutex<Option<Arc<dyn SessionNotificationHandler + Send + Sync>>>,

    /// Optional park seam for a live **blocking question** (Agent-Question-
    /// Automation M4). When attached and auto-approval is NOT selected, a
    /// `request_permission` parks the session (via this seam) and the RPC
    /// response is held until an answer is delivered through
    /// [`RestAcpClient::answer_question`]. When absent, the client falls back to
    /// the legacy behavior (auto-approve first option or cancel).
    question_park: Mutex<Option<Arc<dyn BlockingQuestionPark>>>,

    /// Pending blocking questions keyed by request id — the release side of the
    /// park. [`RestAcpClient::answer_question`] resolves the matching sender to
    /// release the held `request_permission` RPC.
    pending_questions: Mutex<HashMap<String, oneshot::Sender<BlockingAnswer>>>,

    /// Monotonic counter used to mint unique blocking-question request ids.
    next_question_id: AtomicU64,
}

/// Handler for session notifications received from the agent.
///
/// Implementations can forward these notifications to REST clients via SSE,
/// WebSocket, or other mechanisms.
#[allow(dead_code)]
pub trait SessionNotificationHandler: Send + Sync {
    /// Called when a session notification is received from the agent.
    fn handle_notification(&self, notification: &acp::SessionNotification);
}

/// The park seam for a live **blocking question** (Agent-Question-Automation
/// M4).
///
/// When a live native/third-party agent asks a blocking question through ACP
/// `session/request_permission` and auto-approval is NOT selected, the ACP
/// client parks the session by emitting the canonical lifecycle events
/// (`SessionAwaitingInput` + `SessionEvent::AgentQuestion`, correlated by the
/// same `request_id`) and holds the RPC response until an answer is delivered.
///
/// `ah-rest-server`'s ACP client stays free of any `SessionRegistry` /
/// event-store dependency: the daemon supplies a concrete implementation that
/// resolves the `Session` and calls `Session::await_question` (which reuses the
/// existing park machinery). Tests supply a recording double.
///
/// See `specs/Public/Agent-Question-Automation.md` §"Synchronous Blocking
/// Questions vs. Async Feedback Requests".
pub trait BlockingQuestionPark: Send + Sync {
    /// Park `session_id` on the blocking `question`, correlated by `request_id`.
    /// Emits `SessionAwaitingInput` + `SessionEvent::AgentQuestion`. Returning an
    /// error means the park could not be recorded; the ACP client falls back to
    /// cancelling the request rather than holding it indefinitely.
    fn park(&self, session_id: &str, request_id: &str, question: &BlockingQuestion);
}

/// A blocking question the agent asked, derived from the ACP
/// `request_permission` options, handed to [`BlockingQuestionPark::park`].
#[derive(Debug, Clone)]
pub struct BlockingQuestion {
    /// The question kind (a permission gate is a single-choice among the offered
    /// options, or a confirmation when only allow/reject are offered).
    pub kind: SessionAgentQuestionKind,
    /// The prompt text shown to the user.
    pub prompt: String,
    /// The selectable options (the concrete ACP permission options).
    pub options: Vec<SessionAgentQuestionOption>,
}

/// The answer delivered to release a parked blocking question — the selected
/// permission option id, or a cancellation.
#[derive(Debug, Clone)]
pub enum BlockingAnswer {
    /// Select the permission option with this id (approve / choose).
    SelectOption(String),
    /// Cancel the request (deny).
    Cancel,
}

impl RestAcpClient {
    /// Create a new REST ACP Client with default configuration.
    pub fn new() -> Arc<Self> {
        Self::with_config(RestAcpClientConfig::default())
    }

    /// Create a new REST ACP Client with custom configuration.
    pub fn with_config(config: RestAcpClientConfig) -> Arc<Self> {
        Arc::new(Self {
            config,
            terminals: Mutex::new(HashMap::new()),
            session_working_dirs: RwLock::new(HashMap::new()),
            next_terminal_id: AtomicU64::new(0),
            permission_request_count: AtomicU64::new(0),
            notification_handler: Mutex::new(None),
            question_park: Mutex::new(None),
            pending_questions: Mutex::new(HashMap::new()),
            next_question_id: AtomicU64::new(0),
        })
    }

    /// Attach the [`BlockingQuestionPark`] seam. When set (and auto-approval is
    /// NOT selected), a live agent `request_permission` parks the session and
    /// holds the RPC until an answer is delivered via
    /// [`RestAcpClient::answer_question`].
    pub async fn set_question_park(&self, park: Arc<dyn BlockingQuestionPark>) {
        *self.question_park.lock().await = Some(park);
    }

    /// Release a parked blocking question by delivering its `answer`, keyed by
    /// the `request_id` that opened the wait (the id carried by the
    /// `SessionAwaitingInput` / `SessionEvent::AgentQuestion` park events). This
    /// is the answer sink the delivery path calls once `Session::deliver` has
    /// resumed the session; it resolves the held `request_permission` RPC so the
    /// real agent continues. Returns `true` if a pending question was released.
    pub async fn answer_question(&self, request_id: &str, answer: BlockingAnswer) -> bool {
        let sender = self.pending_questions.lock().await.remove(request_id);
        match sender {
            Some(sender) => sender.send(answer).is_ok(),
            None => false,
        }
    }

    /// `true` if a blocking question is currently parked for `request_id`.
    pub async fn has_pending_question(&self, request_id: &str) -> bool {
        self.pending_questions.lock().await.contains_key(request_id)
    }

    /// Test-only: install a pending-question release sender directly, standing in
    /// for the one [`RestAcpClient::request_permission`] registers when a live
    /// agent parks. Lets the blocking-question bridge tests exercise the release
    /// path without a real ACP agent holding the RPC.
    #[cfg(test)]
    pub(crate) async fn insert_pending_question_for_test(
        &self,
        request_id: &str,
        sender: oneshot::Sender<BlockingAnswer>,
    ) {
        self.pending_questions.lock().await.insert(request_id.to_string(), sender);
    }

    /// Register a working directory for a session.
    ///
    /// This must be called before the session can perform file or terminal operations.
    /// All file paths will be validated against this directory.
    ///
    /// # Arguments
    ///
    /// * `session_id` - The session identifier
    /// * `working_dir` - The directory to use as the session's workspace
    pub async fn register_session_working_dir(
        &self,
        session_id: &str,
        working_dir: PathBuf,
    ) -> Result<()> {
        // Ensure the directory exists
        if !working_dir.exists() {
            tokio::fs::create_dir_all(&working_dir).await.map_err(|e| {
                anyhow::anyhow!(
                    "Failed to create session working directory {:?}: {}",
                    working_dir,
                    e
                )
            })?;
        }

        // Canonicalize to resolve symlinks and get absolute path
        let canonical = dunce::canonicalize(&working_dir).map_err(|e| {
            anyhow::anyhow!(
                "Failed to canonicalize working directory {:?}: {}",
                working_dir,
                e
            )
        })?;

        info!(
            session_id = %session_id,
            working_dir = %canonical.display(),
            "Registered session working directory"
        );

        self.session_working_dirs
            .write()
            .await
            .insert(session_id.to_string(), canonical);
        Ok(())
    }

    /// Unregister a session's working directory.
    ///
    /// This should be called when a session ends to clean up resources.
    pub async fn unregister_session(&self, session_id: &str) {
        // Remove working directory registration
        self.session_working_dirs.write().await.remove(session_id);

        // Kill and remove any remaining terminals for this session
        let terminal_ids_to_remove: Vec<String> = {
            let terminals = self.terminals.lock().await;
            terminals
                .keys()
                .filter(|id| id.starts_with(&format!("{}-", session_id)))
                .cloned()
                .collect()
        };

        for terminal_id in terminal_ids_to_remove {
            let _ = self.kill_terminal_internal(&terminal_id).await.map_err(|e| {
                warn!(
                    "Failed to kill terminal {} during session cleanup: {}",
                    terminal_id, e
                )
            });
            self.terminals.lock().await.remove(&terminal_id);
        }

        debug!(session_id = %session_id, "Unregistered session");
    }

    /// Set a notification handler for session updates.
    #[allow(dead_code)]
    pub async fn set_notification_handler(
        &self,
        handler: Arc<dyn SessionNotificationHandler + Send + Sync>,
    ) {
        *self.notification_handler.lock().await = Some(handler);
    }

    /// Get the working directory for a session.
    ///
    /// Returns the registered working directory, or the default if none registered.
    async fn get_session_working_dir(&self, session_id: &str) -> PathBuf {
        if let Some(dir) = self.session_working_dirs.read().await.get(session_id) {
            return dir.clone();
        }

        // Fall back to config default or current directory
        self.config
            .default_working_dir
            .clone()
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
    }

    /// Validate that a path is within the session's working directory.
    ///
    /// This is a security measure to prevent path traversal attacks.
    ///
    /// # Arguments
    ///
    /// * `session_id` - The session making the request
    /// * `path` - The requested path (may be relative or absolute)
    ///
    /// # Returns
    ///
    /// The canonicalized absolute path if valid, or an error if the path escapes
    /// the session's working directory.
    async fn validate_path(&self, session_id: &str, path: &Path) -> Result<PathBuf, acp::Error> {
        let working_dir = self.get_session_working_dir(session_id).await;

        // Resolve the path relative to working directory if it's not absolute
        let resolved = if path.is_absolute() {
            path.to_path_buf()
        } else {
            working_dir.join(path)
        };

        // Canonicalize to resolve any .. or symlinks
        // Note: canonicalize requires the path to exist, so we check parent for new files
        let canonical = if resolved.exists() {
            dunce::canonicalize(&resolved).map_err(|e| {
                debug!(
                    session_id = %session_id,
                    path = %resolved.display(),
                    error = %e,
                    "Failed to canonicalize path"
                );
                acp::Error::invalid_params()
            })?
        } else {
            // For new files, canonicalize the parent and append the filename
            let parent = resolved.parent().ok_or_else(|| {
                debug!(
                    session_id = %session_id,
                    path = %resolved.display(),
                    "Path has no parent directory"
                );
                acp::Error::invalid_params()
            })?;

            // Create parent directories if they don't exist
            if !parent.exists() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    debug!(
                        session_id = %session_id,
                        path = %parent.display(),
                        error = %e,
                        "Failed to create parent directories"
                    );
                    acp::Error::internal_error()
                })?;
            }

            let canonical_parent = dunce::canonicalize(parent).map_err(|e| {
                debug!(
                    session_id = %session_id,
                    path = %parent.display(),
                    error = %e,
                    "Failed to canonicalize parent"
                );
                acp::Error::invalid_params()
            })?;

            canonical_parent.join(resolved.file_name().ok_or_else(|| {
                debug!(
                    session_id = %session_id,
                    path = %resolved.display(),
                    "Path has no filename"
                );
                acp::Error::invalid_params()
            })?)
        };

        // Canonicalize working directory for comparison
        let canonical_working_dir = dunce::canonicalize(&working_dir).map_err(|e| {
            debug!(
                session_id = %session_id,
                working_dir = %working_dir.display(),
                error = %e,
                "Failed to canonicalize working directory"
            );
            acp::Error::internal_error()
        })?;

        // Verify the path is within the working directory
        if !canonical.starts_with(&canonical_working_dir) {
            warn!(
                session_id = %session_id,
                requested_path = %canonical.display(),
                working_dir = %canonical_working_dir.display(),
                "Path traversal attempt detected"
            );
            return Err(acp::Error::invalid_params());
        }

        Ok(canonical)
    }

    /// Generate a unique terminal ID for a session.
    fn generate_terminal_id(&self, session_id: &str) -> String {
        let id = self.next_terminal_id.fetch_add(1, Ordering::SeqCst);
        format!("{}-term-{}", session_id, id)
    }

    /// Internal helper to kill a terminal process.
    async fn kill_terminal_internal(&self, terminal_id: &str) -> Result<(), acp::Error> {
        let mut terminals = self.terminals.lock().await;

        let terminal = terminals.get_mut(terminal_id).ok_or_else(|| {
            debug!(terminal_id = %terminal_id, "Terminal not found for kill");
            acp::Error::invalid_params()
        })?;

        if let Some(ref mut child) = terminal.child {
            child.kill().await.map_err(|e| {
                error!(terminal_id = %terminal_id, error = %e, "Failed to kill terminal process");
                acp::Error::internal_error()
            })?;

            // Wait briefly for the process to exit
            match tokio::time::timeout(std::time::Duration::from_millis(100), child.wait()).await {
                Ok(Ok(status)) => {
                    terminal.exit_status = Some(acp::TerminalExitStatus {
                        exit_code: status.code().map(|c| c as u32),
                        signal: Some("SIGKILL".to_string()),
                        meta: None,
                    });
                }
                _ => {
                    terminal.exit_status = Some(acp::TerminalExitStatus {
                        exit_code: None,
                        signal: Some("SIGKILL".to_string()),
                        meta: None,
                    });
                }
            }
        }

        terminal.child = None;
        Ok(())
    }
}

/// Derive a [`BlockingQuestion`] from an ACP `request_permission` request.
///
/// A permission gate is the agent-agnostic blocking-question surface for
/// approvals (Agent-Question-Automation §Per-Agent Mapping): each ACP
/// `PermissionOption` becomes a selectable option, and the `recommended` hint is
/// set on the allow options so the human-answer card can highlight the safe
/// default. Two options (one allow, one reject) reads as a `confirmation`;
/// anything richer is a `single_choice`.
fn blocking_question_from_options(args: &acp::RequestPermissionRequest) -> BlockingQuestion {
    let options: Vec<SessionAgentQuestionOption> = args
        .options
        .iter()
        .map(|opt| SessionAgentQuestionOption {
            id: Some(opt.id.0.to_string()),
            label: opt.name.clone(),
            description: None,
            preview: None,
            recommended: Some(matches!(
                opt.kind,
                acp::PermissionOptionKind::AllowOnce | acp::PermissionOptionKind::AllowAlways
            )),
        })
        .collect();

    let is_confirmation = args.options.len() == 2
        && args.options.iter().any(|o| {
            matches!(
                o.kind,
                acp::PermissionOptionKind::AllowOnce | acp::PermissionOptionKind::AllowAlways
            )
        })
        && args.options.iter().any(|o| {
            matches!(
                o.kind,
                acp::PermissionOptionKind::RejectOnce | acp::PermissionOptionKind::RejectAlways
            )
        });

    let kind = if is_confirmation {
        SessionAgentQuestionKind::Confirmation
    } else {
        SessionAgentQuestionKind::SingleChoice
    };

    BlockingQuestion {
        kind,
        prompt: format!("Permission requested for tool call {}", args.tool_call.id.0),
        options,
    }
}

impl Default for RestAcpClient {
    fn default() -> Self {
        Self {
            config: RestAcpClientConfig::default(),
            terminals: Mutex::new(HashMap::new()),
            session_working_dirs: RwLock::new(HashMap::new()),
            next_terminal_id: AtomicU64::new(0),
            permission_request_count: AtomicU64::new(0),
            notification_handler: Mutex::new(None),
            question_park: Mutex::new(None),
            pending_questions: Mutex::new(HashMap::new()),
            next_question_id: AtomicU64::new(0),
        }
    }
}

/// Implementation of the ACP Client trait.
///
/// This implements all the methods that an ACP agent can call on its client:
/// - File operations: read_text_file, write_text_file
/// - Terminal operations: create_terminal, terminal_output, wait_for_terminal_exit,
///   kill_terminal_command, release_terminal
/// - Permission handling: request_permission
/// - Notifications: session_notification, ext_method, ext_notification
#[async_trait::async_trait(?Send)]
impl acp::Client for RestAcpClient {
    /// Handle permission requests from the agent.
    ///
    /// In test mode (auto_approve_permissions = true), this automatically selects
    /// the first available permission option to allow the operation to proceed.
    ///
    /// In production mode, this could be extended to:
    /// - Check against a permission policy
    /// - Prompt the user for approval
    /// - Consult a permission database
    async fn request_permission(
        &self,
        args: acp::RequestPermissionRequest,
    ) -> Result<acp::RequestPermissionResponse, acp::Error> {
        let request_num = self.permission_request_count.fetch_add(1, Ordering::SeqCst);

        debug!(
            session_id = %args.session_id,
            tool_call_id = %args.tool_call.id.0,
            request_num = request_num,
            num_options = args.options.len(),
            "Permission request received"
        );

        // Log available options for debugging
        for option in &args.options {
            debug!(
                option_id = %option.id.0,
                option_name = %option.name,
                option_kind = ?option.kind,
                "Permission option"
            );
        }

        if self.config.auto_approve_permissions {
            // Auto-approve: select the first option (typically "allow")
            if args.options.is_empty() {
                warn!(
                    session_id = %args.session_id,
                    "Permission request with no options - cannot auto-approve"
                );
                return Err(acp::Error::invalid_params());
            }

            let selected_option = &args.options[0];
            info!(
                session_id = %args.session_id,
                tool_call_id = %args.tool_call.id.0,
                selected_option = %selected_option.id.0,
                "Auto-approved permission request"
            );

            Ok(acp::RequestPermissionResponse {
                outcome: acp::RequestPermissionOutcome::Selected {
                    option_id: selected_option.id.clone(),
                },
                meta: None,
            })
        } else {
            // Non-auto-approve mode: a live blocking question. If a park seam is
            // attached, PARK the session (Agent-Question-Automation M4) and HOLD
            // this RPC until an answer is delivered through `answer_question`
            // (wired from `Session::deliver`); otherwise fall back to cancelling.
            let park = self.question_park.lock().await.clone();
            let Some(park) = park else {
                warn!(
                    session_id = %args.session_id,
                    "Permission request cancelled - auto-approve disabled and no park seam configured"
                );
                return Ok(acp::RequestPermissionResponse {
                    outcome: acp::RequestPermissionOutcome::Cancelled,
                    meta: None,
                });
            };

            if args.options.is_empty() {
                warn!(
                    session_id = %args.session_id,
                    "Permission request with no options - cannot park a question"
                );
                return Err(acp::Error::invalid_params());
            }

            // Mint a stable request id correlating the park events with this RPC.
            let request_id = format!(
                "acp-question-{}-{}",
                args.session_id.0,
                self.next_question_id.fetch_add(1, Ordering::SeqCst)
            );

            let question = blocking_question_from_options(&args);

            // Register the release oneshot BEFORE parking, so an answer that
            // races the park still finds a waiter.
            let (tx, rx) = oneshot::channel::<BlockingAnswer>();
            self.pending_questions.lock().await.insert(request_id.clone(), tx);

            // Park the session: emit SessionAwaitingInput + SessionEvent::AgentQuestion.
            park.park(&args.session_id.0, &request_id, &question);

            info!(
                session_id = %args.session_id,
                request_id = %request_id,
                "Parked session on blocking question - holding request_permission until answered"
            );

            // HOLD the RPC until an answer is delivered (the only release).
            let answer = match rx.await {
                Ok(answer) => answer,
                Err(_) => {
                    // The sender was dropped without delivering (e.g. the session
                    // ended). Ensure the pending entry is cleared and cancel.
                    self.pending_questions.lock().await.remove(&request_id);
                    warn!(
                        session_id = %args.session_id,
                        request_id = %request_id,
                        "Blocking question released without an answer - cancelling"
                    );
                    return Ok(acp::RequestPermissionResponse {
                        outcome: acp::RequestPermissionOutcome::Cancelled,
                        meta: None,
                    });
                }
            };

            // Translate the delivered answer to the ACP response (approve /
            // deny / selected option) to release the real agent.
            let outcome = match answer {
                BlockingAnswer::SelectOption(option_id) => {
                    let selected = args
                        .options
                        .iter()
                        .find(|opt| opt.id.0.as_ref() == option_id.as_str())
                        .map(|opt| opt.id.clone())
                        .unwrap_or_else(|| args.options[0].id.clone());
                    acp::RequestPermissionOutcome::Selected {
                        option_id: selected,
                    }
                }
                BlockingAnswer::Cancel => acp::RequestPermissionOutcome::Cancelled,
            };

            info!(
                session_id = %args.session_id,
                request_id = %request_id,
                ?outcome,
                "Blocking question answered - releasing request_permission"
            );

            Ok(acp::RequestPermissionResponse {
                outcome,
                meta: None,
            })
        }
    }

    /// Read a text file from the session's workspace.
    ///
    /// The path is validated to ensure it's within the session's working directory.
    /// Supports optional line offset and limit for reading portions of large files.
    async fn read_text_file(
        &self,
        args: acp::ReadTextFileRequest,
    ) -> Result<acp::ReadTextFileResponse, acp::Error> {
        let session_id = args.session_id.0.as_ref();

        debug!(
            session_id = %session_id,
            path = %args.path.display(),
            line = ?args.line,
            limit = ?args.limit,
            "Read text file request"
        );

        // Validate the path is within the session's workspace
        let validated_path = self.validate_path(session_id, &args.path).await?;

        // Read the file content
        let content = tokio::fs::read_to_string(&validated_path).await.map_err(|e| {
            debug!(
                session_id = %session_id,
                path = %validated_path.display(),
                error = %e,
                "Failed to read file"
            );
            match e.kind() {
                std::io::ErrorKind::NotFound => acp::Error::invalid_params(),
                std::io::ErrorKind::PermissionDenied => acp::Error::invalid_params(),
                _ => acp::Error::internal_error(),
            }
        })?;

        // Apply line offset and limit if specified
        let content = if args.line.is_some() || args.limit.is_some() {
            let lines: Vec<&str> = content.lines().collect();
            let start = args.line.map(|l| l as usize).unwrap_or(0);
            let end = args.limit.map(|l| start + l as usize).unwrap_or(lines.len());

            lines
                .get(start..end.min(lines.len()))
                .map(|slice| slice.join("\n"))
                .unwrap_or_default()
        } else {
            content
        };

        debug!(
            session_id = %session_id,
            path = %validated_path.display(),
            content_len = content.len(),
            "File read successful"
        );

        Ok(acp::ReadTextFileResponse {
            content,
            meta: None,
        })
    }

    /// Write a text file to the session's workspace.
    ///
    /// The path is validated to ensure it's within the session's working directory.
    /// Parent directories are created if they don't exist.
    async fn write_text_file(
        &self,
        args: acp::WriteTextFileRequest,
    ) -> Result<acp::WriteTextFileResponse, acp::Error> {
        let session_id = args.session_id.0.as_ref();

        debug!(
            session_id = %session_id,
            path = %args.path.display(),
            content_len = args.content.len(),
            "Write text file request"
        );

        // Validate the path is within the session's workspace
        let validated_path = self.validate_path(session_id, &args.path).await?;

        // Ensure parent directory exists
        if let Some(parent) = validated_path.parent() {
            tokio::fs::create_dir_all(parent).await.map_err(|e| {
                error!(
                    session_id = %session_id,
                    path = %parent.display(),
                    error = %e,
                    "Failed to create parent directories"
                );
                acp::Error::internal_error()
            })?;
        }

        // Write the file
        tokio::fs::write(&validated_path, &args.content).await.map_err(|e| {
            error!(
                session_id = %session_id,
                path = %validated_path.display(),
                error = %e,
                "Failed to write file"
            );
            acp::Error::internal_error()
        })?;

        info!(
            session_id = %session_id,
            path = %validated_path.display(),
            content_len = args.content.len(),
            "File written successfully"
        );

        Ok(acp::WriteTextFileResponse { meta: None })
    }

    /// Create a new terminal and execute a command.
    ///
    /// The terminal runs in the session's working directory. Output is captured
    /// asynchronously and can be retrieved via terminal_output().
    async fn create_terminal(
        &self,
        args: acp::CreateTerminalRequest,
    ) -> Result<acp::CreateTerminalResponse, acp::Error> {
        let session_id = args.session_id.0.as_ref();
        let terminal_id = self.generate_terminal_id(session_id);

        debug!(
            session_id = %session_id,
            terminal_id = %terminal_id,
            command = %args.command,
            args = ?args.args,
            cwd = ?args.cwd,
            "Create terminal request"
        );

        // Determine the working directory for the command
        let working_dir = if let Some(ref cwd) = args.cwd {
            // Validate the specified cwd is within the session's workspace
            self.validate_path(session_id, cwd).await?
        } else {
            self.get_session_working_dir(session_id).await
        };

        // Build the command
        let mut cmd = Command::new(&args.command);
        cmd.args(&args.args)
            .current_dir(&working_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        // Set environment variables if provided
        for env_var in &args.env {
            cmd.env(&env_var.name, &env_var.value);
        }

        // Spawn the process
        let mut child = cmd.spawn().map_err(|e| {
            error!(
                session_id = %session_id,
                terminal_id = %terminal_id,
                command = %args.command,
                error = %e,
                "Failed to spawn terminal process"
            );
            acp::Error::internal_error()
        })?;

        info!(
            session_id = %session_id,
            terminal_id = %terminal_id,
            command = %args.command,
            pid = ?child.id(),
            "Terminal process spawned"
        );

        // Set up output capture
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        // Create shared output buffer
        let output_buffer = Arc::new(Mutex::new(String::new()));
        let output_buffer_clone = Arc::clone(&output_buffer);
        let terminal_id_clone = terminal_id.clone();

        // Spawn a task to capture output
        let output_reader_handle = tokio::task::spawn_local(async move {
            let mut combined_output = String::new();

            if let Some(stdout) = stdout {
                let reader = BufReader::new(stdout);
                let mut lines = reader.lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    combined_output.push_str(&line);
                    combined_output.push('\n');
                }
            }

            if let Some(stderr) = stderr {
                let reader = BufReader::new(stderr);
                let mut lines = reader.lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    combined_output.push_str(&line);
                    combined_output.push('\n');
                }
            }

            // Store accumulated output
            *output_buffer_clone.lock().await = combined_output;
            debug!(terminal_id = %terminal_id_clone, "Output reader completed");
        });

        // Determine output byte limit
        let output_byte_limit =
            args.output_byte_limit.or(Some(self.config.default_output_byte_limit));

        // Store the terminal
        let terminal = ManagedTerminal {
            child: Some(child),
            output: String::new(),
            truncated: false,
            output_byte_limit,
            exit_status: None,
            output_reader_handle: Some(output_reader_handle),
        };

        self.terminals.lock().await.insert(terminal_id.clone(), terminal);

        Ok(acp::CreateTerminalResponse {
            terminal_id: acp::TerminalId(Arc::from(terminal_id)),
            meta: None,
        })
    }

    /// Get output from a terminal.
    ///
    /// Returns accumulated stdout/stderr output, whether it was truncated,
    /// and the exit status if the process has completed.
    async fn terminal_output(
        &self,
        args: acp::TerminalOutputRequest,
    ) -> Result<acp::TerminalOutputResponse, acp::Error> {
        let terminal_id = args.terminal_id.0.as_ref();

        debug!(terminal_id = %terminal_id, "Terminal output request");

        let mut terminals = self.terminals.lock().await;
        let terminal = terminals.get_mut(terminal_id).ok_or_else(|| {
            debug!(terminal_id = %terminal_id, "Terminal not found");
            acp::Error::invalid_params()
        })?;

        // Check if process has exited
        if let Some(ref mut child) = terminal.child {
            match child.try_wait() {
                Ok(Some(status)) => {
                    terminal.exit_status = Some(acp::TerminalExitStatus {
                        exit_code: status.code().map(|c| c as u32),
                        signal: None,
                        meta: None,
                    });
                    terminal.child = None;
                }
                Ok(None) => {
                    // Process still running
                }
                Err(e) => {
                    warn!(terminal_id = %terminal_id, error = %e, "Error checking process status");
                }
            }
        }

        // Apply output byte limit (keep tail of output)
        let output = if let Some(limit) = terminal.output_byte_limit {
            let limit = limit as usize;
            if terminal.output.len() > limit {
                terminal.truncated = true;
                let start = terminal.output.len() - limit;
                // Find a valid UTF-8 boundary
                let mut offset = start;
                let bytes = terminal.output.as_bytes();
                while offset < bytes.len() && (bytes[offset] & 0b1100_0000) == 0b1000_0000 {
                    offset += 1;
                }
                terminal.output[offset..].to_string()
            } else {
                terminal.output.clone()
            }
        } else {
            terminal.output.clone()
        };

        Ok(acp::TerminalOutputResponse {
            output,
            truncated: terminal.truncated,
            exit_status: terminal.exit_status.clone(),
            meta: None,
        })
    }

    /// Wait for a terminal process to exit.
    ///
    /// Blocks until the process exits and returns its exit status.
    async fn wait_for_terminal_exit(
        &self,
        args: acp::WaitForTerminalExitRequest,
    ) -> Result<acp::WaitForTerminalExitResponse, acp::Error> {
        let terminal_id = args.terminal_id.0.as_ref();

        debug!(terminal_id = %terminal_id, "Wait for terminal exit request");

        // Take the child out of the terminal to wait on it
        let mut child = {
            let mut terminals = self.terminals.lock().await;
            let terminal = terminals.get_mut(terminal_id).ok_or_else(|| {
                debug!(terminal_id = %terminal_id, "Terminal not found");
                acp::Error::invalid_params()
            })?;

            // If already exited, return the cached status
            if let Some(ref status) = terminal.exit_status {
                return Ok(acp::WaitForTerminalExitResponse {
                    exit_status: status.clone(),
                    meta: None,
                });
            }

            terminal.child.take().ok_or_else(|| {
                debug!(terminal_id = %terminal_id, "Terminal has no child process");
                acp::Error::internal_error()
            })?
        };

        // Wait for the process to exit
        let status = child.wait().await.map_err(|e| {
            error!(terminal_id = %terminal_id, error = %e, "Failed to wait for process");
            acp::Error::internal_error()
        })?;

        let exit_status = acp::TerminalExitStatus {
            exit_code: status.code().map(|c| c as u32),
            signal: None,
            meta: None,
        };

        // Store the exit status
        {
            let mut terminals = self.terminals.lock().await;
            if let Some(terminal) = terminals.get_mut(terminal_id) {
                terminal.exit_status = Some(exit_status.clone());
            }
        }

        info!(
            terminal_id = %terminal_id,
            exit_code = ?exit_status.exit_code,
            "Terminal process exited"
        );

        Ok(acp::WaitForTerminalExitResponse {
            exit_status,
            meta: None,
        })
    }

    /// Send a signal to kill a terminal process.
    async fn kill_terminal_command(
        &self,
        args: acp::KillTerminalCommandRequest,
    ) -> Result<acp::KillTerminalCommandResponse, acp::Error> {
        let terminal_id = args.terminal_id.0.as_ref();

        debug!(terminal_id = %terminal_id, "Kill terminal command request");

        self.kill_terminal_internal(terminal_id).await?;

        info!(terminal_id = %terminal_id, "Terminal killed");

        Ok(acp::KillTerminalCommandResponse { meta: None })
    }

    /// Release terminal resources.
    ///
    /// Kills the process if still running and removes all terminal state.
    async fn release_terminal(
        &self,
        args: acp::ReleaseTerminalRequest,
    ) -> Result<acp::ReleaseTerminalResponse, acp::Error> {
        let terminal_id = args.terminal_id.0.as_ref();

        debug!(terminal_id = %terminal_id, "Release terminal request");

        // Kill if still running
        let _ = self.kill_terminal_internal(terminal_id).await;

        // Remove from tracking
        self.terminals.lock().await.remove(terminal_id);

        info!(terminal_id = %terminal_id, "Terminal released");

        Ok(acp::ReleaseTerminalResponse { meta: None })
    }

    /// Handle session notifications from the agent.
    ///
    /// These notifications contain session updates like tool calls, message chunks,
    /// mode changes, etc. They are forwarded to any registered notification handler.
    async fn session_notification(&self, args: acp::SessionNotification) -> Result<(), acp::Error> {
        debug!(
            session_id = %args.session_id,
            update_type = ?std::mem::discriminant(&args.update),
            "Session notification received"
        );

        // Forward to notification handler if configured
        if let Some(ref handler) = *self.notification_handler.lock().await {
            handler.handle_notification(&args);
        }

        Ok(())
    }

    /// Handle extension method calls.
    ///
    /// Currently returns method_not_found for all extension methods.
    async fn ext_method(&self, args: acp::ExtRequest) -> Result<acp::ExtResponse, acp::Error> {
        debug!(
            method = %args.method,
            "Extension method call (not supported)"
        );
        Err(acp::Error::method_not_found())
    }

    /// Handle extension notifications.
    ///
    /// Currently ignores all extension notifications.
    async fn ext_notification(&self, args: acp::ExtNotification) -> Result<(), acp::Error> {
        debug!(
            method = %args.method,
            "Extension notification (ignored)"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acp::Client; // Import the Client trait to use its methods
    use std::sync::Arc;
    use tempfile::TempDir;

    /// Create a test client with a temporary working directory.
    async fn create_test_client() -> (Arc<RestAcpClient>, TempDir) {
        let temp_dir = TempDir::new().unwrap();
        let client = RestAcpClient::with_config(RestAcpClientConfig {
            default_working_dir: Some(temp_dir.path().to_path_buf()),
            auto_approve_permissions: true,
            default_output_byte_limit: 1024,
        });

        // Register a test session
        client
            .register_session_working_dir("test-session", temp_dir.path().to_path_buf())
            .await
            .unwrap();

        (client, temp_dir)
    }

    #[tokio::test]
    async fn test_file_operations() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (client, temp_dir) = create_test_client().await;
                let session_id = acp::SessionId(Arc::from("test-session"));

                // Write a file
                let write_result = client
                    .write_text_file(acp::WriteTextFileRequest {
                        session_id: session_id.clone(),
                        path: PathBuf::from("test.txt"),
                        content: "Hello, World!".to_string(),
                        meta: None,
                    })
                    .await;
                assert!(write_result.is_ok());

                // Verify file exists
                assert!(temp_dir.path().join("test.txt").exists());

                // Read the file back
                let read_result = client
                    .read_text_file(acp::ReadTextFileRequest {
                        session_id: session_id.clone(),
                        path: PathBuf::from("test.txt"),
                        line: None,
                        limit: None,
                        meta: None,
                    })
                    .await;
                assert!(read_result.is_ok());
                assert_eq!(read_result.unwrap().content, "Hello, World!");
            })
            .await;
    }

    #[tokio::test]
    async fn test_path_traversal_prevention() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (client, _temp_dir) = create_test_client().await;
                let session_id = acp::SessionId(Arc::from("test-session"));

                // Attempt to read outside the working directory
                let result = client
                    .read_text_file(acp::ReadTextFileRequest {
                        session_id: session_id.clone(),
                        path: PathBuf::from("../../../etc/passwd"),
                        line: None,
                        limit: None,
                        meta: None,
                    })
                    .await;

                // Should fail due to path traversal
                assert!(result.is_err());
            })
            .await;
    }

    #[tokio::test]
    async fn test_permission_auto_approve() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (client, _temp_dir) = create_test_client().await;
                let session_id = acp::SessionId(Arc::from("test-session"));

                // Create a permission request with options
                let result = client
                    .request_permission(acp::RequestPermissionRequest {
                        session_id: session_id.clone(),
                        tool_call: acp::ToolCallUpdate {
                            id: acp::ToolCallId(Arc::from("test-tool-call")),
                            fields: acp::ToolCallUpdateFields::default(),
                            meta: None,
                        },
                        options: vec![
                            acp::PermissionOption {
                                id: acp::PermissionOptionId(Arc::from("allow")),
                                name: "Allow".to_string(),
                                kind: acp::PermissionOptionKind::AllowOnce,
                                meta: None,
                            },
                            acp::PermissionOption {
                                id: acp::PermissionOptionId(Arc::from("deny")),
                                name: "Deny".to_string(),
                                kind: acp::PermissionOptionKind::RejectOnce,
                                meta: None,
                            },
                        ],
                        meta: None,
                    })
                    .await;

                assert!(result.is_ok());
                let response = result.unwrap();

                // Should select the first option (allow)
                match response.outcome {
                    acp::RequestPermissionOutcome::Selected { option_id } => {
                        assert_eq!(option_id.0.as_ref(), "allow");
                    }
                    _ => panic!("Expected Selected outcome"),
                }
            })
            .await;
    }

    #[tokio::test]
    async fn test_subdirectory_file_operations() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (client, temp_dir) = create_test_client().await;
                let session_id = acp::SessionId(Arc::from("test-session"));

                // Write a file in a subdirectory (should create directories)
                let write_result = client
                    .write_text_file(acp::WriteTextFileRequest {
                        session_id: session_id.clone(),
                        path: PathBuf::from("subdir/nested/test.txt"),
                        content: "Nested content".to_string(),
                        meta: None,
                    })
                    .await;
                assert!(write_result.is_ok());

                // Verify file exists
                assert!(temp_dir.path().join("subdir/nested/test.txt").exists());

                // Read it back
                let read_result = client
                    .read_text_file(acp::ReadTextFileRequest {
                        session_id: session_id.clone(),
                        path: PathBuf::from("subdir/nested/test.txt"),
                        line: None,
                        limit: None,
                        meta: None,
                    })
                    .await;
                assert!(read_result.is_ok());
                assert_eq!(read_result.unwrap().content, "Nested content");
            })
            .await;
    }

    #[tokio::test]
    async fn test_session_unregister_cleanup() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (client, _temp_dir) = create_test_client().await;

                // Verify session is registered
                assert!(client.session_working_dirs.read().await.contains_key("test-session"));

                // Unregister session
                client.unregister_session("test-session").await;

                // Verify session is removed
                assert!(!client.session_working_dirs.read().await.contains_key("test-session"));
            })
            .await;
    }
}
