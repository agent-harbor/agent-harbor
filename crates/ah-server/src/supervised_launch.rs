// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The supervised-launch request of the daemon's control socket
//! (`ControlRequest::LaunchSupervisedSession`; Agent Session Supervision §3.2,
//! operator decision 2026-11-26), both sides of it:
//!
//! - **The daemon's side**, [`SupervisedLaunchGate`]: one per daemon, shared by
//!   every control connection. It validates the request, classifies the caller
//!   from the connection's kernel peer credentials, applies the request's
//!   idempotency (Daemon-Hot-Upgrades.md § Control RPC) and hands the launch to
//!   the daemon's [`SupervisedLauncher`] (the REST stack's
//!   [`ah_rest_server::supervised_launch::SupervisedLaunchService`]).
//! - **The front-end's side**, [`launch_supervised_session_on_stream`]: send
//!   the request on a stream the existing auto-daemonization returned, and read
//!   the answer, telling an older daemon (which cannot decode the request) from
//!   a refusal.
//!
//! **Idempotency.** A `control_command_id` names one launch. While the daemon
//! runs, every request under it with the same `payload_hash` gets the one
//! answer of the first (a retry that arrives while the launch is in progress
//! waits for it), and one with another hash is refused
//! ([`CODE_PAYLOAD_MISMATCH`]) without being executed. The table keeps the
//! latest [`DEDUPE_CAPACITY`] ids. Across a daemon restart the launch's task
//! is keyed by the same id (its idempotency key), so a retry returns the task
//! the first attempt created and waits for its obligation; it does not create
//! another.
//!
//! **Callers** (decision (b)): any process of the user, which the control
//! socket's owner-only permissions already restrict to the user's processes;
//! a process the kernel places in a sandbox only for a sub-session under its
//! parent's authority, which the launcher checks against the process tree. A
//! peer whose sandbox state cannot be attested is refused.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use ah_core::control_plane_wire::{
    ControlRequest, ControlResponse, ERROR_KIND_DECODE, ERROR_KIND_UNIMPLEMENTED,
    LaunchSupervisedSessionRequest, LaunchSupervisedSessionResponse,
};
use ah_core::supervised_launch_wire::{
    CODE_INVALID_REQUEST, CODE_PAYLOAD_MISMATCH, CODE_UNAUTHORIZED, CODE_UNCONFIGURED,
    SupervisedLaunchRefusal, SupervisedLaunchRequest, SupervisedLaunchResult, payload_hash,
    validate_control_command_id,
};
use ah_ipc::BoxedIpcStream;
pub use ah_rest_server::supervised_launch::SupervisedLaunchCaller;
use async_trait::async_trait;
use tokio::sync::{Mutex, OnceCell};

/// How many `control_command_id`s the daemon remembers.
pub const DEDUPE_CAPACITY: usize = 4096;

/// What performs a supervised launch once the gate admitted it.
#[async_trait]
pub trait SupervisedLauncher: Send + Sync {
    /// Launch `request` for `caller` under `control_command_id`.
    async fn launch(
        &self,
        control_command_id: &str,
        request: SupervisedLaunchRequest,
        caller: SupervisedLaunchCaller,
    ) -> SupervisedLaunchResult;
}

#[async_trait]
impl SupervisedLauncher for ah_rest_server::supervised_launch::SupervisedLaunchService {
    async fn launch(
        &self,
        control_command_id: &str,
        request: SupervisedLaunchRequest,
        caller: SupervisedLaunchCaller,
    ) -> SupervisedLaunchResult {
        ah_rest_server::supervised_launch::SupervisedLaunchService::launch(
            self,
            control_command_id,
            request,
            caller,
        )
        .await
    }
}

struct Remembered {
    payload_hash: String,
    /// Who made the first request: an answer is never handed to another
    /// caller, whose authority was not the one checked.
    caller: SupervisedLaunchCaller,
    answer: Arc<OnceCell<Vec<u8>>>,
}

#[derive(Default)]
struct DedupeTable {
    entries: HashMap<String, Remembered>,
    order: VecDeque<String>,
}

/// The daemon's supervised-launch gate; see the [module docs](self).
pub struct SupervisedLaunchGate {
    launcher: Arc<dyn SupervisedLauncher>,
    remembered: Mutex<DedupeTable>,
}

impl SupervisedLaunchGate {
    /// A gate launching through `launcher`.
    #[must_use]
    pub fn new(launcher: Arc<dyn SupervisedLauncher>) -> Self {
        Self {
            launcher,
            remembered: Mutex::new(DedupeTable::default()),
        }
    }

