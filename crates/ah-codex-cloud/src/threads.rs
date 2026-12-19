// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Following a Codex Cloud thread through the ThreadService
//! (`specs/Cloud-Environments.md` § Per-service routes, "Follow";
//! `specs/3rd-Party-Agents/OpenAI-Codex-Web.md` § Agent Harbor Integration).
//!
//! Codex Cloud threads are served by the native gRPC service
//! `oaiproto.codex_app_server_backend.ThreadService` on
//! `https://codex-cloud-backend.chatgpt.com` (HTTP/2, protobuf), with the same
//! ChatGPT login as the environment API: `authorization: Bearer <access
//! token>` and `chatgpt-account-id`. The Codex CLI's own client is
//! `codex-rs/cloud-client` in <https://github.com/openai/codex> (read at
//! `f7105da`, 2026-12-16); its `wire.rs`, `activation_wire.rs`,
//! `history_wire.rs`, `transcript_wire.rs` and `item_wire.rs` hand-write the
//! envelopes with their field numbers, and so does this module, for the three
//! read RPCs a follower needs:
//!
//! * `ReadThread`: the thread's status (`not_loaded`, `idle`,
//!   `system_error`, `active` with its flags) and `GitInfo` (branch, origin,
//!   base commit);
//! * `ListTurns`: one page of turns, each with its status and error;
//! * `ListItems`: one page of items; only file changes (their diffs, which
//!   make the thread's patch) and agent messages are decoded.
//!
//! Only reads are sent: this module never starts, steers or interrupts a
//! thread, so a read is safe to repeat. Unknown fields and item kinds are
//! ignored, as protobuf decoding does, so a new server field never breaks a
//! read. A thread Codex's safety filter blocked cannot be read back (Track G,
//! 2026-12-16); its refusal is [`ThreadError::SafetyBlocked`], never a
//! missing or failed thread ([`classify_status`]).

use std::fmt;
use std::time::Duration;

use tonic::codegen::http::uri::PathAndQuery;
use tonic::metadata::MetadataValue;
use tonic::transport::{Channel, ClientTlsConfig, Endpoint};
use url::Url;

use crate::error::scrub_message;
use crate::login::CodexLogin;

/// The ThreadService origin (the same host as the environment API).
pub const DEFAULT_GRPC_ORIGIN: &str = "https://codex-cloud-backend.chatgpt.com";
/// The environment variable overriding [`DEFAULT_GRPC_ORIGIN`] (tests).
pub const GRPC_ORIGIN_ENV: &str = "AH_CODEX_CLOUD_GRPC_URL";
/// Each read's timeout, as the Codex client's unary deadline.
pub const READ_TIMEOUT: Duration = Duration::from_secs(150);
/// The connect timeout.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// The rows asked for per history page.
pub const PAGE_LIMIT: u32 = 100;
/// The most pages a full history read follows, so a server repeating
/// cursors cannot loop.
pub const MAX_PAGES: usize = 50;

const SERVICE: &str = "/oaiproto.codex_app_server_backend.ThreadService";

/// The RPC paths, as `codex-rs/cloud-client` sends them.
pub mod rpc {
    /// `ReadThread`.
    pub const READ_THREAD: &str = "/oaiproto.codex_app_server_backend.ThreadService/ReadThread";
    /// `ListTurns`.
    pub const LIST_TURNS: &str = "/oaiproto.codex_app_server_backend.ThreadService/ListTurns";
    /// `ListItems`.
    pub const LIST_ITEMS: &str = "/oaiproto.codex_app_server_backend.ThreadService/ListItems";
}

/// The protobuf envelopes, field numbers as the Codex client's (module
/// docs). Public so a test server can answer with exactly these shapes.
pub mod wire {
    /// `ReadThread`'s request (and any `{thread_id}` request).
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct ThreadIdRequest {
        /// The thread.
        #[prost(string, tag = "1")]
        pub thread_id: String,
    }

    /// `ReadThread`'s answer.
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct ReadThreadResponse {
        /// The thread.
        #[prost(message, optional, tag = "1")]
        pub thread: Option<Thread>,
    }

    /// The fields of `Thread` a follower reads.
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct Thread {
        /// The repository the thread works on.
        #[prost(message, optional, tag = "12")]
        pub git_info: Option<GitInfo>,
        /// The thread id.
        #[prost(string, optional, tag = "14")]
        pub id: Option<String>,
        /// Its name.
        #[prost(string, optional, tag = "17")]
        pub name: Option<String>,
        /// Its preview (the first prompt, shortened).
        #[prost(string, optional, tag = "21")]
        pub preview: Option<String>,
        /// Its status.
        #[prost(message, optional, tag = "29")]
        pub status: Option<ThreadStatus>,
        /// Last update, Unix seconds.
        #[prost(int64, optional, tag = "32")]
        pub updated_at: Option<i64>,
    }

    /// `GitInfo`.
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct GitInfo {
        /// The branch.
        #[prost(string, optional, tag = "1")]
        pub branch: Option<String>,
        /// The origin URL.
        #[prost(string, optional, tag = "2")]
        pub origin_url: Option<String>,
        /// The commit.
        #[prost(string, optional, tag = "3")]
        pub sha: Option<String>,
    }

    /// `ThreadStatus` (a oneof).
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct ThreadStatus {
        /// The status.
        #[prost(oneof = "thread_status::Value", tags = "1, 2, 3, 4")]
        pub value: Option<thread_status::Value>,
    }

    /// The `ThreadStatus` oneof.
    pub mod thread_status {
        /// One status.
        #[derive(Clone, PartialEq, prost::Oneof)]
        pub enum Value {
            /// Stored, not loaded in an executor.
            #[prost(message, tag = "1")]
            NotLoaded(super::Empty),
            /// Loaded, no turn running.
            #[prost(message, tag = "2")]
            Idle(super::Empty),
            /// The executor failed.
            #[prost(message, tag = "3")]
            SystemError(super::Empty),
            /// A turn runs.
            #[prost(message, tag = "4")]
            Active(super::ActiveStatus),
        }
    }

    /// No fields.
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct Empty {}

    /// `active`'s flags.
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct ActiveStatus {
        /// The flags (1 waiting on approval, 2 waiting on user input).
        #[prost(message, optional, tag = "1")]
        pub active_flags: Option<IntList>,
    }

    /// A list of `int32`.
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct IntList {
        /// The values.
        #[prost(int32, repeated, tag = "1")]
        pub values: Vec<i32>,
    }

    /// `ListTurns`'s request.
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct TurnsRequest {
        /// The thread.
        #[prost(string, tag = "1")]
        pub thread_id: String,
        /// The page cursor.
        #[prost(string, optional, tag = "2")]
        pub cursor: Option<String>,
        /// The page size.
        #[prost(uint32, optional, tag = "3")]
        pub limit: Option<u32>,
        /// 1 ascending, 2 descending.
        #[prost(int32, optional, tag = "4")]
        pub order: Option<i32>,
    }

    /// `ListItems`'s request.
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct ItemsRequest {
        /// The thread.
        #[prost(string, tag = "1")]
        pub thread_id: String,
        /// One turn, or the whole thread.
        #[prost(string, optional, tag = "2")]
        pub turn_id: Option<String>,
        /// The page cursor.
        #[prost(string, optional, tag = "3")]
        pub cursor: Option<String>,
        /// The page size.
        #[prost(uint32, optional, tag = "4")]
        pub limit: Option<u32>,
        /// 1 ascending, 2 descending.
        #[prost(int32, optional, tag = "5")]
        pub order: Option<i32>,
    }

    /// A history page: rows as raw messages, and the cursors.
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct Page {
        /// The rows.
        #[prost(message, optional, tag = "1")]
        pub data: Option<Rows>,
        /// The next page.
        #[prost(string, optional, tag = "2")]
        pub next_cursor: Option<String>,
        /// The previous page.
        #[prost(string, optional, tag = "3")]
        pub backwards_cursor: Option<String>,
    }

    /// Encoded rows.
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct Rows {
        /// One encoded `Turn` or `ItemEntry` each.
        #[prost(bytes = "vec", repeated, tag = "1")]
        pub values: Vec<Vec<u8>>,
    }

    /// A turn.
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct Turn {
        /// Completion, Unix seconds.
        #[prost(int64, optional, tag = "1")]
        pub completed_at: Option<i64>,
        /// Duration.
        #[prost(int64, optional, tag = "2")]
        pub duration_ms: Option<i64>,
        /// Its error.
        #[prost(message, optional, tag = "3")]
        pub error: Option<TurnError>,
        /// The turn id.
        #[prost(string, optional, tag = "4")]
        pub id: Option<String>,
        /// Start, Unix seconds.
        #[prost(int64, optional, tag = "7")]
        pub started_at: Option<i64>,
        /// 1 completed, 2 interrupted, 3 failed, 4 in progress.
        #[prost(int32, optional, tag = "8")]
        pub status: Option<i32>,
    }