    /// Answer `request` from a caller [`classify_caller`] classified.
    pub async fn answer(
        &self,
        request: &LaunchSupervisedSessionRequest,
        caller: Result<SupervisedLaunchCaller, SupervisedLaunchRefusal>,
    ) -> LaunchSupervisedSessionResponse {
        let result_json = match self.answer_json(request, caller).await {
            Ok(json) => json,
            Err(refusal) => encode(&Err(refusal)),
        };
        LaunchSupervisedSessionResponse {
            request_id: request.request_id,
            result_json,
        }
    }

    async fn answer_json(
        &self,
        request: &LaunchSupervisedSessionRequest,
        caller: Result<SupervisedLaunchCaller, SupervisedLaunchRefusal>,
    ) -> Result<Vec<u8>, SupervisedLaunchRefusal> {
        let id = validate_control_command_id(&request.control_command_id)
            .map_err(|why| SupervisedLaunchRefusal::new(CODE_INVALID_REQUEST, why))?
            .to_string();
        let claimed = String::from_utf8_lossy(&request.payload_hash).into_owned();
        if claimed != payload_hash(&request.request_json) {
            return Err(SupervisedLaunchRefusal::new(
                CODE_INVALID_REQUEST,
                "payload_hash is not the hash of request_json",
            ));
        }
        let launch: SupervisedLaunchRequest = serde_json::from_slice(&request.request_json)
            .map_err(|error| {
                SupervisedLaunchRefusal::new(CODE_INVALID_REQUEST, format!("decode: {error}"))
            })?;
        let caller = caller?;
        let answer = self.remember(&id, &claimed, caller).await?;
        let launcher = Arc::clone(&self.launcher);
        let json = answer
            .get_or_init(|| async move { encode(&launcher.launch(&id, launch, caller).await) })
            .await;
        Ok(json.clone())
    }

    /// The answer cell of `id`, or a refusal when `id` was used with another
    /// payload.
    async fn remember(
        &self,
        id: &str,
        hash: &str,
        caller: SupervisedLaunchCaller,
    ) -> Result<Arc<OnceCell<Vec<u8>>>, SupervisedLaunchRefusal> {
        let mut table = self.remembered.lock().await;
        if let Some(known) = table.entries.get(id) {
            if known.payload_hash != hash {
                return Err(SupervisedLaunchRefusal::new(
                    CODE_PAYLOAD_MISMATCH,
                    format!("control_command_id {id} was used with another payload"),
                ));
            }
            if known.caller != caller {
                return Err(SupervisedLaunchRefusal::new(
                    CODE_UNAUTHORIZED,
                    format!("control_command_id {id} was used by another caller"),
                ));
            }
            return Ok(Arc::clone(&known.answer));
        }
        while table.order.len() >= DEDUPE_CAPACITY {
            if let Some(oldest) = table.order.pop_front() {
                table.entries.remove(&oldest);
            }
        }
        let answer = Arc::new(OnceCell::new());
        table.entries.insert(
            id.to_string(),
            Remembered {
                payload_hash: hash.to_string(),
                caller,
                answer: Arc::clone(&answer),
            },
        );
        table.order.push_back(id.to_string());
        Ok(answer)
    }
}

/// The caller's authority, from the connection's peer credentials `peer`
/// (`attested` when they were read at all).
///
/// # Errors
///
/// A peer whose sandbox state cannot be attested, or a sandboxed peer of
/// unknown pid: neither may launch.
pub fn classify_caller(
    peer: &ah_ipc::PeerProcess,
    attested: bool,
) -> Result<SupervisedLaunchCaller, SupervisedLaunchRefusal> {
    // Windows cannot attest a named-pipe peer; its owner-only access is the
    // boundary, as for the other control requests. A connection served
    // without reading its peer (the embedder and test entry points) is one
    // no sandboxed process reaches.
    if cfg!(windows) || !attested {
        return Ok(SupervisedLaunchCaller::User);
    }
    match peer.sandbox_attestation() {
        ah_ipc::SandboxAttestation::Unsandboxed => Ok(SupervisedLaunchCaller::User),
        ah_ipc::SandboxAttestation::Sandboxed(_) => {
            let pid = peer.pid().and_then(|pid| u32::try_from(pid).ok()).ok_or_else(|| {
                SupervisedLaunchRefusal::new(
                    CODE_UNAUTHORIZED,
                    "the sandboxed caller's pid is unknown",
                )
            })?;
            Ok(SupervisedLaunchCaller::SandboxedProcess { pid })
        }
        ah_ipc::SandboxAttestation::Unknown(reason) => Err(SupervisedLaunchRefusal::new(
            CODE_UNAUTHORIZED,
            format!("the caller could not be attested: {reason}"),
        )),
    }
}