    /// A turn's error.
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct TurnError {
        /// More detail.
        #[prost(string, optional, tag = "1")]
        pub additional_details: Option<String>,
        /// The message.
        #[prost(string, optional, tag = "3")]
        pub message: Option<String>,
    }

    /// One `ListItems` row.
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct ItemEntry {
        /// The turn.
        #[prost(string, optional, tag = "1")]
        pub turn_id: Option<String>,
        /// The item.
        #[prost(message, optional, tag = "2")]
        pub item: Option<Item>,
    }

    /// An item; only the kinds a follower reads are declared, others decode
    /// as `None`.
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct Item {
        /// The item.
        #[prost(oneof = "item::Value", tags = "3, 8")]
        pub value: Option<item::Value>,
    }

    /// The `Item` oneof (the kinds read).
    pub mod item {
        /// One item.
        #[derive(Clone, PartialEq, prost::Oneof)]
        pub enum Value {
            /// An agent message.
            #[prost(message, tag = "3")]
            AgentMessage(super::AgentMessage),
            /// A file change.
            #[prost(message, tag = "8")]
            FileChange(super::FileChange),
        }
    }

    /// An agent message.
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct AgentMessage {
        /// The item id.
        #[prost(string, optional, tag = "2")]
        pub id: Option<String>,
        /// The text.
        #[prost(string, optional, tag = "6")]
        pub text: Option<String>,
    }

    /// A file change.
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct FileChange {
        /// The changed files.
        #[prost(message, optional, tag = "1")]
        pub changes: Option<Changes>,
        /// The item id.
        #[prost(string, optional, tag = "2")]
        pub id: Option<String>,
        /// 1 in progress, 2 completed, 3 failed, 4 declined.
        #[prost(int32, optional, tag = "3")]
        pub status: Option<i32>,
    }

    /// The changed files.
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct Changes {
        /// One per file.
        #[prost(message, repeated, tag = "1")]
        pub values: Vec<Change>,
    }

    /// One changed file.
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct Change {
        /// An update's unified-diff hunks, or an added or deleted file's
        /// content.
        #[prost(string, optional, tag = "1")]
        pub diff: Option<String>,
        /// Add, delete or update.
        #[prost(message, optional, tag = "2")]
        pub kind: Option<ChangeKind>,
        /// The path, relative to the repository.
        #[prost(string, optional, tag = "3")]
        pub path: Option<String>,
    }

    /// The change kind (a oneof).
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct ChangeKind {
        /// The kind.
        #[prost(oneof = "change_kind::Kind", tags = "1, 2, 3")]
        pub value: Option<change_kind::Kind>,
    }

    /// The `ChangeKind` oneof.
    pub mod change_kind {
        /// One kind.
        #[derive(Clone, PartialEq, prost::Oneof)]
        pub enum Kind {
            /// A new file.
            #[prost(message, tag = "1")]
            Add(super::Empty),
            /// A deleted file.
            #[prost(message, tag = "2")]
            Delete(super::Empty),
            /// An update, perhaps a move.
            #[prost(message, tag = "3")]
            Update(super::Move),
        }
    }

    /// An update's move target.
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct Move {
        /// The new path.
        #[prost(string, optional, tag = "1")]
        pub move_path: Option<String>,
    }
}

/// A thread's status as `ReadThread` answers it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThreadStatus {
    /// Stored, not loaded in an executor (a finished thread at rest).
    NotLoaded,
    /// Loaded, no turn running.
    Idle,
    /// The executor failed.
    SystemError,
    /// A turn runs.
    Active {
        /// Waiting on an approval.
        waiting_on_approval: bool,
        /// Waiting on the user's answer to a question.
        waiting_on_user_input: bool,
    },
    /// No status, or one this client does not know.
    Unknown,
}

/// The repository a thread works on (`GitInfo`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GitRef {
    /// The branch.
    pub branch: Option<String>,
    /// The origin URL.
    pub origin_url: Option<String>,
    /// The commit (the base the thread's changes apply to).
    pub sha: Option<String>,
}

/// A thread as `ReadThread` answers it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadView {
    /// The thread id.
    pub id: String,
    /// Its name or, without one, its preview.
    pub title: Option<String>,
    /// Its status.
    pub status: ThreadStatus,
    /// Its repository, when it has one.
    pub git: Option<GitRef>,
    /// Last update, Unix seconds.
    pub updated_at: Option<i64>,
}

/// A turn's status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnStatus {
    /// Completed.
    Completed,
    /// Interrupted (by the user or a steer).
    Interrupted,
    /// Failed.
    Failed,
    /// Running.
    InProgress,
    /// A value this client does not know.
    Unknown(i32),
}

impl From<Option<i32>> for TurnStatus {
    fn from(value: Option<i32>) -> Self {
        match value {
            Some(1) => Self::Completed,
            Some(2) => Self::Interrupted,
            Some(3) => Self::Failed,
            Some(4) => Self::InProgress,
            Some(other) => Self::Unknown(other),
            None => Self::Unknown(0),
        }
    }
}

/// A turn as `ListTurns` answers it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnView {
    /// The turn id.
    pub id: String,
    /// Its status.
    pub status: TurnStatus,
    /// Its error message (with the additional details, when given).
    pub error: Option<String>,
    /// Start, Unix seconds.
    pub started_at: Option<i64>,
    /// Completion, Unix seconds.
    pub completed_at: Option<i64>,
}

/// How a file changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChangeKind {
    /// Added; the diff is the new content.
    Add,
    /// Deleted; the diff is the old content.
    Delete,
    /// Updated; the diff is unified-diff hunks. `move_path` is the new path
    /// of a move.
    Update {
        /// The new path of a move.
        move_path: Option<String>,
    },
}

/// One changed file of a completed file-change item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileChangeView {
    /// The turn it belongs to.
    pub turn_id: Option<String>,
    /// The path, relative to the repository.
    pub path: String,
    /// How it changed.
    pub kind: ChangeKind,
    /// The hunks or content (see [`ChangeKind`]).
    pub diff: String,
}

/// What a thread's items hold for a follower.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ThreadItems {
    /// The file changes of completed file-change items, in thread order.
    pub file_changes: Vec<FileChangeView>,
    /// The last agent message's text.
    pub last_agent_message: Option<String>,
}

/// Why a ThreadService read failed. Never carries the token.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ThreadError {
    /// The origin is not one the client sends a token to.
    #[error("refused Codex ThreadService origin: {reason}")]
    InvalidOrigin {
        /// Why.
        reason: String,
    },
    /// The login was refused (`unauthenticated`).
    #[error(
        "the Codex login was refused by the ThreadService ({message}); run the Codex CLI once so \
         it refreshes its own login"
    )]
    LoginExpired {
        /// The server's message, scrubbed.
        message: String,
    },
    /// The thread does not exist or the account cannot see it.
    #[error("Codex thread not found: {thread_id}")]
    NotFound {
        /// The thread.
        thread_id: String,
    },
    /// Codex's safety filter blocked the thread, so it cannot be read back
    /// (Track G, 2026-12-16). Its own state, not a missing or failed thread.
    #[error(
        "Codex's safety filter blocked thread {thread_id}, so it cannot be read back ({message}); \
         open it in the Codex web app"
    )]
    SafetyBlocked {
        /// The thread.
        thread_id: String,
        /// The server's message, scrubbed.
        message: String,
    },
    /// Any other gRPC status.
    #[error("Codex ThreadService answered {code}: {message}")]
    Rpc {
        /// The gRPC status code's name.
        code: String,
        /// The server's message, scrubbed.
        message: String,
    },
    /// The answer was not the protobuf expected.
    #[error("unexpected Codex ThreadService answer: {detail}")]
    Decode {
        /// What did not match.
        detail: String,
    },
    /// The connection failed or timed out.
    #[error("Codex ThreadService request failed: {detail}")]
    Transport {
        /// What happened.
        detail: String,
    },
}

impl ThreadError {
    /// The stable code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidOrigin { .. } => "invalid_base_url",
            Self::LoginExpired { .. } => "login_expired",
            Self::NotFound { .. } => "not_found",
            Self::SafetyBlocked { .. } => "safety_blocked",
            Self::Rpc { .. } => "api_error",
            Self::Decode { .. } => "decode_error",
            Self::Transport { .. } => "transport_error",
        }
    }
}