fn encode(result: &SupervisedLaunchResult) -> Vec<u8> {
    serde_json::to_vec(result).unwrap_or_else(|error| {
        format!(
            r#"{{"Err":{{"code":"refused","message":"encode the answer: {}"}}}}"#,
            error.to_string().replace('"', "'")
        )
        .into_bytes()
    })
}

/// The answer of a daemon whose control connection carries no gate.
#[must_use]
pub fn unconfigured_answer(request: &LaunchSupervisedSessionRequest) -> ControlResponse {
    ControlResponse::LaunchSupervisedSession(LaunchSupervisedSessionResponse {
        request_id: request.request_id,
        result_json: encode(&Err(SupervisedLaunchRefusal::new(
            CODE_UNCONFIGURED,
            "this daemon serves no supervised launch",
        ))),
    })
}

/// Why a front-end got no answer it can act on.
#[derive(Debug)]
pub enum SupervisedLaunchClientError {
    /// The daemon does not know the request: it closed the connection or
    /// answered that it cannot decode it. It predates the supervised launch
    /// (§3.2, decision (d)): a front-end replaces it through
    /// auto-daemonization, and when that is impossible refuses the launch.
    DaemonPredatesSupervisedLaunch(String),
    /// The connection failed some other way. Whether the launch happened is
    /// unknown; a retry under the same `control_command_id` finds out.
    Transport(String),
}

impl std::fmt::Display for SupervisedLaunchClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DaemonPredatesSupervisedLaunch(why) => write!(
                f,
                "the running daemon predates the supervised launch ({why})"
            ),
            Self::Transport(why) => write!(f, "the daemon connection failed: {why}"),
        }
    }
}

impl std::error::Error for SupervisedLaunchClientError {}

/// Send a supervised launch of `request` under `control_command_id` on
/// `stream` (a control connection, as `ensure_daemon_running` returns it), and
/// read the daemon's answer.
///
/// # Errors
///
/// [`SupervisedLaunchClientError`]: an older daemon, or a failed connection.
pub async fn launch_supervised_session_on_stream(
    stream: &mut BoxedIpcStream,
    request_id: u64,
    control_command_id: &str,
    request: &SupervisedLaunchRequest,
) -> Result<SupervisedLaunchResult, SupervisedLaunchClientError> {
    let request_json = serde_json::to_vec(request)
        .map_err(|error| SupervisedLaunchClientError::Transport(format!("encode: {error}")))?;
    let wire = ControlRequest::LaunchSupervisedSession(LaunchSupervisedSessionRequest {
        request_id,
        control_command_id: control_command_id.as_bytes().to_vec(),
        payload_hash: payload_hash(&request_json).into_bytes(),
        request_json,
    });
    wire.write_to(stream)
        .await
        .map_err(|error| SupervisedLaunchClientError::Transport(format!("write: {error}")))?;
    let reply = match ControlResponse::read_from(stream).await {
        Ok(reply) => reply,
        // An older daemon cannot decode the request: it closes the connection
        // without answering (`serve_control_socket_inner`).
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => {
            return Err(SupervisedLaunchClientError::DaemonPredatesSupervisedLaunch(
                "it closed the connection without answering".to_string(),
            ));
        }
        Err(error) => {
            return Err(SupervisedLaunchClientError::Transport(format!(
                "read: {error}"
            )));
        }
    };
    match reply {
        ControlResponse::LaunchSupervisedSession(reply) if reply.request_id == request_id => {
            serde_json::from_slice(&reply.result_json).map_err(|error| {
                SupervisedLaunchClientError::Transport(format!("decode the answer: {error}"))
            })
        }
        ControlResponse::Error(error)
            if error.kind == ERROR_KIND_DECODE || error.kind == ERROR_KIND_UNIMPLEMENTED =>
        {
            Err(SupervisedLaunchClientError::DaemonPredatesSupervisedLaunch(
                String::from_utf8_lossy(&error.message).into_owned(),
            ))
        }
        other => Err(SupervisedLaunchClientError::Transport(format!(
            "unexpected reply: {other:?}"
        ))),
    }
}