/// Whether `text` is Codex's safety-filter wording: the `cyber_policy` error
/// of `codex-rs/protocol` (`CodexErrorInfo::CyberPolicy`, the "Cyber" block
/// reason) and the filter's "safety" or "flagged" refusals. The exact status
/// of a blocked readback was not captured on 2026-12-16 (CENV-M0 records it);
/// until then a refusal is classified by these words.
pub fn is_safety_block(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "cyber_policy",
        "cyber policy",
        "cyberpolicy",
        "safety",
        "flagged",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// The [`ThreadError`] of a gRPC refusal of a read of `thread_id`.
/// `permission_denied` and `failed_precondition` with safety-filter wording
/// are [`ThreadError::SafetyBlocked`]; `not_found` is
/// [`ThreadError::NotFound`]; `unauthenticated` is
/// [`ThreadError::LoginExpired`].
pub fn classify_status(status: &tonic::Status, thread_id: &str, secret: &str) -> ThreadError {
    let message = scrub_message(status.message(), secret);
    match status.code() {
        tonic::Code::Unauthenticated => ThreadError::LoginExpired { message },
        tonic::Code::NotFound => ThreadError::NotFound {
            thread_id: thread_id.to_owned(),
        },
        tonic::Code::PermissionDenied | tonic::Code::FailedPrecondition
            if is_safety_block(&message) =>
        {
            ThreadError::SafetyBlocked {
                thread_id: thread_id.to_owned(),
                message,
            }
        }
        tonic::Code::DeadlineExceeded | tonic::Code::Unavailable => ThreadError::Transport {
            detail: format!("{:?}: {message}", status.code()),
        },
        code => ThreadError::Rpc {
            code: format!("{code:?}"),
            message,
        },
    }
}

/// The reads a follower makes. [`ThreadClient`] sends them over gRPC; tests
/// may answer them in memory.
#[async_trait::async_trait]
pub trait ThreadReader: Send + Sync {
    /// `ReadThread`.
    async fn read_thread(&self, thread_id: &str) -> Result<ThreadView, ThreadError>;
    /// Every turn, oldest first (`ListTurns`, all pages).
    async fn list_turns(&self, thread_id: &str) -> Result<Vec<TurnView>, ThreadError>;
    /// The file changes and last agent message (`ListItems`, all pages).
    async fn list_items(&self, thread_id: &str) -> Result<ThreadItems, ThreadError>;
}

/// The origin: the override when given, else [`DEFAULT_GRPC_ORIGIN`]. As
/// for the environment API, an override must be `https`, or `http` to a
/// loopback address (a test server), and carry no credentials, path, query
/// or fragment.
pub fn resolve_grpc_origin(override_url: Option<&str>) -> Result<Url, ThreadError> {
    let raw = override_url.unwrap_or(DEFAULT_GRPC_ORIGIN);
    let invalid = |reason: String| ThreadError::InvalidOrigin { reason };
    let url = Url::parse(raw).map_err(|e| invalid(format!("{raw:?} is not a URL ({e})")))?;
    let loopback = match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain(d)) => d == "localhost",
        None => false,
    };
    match url.scheme() {
        "https" => {}
        "http" if loopback => {}
        other => return Err(invalid(format!("scheme {other:?} to a non-loopback host"))),
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(invalid("credentials in the URL".into()));
    }
    if url.path() != "/" || url.query().is_some() || url.fragment().is_some() {
        return Err(invalid(
            "an origin carries no path, query or fragment".into(),
        ));
    }
    Ok(url)
}

/// The ThreadService client of one login (module docs).
#[derive(Clone)]
pub struct ThreadClient {
    grpc: tonic::client::Grpc<Channel>,
    login: CodexLogin,
}

impl fmt::Debug for ThreadClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ThreadClient").field("login", &self.login).finish()
    }
}

impl ThreadClient {
    /// A client of `origin` (see [`resolve_grpc_origin`]) with `login`. The
    /// connection is made on the first read.
    pub fn new(origin: &Url, login: CodexLogin) -> Result<Self, ThreadError> {
        let text = origin.as_str().trim_end_matches('/').to_owned();
        let mut endpoint = Endpoint::from_shared(text)
            .map_err(|e| ThreadError::InvalidOrigin {
                reason: e.to_string(),
            })?
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(READ_TIMEOUT);
        if origin.scheme() == "https" {
            endpoint =
                endpoint.tls_config(ClientTlsConfig::new().with_native_roots()).map_err(|e| {
                    ThreadError::InvalidOrigin {
                        reason: format!("TLS: {e}"),
                    }
                })?;
        }
        Ok(Self {
            grpc: tonic::client::Grpc::new(endpoint.connect_lazy()),
            login,
        })
    }