/// The task a direct launcher (`ah claude`, `ah codex`, …) asks the daemon to
/// launch: `agent` at its latest installed version, `model` when one is named
/// (the agent's own default otherwise), `prompt`, run in `workspace` with
/// `working_copy` (`in_place`, `git_worktree`, `overlay`, `snapshot`; the daemon's
/// default when `None`). The task runs locally, its output in the agent's own
/// format.
///
/// # Errors
///
/// A task the REST contract does not accept (it names its own refusal).
pub fn direct_launch_task(
    agent: ah_domain_types::AgentSoftware,
    model: Option<&str>,
    prompt: &str,
    workspace: &std::path::Path,
    working_copy: Option<&str>,
) -> Result<ah_rest_api_contract::CreateTaskRequest, String> {
    let choice = ah_domain_types::AgentChoice {
        agent: ah_domain_types::AgentSoftwareBuild {
            software: agent,
            version: "latest".to_string(),
        },
        model: model.unwrap_or_default().to_string(),
        count: 1,
        settings: Default::default(),
        display_name: None,
        acp_stdio_launch_command: None,
        tier: None,
    };
    let mut task = serde_json::json!({
        "prompt": prompt,
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "agents": [choice],
        "output": { "format": "text", "flavor": "native" },
        "workspace_path": workspace.to_string_lossy(),
    });
    if let Some(mode) = working_copy {
        task["working_copy_mode"] = mode.into();
    }
    serde_json::from_value(task).map_err(|error| format!("the launch is not a task: {error}"))
}

/// A fresh `control_command_id` for one launch: the front-end makes it once and
/// reuses it for every retry of that launch.
#[must_use]
pub fn new_control_command_id() -> String {
    format!("launch:{}", uuid::Uuid::new_v4().simple())
}

#[cfg(test)]
mod tests {
    //! Stand-ins, and why: the gate's tests launch through `Counting`, a
    //! launcher that counts its calls and refuses, because what is under test
    //! is the gate's idempotency and caller binding, which must hold whatever
    //! the launch does; a real launch needs the daemon's REST stack and is
    //! the REST service's own concern (`ah_rest_server::supervised_launch`).
    //! The older daemon is a `tokio::io::duplex` peer that reads one frame and
    //! closes, which is exactly what an older daemon's decode failure does
    //! (`serve_control_socket_inner`); no older build is available to run.

    use super::*;

    /// A peer that cannot be attested may not launch, not even as a
    /// sandboxed process: Unknown is not Sandboxed. On macOS a peer that has
    /// ended is Unknown, and its pid may already be another process's. The
    /// control: this process, attested unsandboxed, is the user.
    #[cfg(unix)]
    #[test]
    fn a_peer_that_cannot_be_attested_may_not_launch() {
        use std::os::fd::AsRawFd as _;
        let (_client, server) = std::os::unix::net::UnixStream::pair().expect("socketpair");
        let this_process = ah_ipc::PeerProcess::of_unix_fd(server.as_raw_fd());
        assert!(
            matches!(
                classify_caller(&this_process, true),
                Ok(SupervisedLaunchCaller::User)
            ),
            "this process is the user"
        );
        assert!(
            matches!(
                classify_caller(&ah_ipc::PeerProcess::unknown(), true),
                Err(refusal) if refusal.message.starts_with("the caller could not be attested")
            ),
            "a peer that cannot be attested must be refused as such"
        );
    }

    /// A launcher's request is a task the REST contract accepts, naming one
    /// session of the agent in the launcher's workspace.
    #[test]
    fn a_direct_launch_is_a_local_task_of_one_agent() {
        let task = direct_launch_task(
            ah_domain_types::AgentSoftware::Claude,
            Some("sonnet"),
            "fix the test",
            std::path::Path::new("/work/project"),
            Some("in_place"),
        )
        .expect("a task");
        assert_eq!(task.prompt, "fix the test");
        assert_eq!(task.workspace_path.as_deref(), Some("/work/project"));
        assert_eq!(task.working_copy_mode.as_deref(), Some("in_place"));
        assert_eq!(task.agents.len(), 1);
        assert_eq!(task.agents[0].model, "sonnet");
        assert_eq!(task.agents[0].count, 1);
    }

    struct Counting(std::sync::atomic::AtomicUsize);

    #[async_trait]
    impl SupervisedLauncher for Counting {
        async fn launch(
            &self,
            control_command_id: &str,
            _request: SupervisedLaunchRequest,
            _caller: SupervisedLaunchCaller,
        ) -> SupervisedLaunchResult {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err(SupervisedLaunchRefusal::new("refused", control_command_id))
        }
    }

    fn request(id: &str, prompt: &str) -> LaunchSupervisedSessionRequest {
        let task = direct_launch_task(
            ah_domain_types::AgentSoftware::Claude,
            None,
            prompt,
            std::path::Path::new("/w"),
            None,
        )
        .unwrap();
        let request_json = serde_json::to_vec(&SupervisedLaunchRequest { task }).unwrap();
        LaunchSupervisedSessionRequest {
            request_id: 1,
            control_command_id: id.as_bytes().to_vec(),
            payload_hash: payload_hash(&request_json).into_bytes(),
            request_json,
        }
    }

    fn decode(response: &LaunchSupervisedSessionResponse) -> SupervisedLaunchResult {
        serde_json::from_slice(&response.result_json).unwrap()
    }

    /// Daemon-Hot-Upgrades § Control RPC: one id runs once; a retry with the
    /// same payload gets the first answer, one with another payload is
    /// refused unexecuted; a malformed hash or id is refused before anything.
    /// The launcher is a counting stand-in (justified: what is under test is
    /// the gate's idempotency, not a launch).
    #[tokio::test]
    async fn test_session_supervision_launch_rpc_is_idempotent_by_control_command_id() {
        let launcher = Arc::new(Counting(std::sync::atomic::AtomicUsize::new(0)));
        let gate = SupervisedLaunchGate::new(launcher.clone());
        let user = || Ok(SupervisedLaunchCaller::User);
        let first = gate.answer(&request("cli:1", "a"), user()).await;
        let again = gate.answer(&request("cli:1", "a"), user()).await;
        assert_eq!(decode(&first), decode(&again));
        assert_eq!(launcher.0.load(std::sync::atomic::Ordering::SeqCst), 1);
        let other = gate.answer(&request("cli:1", "b"), user()).await;
        assert_eq!(decode(&other).unwrap_err().code, CODE_PAYLOAD_MISMATCH);
        let mut forged = request("cli:2", "a");
        forged.payload_hash = b"sha256:00".to_vec();
        assert_eq!(
            decode(&gate.answer(&forged, user()).await).unwrap_err().code,
            CODE_INVALID_REQUEST
        );
        let bad_id = request("a b", "a");
        assert_eq!(
            decode(&gate.answer(&bad_id, user()).await).unwrap_err().code,
            CODE_INVALID_REQUEST
        );
        let other_caller = gate
            .answer(
                &request("cli:1", "a"),
                Ok(SupervisedLaunchCaller::SandboxedProcess { pid: 7 }),
            )
            .await;
        assert_eq!(decode(&other_caller).unwrap_err().code, CODE_UNAUTHORIZED);
        let refused = gate
            .answer(
                &request("cli:3", "a"),
                Err(SupervisedLaunchRefusal::new(CODE_UNAUTHORIZED, "sandboxed")),
            )
            .await;
        assert_eq!(decode(&refused).unwrap_err().code, CODE_UNAUTHORIZED);
        assert_eq!(launcher.0.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// An older daemon closes the connection on a request it cannot decode;
    /// the client reads that as "predates the supervised launch", not as a
    /// refusal and not as a transport failure.
    #[tokio::test]
    async fn an_older_daemon_is_told_from_a_refusal() {
        let (client, mut server) = tokio::io::duplex(1 << 16);
        let mut client: BoxedIpcStream = Box::new(client);
        let old_daemon = tokio::spawn(async move {
            use tokio::io::AsyncReadExt as _;
            let mut len = [0u8; 4];
            server.read_exact(&mut len).await.unwrap();
            let mut frame = vec![0u8; u32::from_le_bytes(len) as usize];
            server.read_exact(&mut frame).await.unwrap();
            // An older daemon's decode fails here, and it closes.
            drop(server);
        });
        let task = direct_launch_task(
            ah_domain_types::AgentSoftware::Claude,
            None,
            "p",
            std::path::Path::new("/w"),
            None,
        )
        .unwrap();
        let outcome = launch_supervised_session_on_stream(
            &mut client,
            7,
            "cli:x",
            &SupervisedLaunchRequest { task },
        )
        .await;
        old_daemon.await.unwrap();
        assert!(matches!(
            outcome,
            Err(SupervisedLaunchClientError::DaemonPredatesSupervisedLaunch(
                _
            ))
        ));
    }
}