    async fn unary<Req, Resp>(
        &self,
        path: &'static str,
        message: Req,
        thread_id: &str,
    ) -> Result<Resp, ThreadError>
    where
        Req: prost::Message + Send + Sync + 'static,
        Resp: prost::Message + Default + Send + Sync + 'static,
    {
        debug_assert!(path.starts_with(SERVICE));
        let secret = self.login.access_token.expose_secret();
        let mut request = tonic::Request::new(message);
        let mut bearer = MetadataValue::try_from(format!("Bearer {secret}")).map_err(|_| {
            ThreadError::InvalidOrigin {
                reason: "the access token is not a valid header value".into(),
            }
        })?;
        bearer.set_sensitive(true);
        let account = MetadataValue::try_from(self.login.account_id.as_str()).map_err(|_| {
            ThreadError::InvalidOrigin {
                reason: "the account id is not a valid header value".into(),
            }
        })?;
        request.metadata_mut().insert("authorization", bearer);
        request.metadata_mut().insert(crate::client::ACCOUNT_HEADER, account);
        let mut grpc = self.grpc.clone();
        grpc.ready().await.map_err(|e| ThreadError::Transport {
            detail: scrub_message(&e.to_string(), secret),
        })?;
        let codec = tonic_prost::ProstCodec::<Req, Resp>::default();
        grpc.unary(request, PathAndQuery::from_static(path), codec)
            .await
            .map(tonic::Response::into_inner)
            .map_err(|status| classify_status(&status, thread_id, secret))
    }

    /// Every row of a paged RPC, following the cursors.
    async fn all_rows(
        &self,
        path: &'static str,
        thread_id: &str,
        request: impl Fn(Option<String>) -> PageRequest,
    ) -> Result<Vec<Vec<u8>>, ThreadError> {
        let mut rows = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let page: wire::Page = match request(cursor.clone()) {
                PageRequest::Turns(r) => self.unary(path, r, thread_id).await?,
                PageRequest::Items(r) => self.unary(path, r, thread_id).await?,
            };
            rows.extend(page.data.map(|d| d.values).unwrap_or_default());
            match page.next_cursor.filter(|c| !c.is_empty()) {
                Some(next) if Some(&next) == cursor.as_ref() => {
                    return Err(ThreadError::Decode {
                        detail: "the history repeated its cursor".into(),
                    });
                }
                Some(next) => cursor = Some(next),
                None => return Ok(rows),
            }
        }
        Err(ThreadError::Decode {
            detail: format!("the history did not end within {MAX_PAGES} pages"),
        })
    }
}

/// One page request of [`ThreadClient::all_rows`].
enum PageRequest {
    Turns(wire::TurnsRequest),
    Items(wire::ItemsRequest),
}

/// The ascending order value of a history request.
const ASCENDING: i32 = 1;

/// Decodes a `ReadThread` answer for `thread_id`.
pub fn decode_thread(
    answer: wire::ReadThreadResponse,
    thread_id: &str,
) -> Result<ThreadView, ThreadError> {
    let thread = answer.thread.ok_or_else(|| ThreadError::Decode {
        detail: format!("ReadThread of {thread_id} answered no thread"),
    })?;
    let id = thread.id.unwrap_or_default();
    if id != thread_id {
        return Err(ThreadError::Decode {
            detail: format!("ReadThread of {thread_id} answered thread {id:?}"),
        });
    }
    use wire::thread_status::Value;
    let status = match thread.status.and_then(|s| s.value) {
        Some(Value::NotLoaded(_)) => ThreadStatus::NotLoaded,
        Some(Value::Idle(_)) => ThreadStatus::Idle,
        Some(Value::SystemError(_)) => ThreadStatus::SystemError,
        Some(Value::Active(active)) => {
            let flags = active.active_flags.map(|f| f.values).unwrap_or_default();
            ThreadStatus::Active {
                waiting_on_approval: flags.contains(&1),
                waiting_on_user_input: flags.contains(&2),
            }
        }
        None => ThreadStatus::Unknown,
    };
    let git = thread.git_info.map(|g| GitRef {
        branch: g.branch.filter(|s| !s.is_empty()),
        origin_url: g.origin_url.filter(|s| !s.is_empty()),
        sha: g.sha.filter(|s| !s.is_empty()),
    });
    Ok(ThreadView {
        id,
        title: thread
            .name
            .filter(|s| !s.is_empty())
            .or(thread.preview.filter(|s| !s.is_empty())),
        status,
        git,
        updated_at: thread.updated_at,
    })
}

/// Decodes one `ListTurns` row.
pub fn decode_turn(row: &[u8]) -> Result<TurnView, ThreadError> {
    let turn = <wire::Turn as prost::Message>::decode(row).map_err(|e| ThreadError::Decode {
        detail: format!("a turn: {e}"),
    })?;
    let error = turn.error.and_then(|e| match (e.message, e.additional_details) {
        (Some(m), Some(d)) if !d.is_empty() => Some(format!("{m} ({d})")),
        (Some(m), _) => Some(m),
        (None, Some(d)) => Some(d),
        (None, None) => None,
    });
    Ok(TurnView {
        id: turn.id.unwrap_or_default(),
        status: TurnStatus::from(turn.status),
        error,
        started_at: turn.started_at,
        completed_at: turn.completed_at,
    })
}

/// Folds `ListItems` rows into [`ThreadItems`]: the changes of completed
/// file-change items (status 2) and the last agent message.
pub fn decode_items(rows: &[Vec<u8>]) -> Result<ThreadItems, ThreadError> {
    use wire::change_kind::Kind;
    use wire::item::Value;
    let mut out = ThreadItems::default();
    for row in rows {
        let entry = <wire::ItemEntry as prost::Message>::decode(row.as_slice()).map_err(|e| {
            ThreadError::Decode {
                detail: format!("an item: {e}"),
            }
        })?;
        match entry.item.and_then(|i| i.value) {
            Some(Value::AgentMessage(m)) => {
                if let Some(text) = m.text.filter(|t| !t.trim().is_empty()) {
                    out.last_agent_message = Some(text);
                }
            }
            Some(Value::FileChange(change)) if change.status == Some(2) => {
                for c in change.changes.map(|c| c.values).unwrap_or_default() {
                    let path =
                        c.path.filter(|p| !p.is_empty()).ok_or_else(|| ThreadError::Decode {
                            detail: "a file change without a path".into(),
                        })?;
                    let kind = match c.kind.and_then(|k| k.value) {
                        Some(Kind::Add(_)) => ChangeKind::Add,
                        Some(Kind::Delete(_)) => ChangeKind::Delete,
                        Some(Kind::Update(m)) => ChangeKind::Update {
                            move_path: m.move_path.filter(|p| !p.is_empty()),
                        },
                        None => {
                            return Err(ThreadError::Decode {
                                detail: format!("the change of {path} has no kind"),
                            });
                        }
                    };
                    out.file_changes.push(FileChangeView {
                        turn_id: entry.turn_id.clone(),
                        path,
                        kind,
                        diff: c.diff.unwrap_or_default(),
                    });
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

#[async_trait::async_trait]
impl ThreadReader for ThreadClient {
    async fn read_thread(&self, thread_id: &str) -> Result<ThreadView, ThreadError> {
        let answer: wire::ReadThreadResponse = self
            .unary(
                rpc::READ_THREAD,
                wire::ThreadIdRequest {
                    thread_id: thread_id.to_owned(),
                },
                thread_id,
            )
            .await?;
        decode_thread(answer, thread_id)
    }

    async fn list_turns(&self, thread_id: &str) -> Result<Vec<TurnView>, ThreadError> {
        let rows = self
            .all_rows(rpc::LIST_TURNS, thread_id, |cursor| {
                PageRequest::Turns(wire::TurnsRequest {
                    thread_id: thread_id.to_owned(),
                    cursor,
                    limit: Some(PAGE_LIMIT),
                    order: Some(ASCENDING),
                })
            })
            .await?;
        rows.iter().map(|r| decode_turn(r)).collect()
    }

    async fn list_items(&self, thread_id: &str) -> Result<ThreadItems, ThreadError> {
        let rows = self
            .all_rows(rpc::LIST_ITEMS, thread_id, |cursor| {
                PageRequest::Items(wire::ItemsRequest {
                    thread_id: thread_id.to_owned(),
                    turn_id: None,
                    cursor,
                    limit: Some(PAGE_LIMIT),
                    order: Some(ASCENDING),
                })
            })
            .await?;
        decode_items(&rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use prost::Message as _;

    #[test]
    fn origin_override_must_be_https_or_loopback_and_bare() {
        assert!(resolve_grpc_origin(None).is_ok());
        assert!(resolve_grpc_origin(Some("http://127.0.0.1:5")).is_ok());
        for bad in [
            "http://example.com",
            "https://u:p@example.com",
            "https://example.com/grpc",
            "https://example.com/?q=1",
            "not a url",
        ] {
            let err = resolve_grpc_origin(Some(bad)).unwrap_err();
            assert_eq!(err.code(), "invalid_base_url", "{bad}");
        }
    }

    #[test]
    fn a_thread_answer_decodes_status_flags_and_git() {
        let answer = wire::ReadThreadResponse {
            thread: Some(wire::Thread {
                id: Some("t-1".into()),
                name: None,
                preview: Some("fix it".into()),
                git_info: Some(wire::GitInfo {
                    branch: Some("codex/fix".into()),
                    origin_url: Some("https://github.com/o/r.git".into()),
                    sha: Some("".into()),
                }),
                status: Some(wire::ThreadStatus {
                    value: Some(wire::thread_status::Value::Active(wire::ActiveStatus {
                        active_flags: Some(wire::IntList { values: vec![1] }),
                    })),
                }),
                updated_at: Some(7),
            }),
        };
        // Round-trip through the wire, as a server would send it.
        let bytes = answer.encode_to_vec();
        let decoded = wire::ReadThreadResponse::decode(bytes.as_slice()).unwrap();
        let view = decode_thread(decoded, "t-1").unwrap();
        assert_eq!(
            view.status,
            ThreadStatus::Active {
                waiting_on_approval: true,
                waiting_on_user_input: false
            }
        );
        assert_eq!(view.title.as_deref(), Some("fix it"));
        let git = view.git.unwrap();
        assert_eq!(git.branch.as_deref(), Some("codex/fix"));
        assert_eq!(git.sha, None, "an empty sha reads as none");
    }

    #[test]
    fn a_thread_answer_for_another_id_is_refused() {
        let answer = wire::ReadThreadResponse {
            thread: Some(wire::Thread {
                id: Some("other".into()),
                ..Default::default()
            }),
        };
        assert_eq!(
            decode_thread(answer, "t-1").unwrap_err().code(),
            "decode_error"
        );
        assert_eq!(
            decode_thread(wire::ReadThreadResponse { thread: None }, "t-1")
                .unwrap_err()
                .code(),
            "decode_error"
        );
    }

    #[test]
    fn turn_rows_decode_status_and_error() {
        let row = wire::Turn {
            id: Some("u-1".into()),
            status: Some(3),
            error: Some(wire::TurnError {
                message: Some("boom".into()),
                additional_details: Some("cyber_policy".into()),
            }),
            ..Default::default()
        }
        .encode_to_vec();
        let turn = decode_turn(&row).unwrap();
        assert_eq!(turn.status, TurnStatus::Failed);
        assert_eq!(turn.error.as_deref(), Some("boom (cyber_policy)"));
        assert_eq!(TurnStatus::from(Some(9)), TurnStatus::Unknown(9));
    }

    #[test]
    fn items_keep_only_completed_file_changes_and_the_last_message() {
        let change = |status: i32, path: &str| wire::ItemEntry {
            turn_id: Some("u-1".into()),
            item: Some(wire::Item {
                value: Some(wire::item::Value::FileChange(wire::FileChange {
                    id: Some("i".into()),
                    status: Some(status),
                    changes: Some(wire::Changes {
                        values: vec![wire::Change {
                            path: Some(path.into()),
                            diff: Some("@@ -1 +1 @@\n-a\n+b\n".into()),
                            kind: Some(wire::ChangeKind {
                                value: Some(wire::change_kind::Kind::Update(wire::Move {
                                    move_path: None,
                                })),
                            }),
                        }],
                    }),
                })),
            }),
        };
        let message = |text: &str| wire::ItemEntry {
            turn_id: None,
            item: Some(wire::Item {
                value: Some(wire::item::Value::AgentMessage(wire::AgentMessage {
                    id: None,
                    text: Some(text.into()),
                })),
            }),
        };
        let rows: Vec<Vec<u8>> = vec![
            message("first").encode_to_vec(),
            change(2, "a.txt").encode_to_vec(),
            change(4, "declined.txt").encode_to_vec(),
            change(3, "failed.txt").encode_to_vec(),
            message("last").encode_to_vec(),
            // An item kind this client does not declare (a command, tag 7).
            vec![0x12, 0x02, 0x3a, 0x00],
        ];
        let items = decode_items(&rows).unwrap();
        assert_eq!(items.file_changes.len(), 1);
        assert_eq!(items.file_changes[0].path, "a.txt");
        assert_eq!(items.last_agent_message.as_deref(), Some("last"));
    }

    #[test]
    fn refusals_are_classified_and_scrubbed() {
        let secret = "tok-SECRET";
        let s = tonic::Status::permission_denied("blocked by cyber_policy for tok-SECRET");
        let e = classify_status(&s, "t", secret);
        assert_eq!(e.code(), "safety_blocked");
        assert!(!e.to_string().contains(secret));
        let e = classify_status(&tonic::Status::permission_denied("no access"), "t", secret);
        assert_eq!(
            e.code(),
            "api_error",
            "a plain permission refusal is not a safety block"
        );
        let e = classify_status(&tonic::Status::not_found("x"), "t", secret);
        assert_eq!(
            e,
            ThreadError::NotFound {
                thread_id: "t".into()
            }
        );
        let e = classify_status(&tonic::Status::unauthenticated("x"), "t", secret);
        assert_eq!(e.code(), "login_expired");
        let e = classify_status(&tonic::Status::unavailable("x"), "t", secret);
        assert_eq!(e.code(), "transport_error");
    }
}
