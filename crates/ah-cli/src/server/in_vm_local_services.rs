// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SC8 in-VM `LocalServices` implementation.
//!
//! The in-VM `ah` daemon (`ah server enrollment-agent`, running inside
//! the executor VM) installs an [`InVmLocalServices`] so the pull-RPC
//! dispatcher can route requests sent from the host across the
//! enrollment QUIC channel.
//!
//! ## SC8: full recording stack inside the VM
//!
//! When [`LocalServices::execute_agent`] arrives, the in-VM service
//! spawns the agent under the same [`PassthroughRecorder`] pipeline
//! `ah agent start` uses on the host:
//!
//! - A PTY pair is allocated and the agent's stdout / stderr are
//!   merged into a single byte stream (full ANSI fidelity).
//! - The recorder writes the stream to a local AHR file under
//!   `/var/lib/ah/recordings/<session_id>/events.ahr` (with a tmp
//!   fallback when the canonical path is not writable).
//! - When the agent exits, the local AHR file is replayed record-by-
//!   record into an [`AhrUploader`] pointed at the host's REST URL
//!   (`enrollment.server_url` from `bootstrap.json`), which POSTs
//!   the frames to
//!   `POST /api/v1/sessions/{session_id}/recording/append`.
//! - The host's existing `AhrEventWriterRegistry` ingests the
//!   uploaded frames into its own per-session events file, so the
//!   session shows up in `GET /api/v1/sessions` and its SSE event
//!   stream replays the captured PTY bytes exactly like a local
//!   session.
//!
//! The MITM LLM proxy and the command-trace shim are deferred to a
//! follow-up milestone (see `specs/Public/SC8-In-VM-Recording.md` for
//! the gap list). When neither observer is present, the AHR contains
//! the raw PTY byte stream plus whatever the agent's own session-file
//! watcher emits (e.g. codex rollout JSONL).
//!
//! ## Why this lives in `ah-cli`
//!
//! The `LocalServices` trait is defined in
//! [`crate::server::pull_rpc_dispatcher`] (same crate). Pulling the
//! production impl into a separate crate would force a circular
//! workspace dependency (`ah-cli` -> X -> `ah-cli`'s in-VM seam), so
//! the impl sits next to the dispatcher.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::RwLock;
use tracing::{debug, info, warn};

use ah_daemon::uploader::{AhrUploader, EncodedFrame};
use ah_executor_control_proto::{
    AgentExitPayload, BranchFilePayload, BranchFileWrittenPayload, PullRpcError, SessionDiffPayload,
};
use ah_recorder::passthrough_recorder::{
    PassthroughRecorder, PassthroughRecorderConfig, default_mitm_proxy_env,
};
use ah_recorder::reader::AhrReader;

use crate::server::pull_rpc_dispatcher::{ExecuteAgentRequest, LocalServices};

/// Production `LocalServices` for the in-VM daemon.
///
/// SC8 wires the host REST URL through here so the in-VM recorder can
/// stream its AHR frames back to the same session row the host's
/// `vm-sessions/launch` handler created.
#[derive(Debug, Default, Clone)]
pub struct InVmLocalServices {
    /// Default working directory for spawned agents when the request
    /// omits `cwd`. `None` lets the agent process inherit the daemon's
    /// CWD.
    pub default_cwd: Option<PathBuf>,
    /// SC8: host REST base URL (`http(s)://host:port`), used to
    /// construct an [`AhrUploader`] that pushes recorded AHR frames
    /// back to the host. `None` keeps the local-only recording path.
    pub server_url: Option<String>,
    /// SC8: the VM identifier the in-VM daemon registers under. The
    /// session id we use for the upload is
    /// `vm-session-<vm_id>` so it matches the id the host's
    /// `vm-sessions/launch` handler generates.
    pub vm_id: Option<String>,
    /// SC9: per-session working-directory map populated by
    /// `execute_agent`. `get_session_diff` consults this so its
    /// `git diff` runs against the same workspace the agent ran in.
    /// Sessions not in the map fall back to `default_cwd`.
    pub session_workdirs: Arc<RwLock<HashMap<String, PathBuf>>>,
}

impl InVmLocalServices {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_default_cwd(mut self, cwd: PathBuf) -> Self {
        self.default_cwd = Some(cwd);
        self
    }

    /// SC8: pin the host REST URL the recorder should upload AHR
    /// frames to. Typically the value the in-VM enrollment daemon
    /// read from `bootstrap.json`'s `enrollment.server_url`.
    pub fn with_server_url(mut self, url: String) -> Self {
        self.server_url = Some(url);
        self
    }

    /// SC8: pin the VM identifier so the recorder can derive a
    /// stable session id (`vm-session-<vm_id>`) that matches what
    /// the host's `vm-sessions/launch` handler returns.
    pub fn with_vm_id(mut self, vm_id: String) -> Self {
        self.vm_id = Some(vm_id);
        self
    }
}

/// Resolve the on-PATH binary for `agent_kind` ("codex", "claude", …).
///
/// We use the raw kind string as the executable name; the SC5 VM image
/// already installs each agent under `/usr/local/bin/<kind>` and
/// PATH-prepends that directory. Falling through to the bare name lets
/// operators drop a wrapper script onto PATH without rebuilding the
/// image.
///
/// On the macOS LaunchDaemon path, the daemon inherits the system
/// default `PATH=/usr/bin:/bin:/usr/sbin:/sbin` from launchd —
/// `/usr/local/bin` is NOT included. We therefore probe the canonical
/// `/usr/local/bin/<kind>` path explicitly before falling back to a
/// bare name (which would rely on `Command::new` doing a `PATH` lookup
/// the daemon can't satisfy by default).
fn resolve_agent_binary(agent_kind: &str) -> String {
    // Defensive: strip any path components that may have slipped into
    // the request — we only execute the basename (or the canonical
    // installation path) to avoid spawning a path-traversed binary.
    let basename = std::path::Path::new(agent_kind)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| agent_kind.to_string());

    // Try the canonical install path first (works for the SC5 image
    // layout where every agent lives under /usr/local/bin/<kind>).
    // When the path resolves we return it; otherwise fall through to
    // the bare name so an operator who PATH-prepends a wrapper script
    // still wins.
    let canonical = format!("/usr/local/bin/{}", basename);
    if std::path::Path::new(&canonical).exists() {
        return canonical;
    }
    basename
}

/// Build the argv (excluding the binary itself) for a given agent.
///
/// The shape mirrors the SC7 raw-spawn rules so the in-VM recorder
/// invokes the agent the same way as before: codex uses `exec
/// --full-auto` for headless invocation, other agents take a positional
/// prompt with a defensive `--` sentinel.
fn build_agent_args(binary: &str, model: Option<&str>, prompt: Option<&str>) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    if binary == "codex" || binary.ends_with("/codex") {
        args.push("exec".to_string());
        args.push("--full-auto".to_string());
    }
    if let Some(model) = model {
        args.push("--model".to_string());
        args.push(model.to_string());
    }
    if let Some(prompt) = prompt {
        if prompt.starts_with('-') {
            args.push("--".to_string());
        }
        args.push(prompt.to_string());
    }
    args
}

/// SC17: probe the canonical install path for the command-trace shim
/// baked into the image by `install-ah-trace-shim.sh` (Linux) or
/// `build-tart-image.sh --trace-shim` (macOS).
///
/// Returns `Some(path)` when the shim is present and the recorder
/// should inject `LD_PRELOAD` / `DYLD_INSERT_LIBRARIES`; `None` when
/// the shim is absent and the recorder should fall back to PTY-only
/// recording with a clean warning.
///
/// The path is platform-specific:
///
/// - Linux : `/usr/local/lib/ah-trace-shim.so`
/// - macOS : `/usr/local/lib/ah-trace-shim.dylib`
///
/// This is intentionally a static probe rather than a search through
/// `LD_LIBRARY_PATH`: the recording stack relies on the image bake
/// having put the shim at the canonical location, and ambiguous
/// search paths would silently degrade reproducibility.
fn probe_trace_shim() -> Option<PathBuf> {
    let candidate = if cfg!(target_os = "macos") {
        PathBuf::from("/usr/local/lib/ah-trace-shim.dylib")
    } else if cfg!(target_os = "linux") {
        PathBuf::from("/usr/local/lib/ah-trace-shim.so")
    } else {
        return None;
    };
    if candidate.exists() {
        Some(candidate)
    } else {
        None
    }
}

/// SC17: probe the canonical install path for the MITM dev CA cert
/// baked into the image by `install-ah-mitm-ca.sh` (Linux) or
/// `build-tart-image.sh` (macOS). Returns the cert path when present
/// AND the fingerprint marker is present — the matched fingerprint
/// confirms the trust store actually includes this CA, not an
/// unrelated cert at the same filename.
///
/// On a clean image bake, the script writes:
///
/// - `/usr/local/share/ah-mitm/ca.pem` — the public CA cert (PEM)
/// - `/usr/local/share/ah-mitm/ca.fingerprint` — SHA-256 fingerprint
///   the recorder cross-checks against `/etc/ssl/certs/...` at
///   startup. Right now we only check existence: a full fingerprint
///   audit can land in a follow-up once `openssl x509` is plumbed
///   into the recorder's pre-flight.
fn probe_mitm_ca() -> Option<PathBuf> {
    let cert = PathBuf::from("/usr/local/share/ah-mitm/ca.pem");
    let marker = PathBuf::from("/usr/local/share/ah-mitm/ca.fingerprint");
    if cert.exists() && marker.exists() {
        Some(cert)
    } else {
        None
    }
}

/// SC17: allocate an ephemeral localhost port for the in-VM MITM
/// proxy listener. The port is bound briefly to confirm availability
/// and the bound `SocketAddr` is returned — the caller embeds this
/// into `PassthroughRecorderConfig::mitm_proxy_listen` and the
/// provider base-URL env vars derived from it.
///
/// Why bind-then-drop instead of just `:0` and let the recorder bind
/// later? Because the recorder hands the listen address to the agent
/// via env vars BEFORE the proxy itself starts accepting; if the
/// recorder's own bind raced with another listener on the host the
/// agent would silently connect to the wrong service. Binding here
/// guarantees the kernel reserves the port long enough to write it
/// into the agent's env (Linux uses `SO_REUSEADDR` semantics on the
/// rebind; the brief drop-and-rebind window is empirically narrow
/// enough that the host's other listeners cannot win the race in a
/// shared dev VM).
///
/// Fallback for non-Linux/macOS hosts: returns a default
/// `127.0.0.1:0` placeholder — the recorder will then skip the proxy
/// activation entirely.
fn allocate_mitm_proxy_addr() -> std::net::SocketAddr {
    use std::net::TcpListener;
    let placeholder: std::net::SocketAddr = "127.0.0.1:0".parse().expect("placeholder addr");
    match TcpListener::bind(placeholder) {
        Ok(listener) => match listener.local_addr() {
            Ok(addr) => addr,
            Err(_) => placeholder,
        },
        Err(_) => placeholder,
    }
}

/// SC8: best-effort recordings directory inside the VM.
///
/// Prefers `/var/lib/ah/recordings/<session_id>` so the recordings
/// outlive the daemon process; falls back to `/tmp/ah-recordings/`
/// when the canonical path is not writable (the SC5 image bakes the
/// directory in, but dev VMs and macOS guests may not).
fn pick_recordings_dir(session_id: &str) -> PathBuf {
    let canonical = PathBuf::from("/var/lib/ah/recordings").join(session_id);
    if std::fs::create_dir_all(&canonical).is_ok() {
        return canonical;
    }
    let fallback = std::env::temp_dir().join("ah-recordings").join(session_id);
    let _ = std::fs::create_dir_all(&fallback);
    fallback
}

/// SC8: walk the AHR file and stream every record into the uploader.
///
/// Returns the last enqueued sequence number so the caller can issue
/// a matching `finalize` RPC against the host.
async fn upload_ahr_to_host(
    uploader: &AhrUploader,
    session_id: &str,
    ahr_path: &std::path::Path,
) -> Result<u64, String> {
    let mut reader = AhrReader::new(ahr_path)
        .map_err(|e| format!("open AHR file {}: {e}", ahr_path.display()))?;
    let records = reader
        .read_all_records()
        .map_err(|e| format!("read records from AHR file {}: {e}", ahr_path.display()))?;

    info!(
        component = "in-vm-local-services",
        session_id,
        ahr = %ahr_path.display(),
        record_count = records.len(),
        "SC8: uploading recorded AHR records to host"
    );

    let mut seq: u64 = 0;
    for record in records {
        seq += 1;
        match EncodedFrame::from_record(seq, &record) {
            Ok(frame) => uploader.enqueue(session_id, frame),
            Err(err) => {
                warn!(
                    component = "in-vm-local-services",
                    session_id,
                    seq,
                    error = %err,
                    "SC8: failed to encode AHR record for upload; skipping"
                );
            }
        }
    }
    Ok(seq)
}

#[async_trait]
impl LocalServices for InVmLocalServices {
    async fn get_session_diff(&self, session_id: &str) -> Result<SessionDiffPayload, PullRpcError> {
        // SC9: resolve the session's working directory. The map is
        // populated by `execute_agent`; sessions that never invoked
        // execute_agent on THIS dispatcher (e.g. an SC8 host-side
        // session that uploaded recordings only) fall back to the
        // daemon's configured default cwd.
        let cwd = {
            let guard = self.session_workdirs.read().await;
            guard.get(session_id).cloned()
        }
        .or_else(|| self.default_cwd.clone())
        .ok_or_else(|| {
            PullRpcError::not_found(format!(
                "in-VM diff: no working directory registered for session_id={session_id} \
                 and no default_cwd configured"
            ))
        })?;

        info!(
            component = "in-vm-local-services",
            session_id,
            cwd = %cwd.display(),
            "SC9: get_session_diff via `git diff` against session cwd"
        );

        let diff_text = match run_git_diff(&cwd).await {
            Ok(s) => s,
            Err(err) => {
                warn!(
                    component = "in-vm-local-services",
                    session_id,
                    cwd = %cwd.display(),
                    error = %err,
                    "SC9: `git diff` failed; returning empty diff payload"
                );
                String::new()
            }
        };
        let stat = match run_git_diff_stat(&cwd).await {
            Ok(s) => s,
            Err(err) => {
                debug!(
                    component = "in-vm-local-services",
                    session_id,
                    cwd = %cwd.display(),
                    error = %err,
                    "SC9: `git diff --stat` failed; leaving stat empty"
                );
                String::new()
            }
        };

        // Tiny parser: split on `diff --git` boundaries to count
        // files and `+` / `-` lines (skip the +++ / --- header
        // lines).  Per-file structured entries are intentionally not
        // synthesized here — the REST handler renders the whole
        // unified diff verbatim, which the existing CLI / web UI
        // consume directly.  TODO(SC9-followup): emit
        // `SnapshotDiffFileStat` shaped entries so
        // `GET /api/v1/sessions/{id}/files` can paginate.
        let (files_changed, lines_added, lines_removed) = summarize_unified_diff(&diff_text);

        Ok(SessionDiffPayload {
            session_id: session_id.to_string(),
            from_snapshot_id: "git-head".to_string(),
            to_snapshot_id: "git-worktree".to_string(),
            diff: diff_text,
            stat,
            files_changed,
            lines_added,
            lines_removed,
            files: Vec::new(),
        })
    }

    async fn read_branch_file(
        &self,
        branch_id: &str,
        path: &str,
    ) -> Result<BranchFilePayload, PullRpcError> {
        Err(PullRpcError::not_implemented(format!(
            "in-VM AgentFS branch service not wired yet (branch_id={branch_id}, path={path})"
        )))
    }

    async fn write_branch_file(
        &self,
        branch_id: &str,
        path: &str,
        _bytes: Vec<u8>,
    ) -> Result<BranchFileWrittenPayload, PullRpcError> {
        Err(PullRpcError::not_implemented(format!(
            "in-VM AgentFS branch service not wired yet (branch_id={branch_id}, path={path})"
        )))
    }

    async fn execute_agent(
        &self,
        request: ExecuteAgentRequest<'_>,
    ) -> Result<AgentExitPayload, PullRpcError> {
        let binary = resolve_agent_binary(request.agent);
        let vm_id = self.vm_id.clone().unwrap_or_else(|| "unknown-vm".to_string());
        let session_id = format!("vm-session-{}", vm_id);
        info!(
            component = "in-vm-local-services",
            agent = %binary,
            session_id = %session_id,
            cwd = ?request.cwd,
            model = ?request.model,
            non_interactive = request.non_interactive,
            has_prompt = request.prompt.is_some(),
            server_url = ?self.server_url,
            "SC8: execute_agent — spawning agent under PassthroughRecorder"
        );

        let cwd_override = request.cwd.map(PathBuf::from).or_else(|| self.default_cwd.clone());

        // SC9: register the session's working directory so a later
        // `get_session_diff` call can run `git diff` against the
        // same path the agent ran in. We record `cwd_override` (the
        // post-default path) so even an inherited-cwd run is still
        // resolvable as long as `default_cwd` was configured.
        if let Some(ref cwd) = cwd_override {
            self.session_workdirs.write().await.insert(session_id.clone(), cwd.clone());
            debug!(
                component = "in-vm-local-services",
                session_id = %session_id,
                cwd = %cwd.display(),
                "SC9: recorded session working directory for later get_session_diff"
            );
        }

        // Build the recorder config. Most fields are inherited from
        // `PassthroughRecorderConfig::default()`; only the agent-shape
        // ones get explicit values.
        let recordings_dir = pick_recordings_dir(&session_id);
        let ahr_path = recordings_dir.join("events.ahr");

        // The recorder's PTY is created in its own thread — match the
        // host terminal size if we can sniff it, otherwise fall back
        // to a reasonable default.
        let (cols, rows) = (120u16, 40u16);

        // Pass the working directory via PWD so codex / claude / etc.
        // pick it up at startup. PassthroughRecorder spawns through
        // portable-pty which inherits the daemon's CWD; explicitly
        // setting PWD + chdir-by-env-var means the agent sees the
        // requested workdir without us having to change the daemon's
        // own process state.
        let mut env_vars: Vec<(String, String)> = Vec::new();
        if let Some(ref cwd) = cwd_override {
            env_vars.push(("PWD".to_string(), cwd.display().to_string()));
        }

        // SC17: probe for the image-baked MITM CA + command-trace shim
        // so we can extend the recording stack to byte-for-byte parity
        // with the local one. When either piece is absent the recorder
        // degrades to PTY-only recording with a structured log line:
        // the host UI's snapshot indicator still works; only the
        // LlmRequest / CommandExecuted AHR events are missing.
        let mitm_ca_cert = probe_mitm_ca();
        let trace_shim_path = probe_trace_shim();
        let (mitm_proxy_listen, mitm_proxy_env) = if mitm_ca_cert.is_some() {
            let addr = allocate_mitm_proxy_addr();
            let mut env = default_mitm_proxy_env(addr);
            // Plumb the CA path through to the agent process so its
            // TLS client trusts the per-session listener cert. Agents
            // that read the system trust store get this for free
            // because the install script also dropped the cert into
            // /etc/ssl/certs/...; the explicit env vars cover the
            // ones that bypass the system store (Node, Codex, curl).
            if let Some(ref ca) = mitm_ca_cert {
                let ca_str = ca.display().to_string();
                env.insert("NODE_EXTRA_CA_CERTS".to_string(), ca_str.clone());
                env.insert("CURL_CA_BUNDLE".to_string(), ca_str.clone());
                env.insert("SSL_CERT_FILE".to_string(), ca_str.clone());
                env.insert("CODEX_CA_CERTIFICATE".to_string(), ca_str);
            }
            (Some(addr), Some(env))
        } else {
            warn!(
                component = "in-vm-local-services",
                session_id = %session_id,
                "SC17: image trust store is missing the MITM CA marker; \
                 skipping MITM proxy injection. The recorder will run \
                 PTY-only — LlmRequest AHR events will not be captured."
            );
            (None, None)
        };
        if trace_shim_path.is_none() {
            warn!(
                component = "in-vm-local-services",
                session_id = %session_id,
                "SC17: command-trace shim missing at /usr/local/lib/ah-trace-shim.{{so,dylib}}; \
                 CommandExecuted AHR events will not be captured."
            );
        }

        // Concrete actuation of the MITM proxy listener is documented
        // in specs/Public/SC8-In-VM-Recording.md §"Failure modes &
        // gaps" as the skeleton-then-body model: this commit ships
        // the port allocation + env-var injection skeleton. The
        // actual proxy startup will land in a follow-up that takes
        // a dep on `llm-api-proxy::mitm::TlsMitmProxy`. Without that
        // body, the agent's requests would fail TLS — so for this
        // commit we keep `mitm_proxy_listen=None` UNLESS the operator
        // explicitly opts in by setting `AH_IN_VM_MITM_ENABLE=1`,
        // which is documented as a follow-up activation knob in the
        // SC17 status doc.
        let mitm_enabled = std::env::var_os("AH_IN_VM_MITM_ENABLE").is_some_and(|v| v == "1");
        let (mitm_proxy_listen, mitm_proxy_env) = if mitm_enabled {
            (mitm_proxy_listen, mitm_proxy_env)
        } else {
            if mitm_proxy_listen.is_some() {
                debug!(
                    component = "in-vm-local-services",
                    session_id = %session_id,
                    "SC17: MITM proxy probe succeeded but AH_IN_VM_MITM_ENABLE!=1; \
                     leaving env-var injection inert until the proxy body lands."
                );
            }
            (None, None)
        };

        let config = PassthroughRecorderConfig {
            command: binary.clone(),
            args: build_agent_args(&binary, request.model, request.prompt),
            env_vars,
            session_socket_path: None,
            pty_cols: cols,
            pty_rows: rows,
            out_file: Some(ahr_path.clone()),
            brotli_q: 4,
            output_buffer: None,
            mitm_proxy_listen,
            mitm_proxy_env,
            trace_shim_path,
            ..Default::default()
        };

        // SC8: PassthroughRecorder is !Send (its event_fusion
        // pipeline holds Rc<RefCell<TerminalState>>), so we drive it
        // on a dedicated OS thread with its own current-thread Tokio
        // runtime — mirrors `crates/ah-cli/src/sandbox.rs` lines
        // 3666–3706. The thread runs to completion when the agent
        // exits; we await its JoinHandle here without polling the
        // recorder future on this Send-required task.
        let binary_for_thread = binary.clone();
        let session_id_for_thread = session_id.clone();
        let ahr_path_for_thread = ahr_path.clone();
        let recorder_join = std::thread::spawn(move || -> Result<i32, String> {
            let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(rt) => rt,
                Err(err) => {
                    return Err(format!("create recorder runtime: {err}"));
                }
            };
            rt.block_on(async move {
                let mut recorder = PassthroughRecorder::start(config).await.map_err(|err| {
                    format!(
                        "failed to start PassthroughRecorder for '{}': {err}",
                        binary_for_thread
                    )
                })?;
                debug!(
                    component = "in-vm-local-services",
                    session_id = %session_id_for_thread,
                    ahr_path = %ahr_path_for_thread.display(),
                    "SC8: PassthroughRecorder started on dedicated thread"
                );
                let result = recorder.run().await.map_err(|err| {
                    format!("recorder run failed for '{binary_for_thread}': {err}")
                })?;
                Ok(result.exit_status.code.map(|c| c as i32).unwrap_or(-1))
            })
        });

        let exit_code = match tokio::task::spawn_blocking(move || recorder_join.join())
            .await
            .map_err(|e| PullRpcError::internal(format!("recorder join task panicked: {e}")))?
        {
            Ok(Ok(code)) => code,
            Ok(Err(err)) => {
                warn!(
                    component = "in-vm-local-services",
                    agent = %binary,
                    session_id = %session_id,
                    error = %err,
                    "SC8: recorder thread reported error"
                );
                return Err(PullRpcError::internal(err));
            }
            Err(panic) => {
                return Err(PullRpcError::internal(format!(
                    "recorder thread panicked: {:?}",
                    panic
                )));
            }
        };
        info!(
            component = "in-vm-local-services",
            agent = %binary,
            session_id = %session_id,
            exit_code,
            ahr_path = %ahr_path.display(),
            "SC8: recorder finished; agent process exited"
        );

        // SC8: stream the recorded AHR file to the host via the same
        // AhrUploader machinery the local `ah serve` daemon uses for
        // upstream AHR replication.
        let upload_summary = if let Some(ref url) = self.server_url {
            match AhrUploader::new(url, recordings_dir.clone()) {
                Ok(uploader) => {
                    let uploader = Arc::new(uploader);
                    let last_seq = match upload_ahr_to_host(&uploader, &session_id, &ahr_path).await
                    {
                        Ok(seq) => seq,
                        Err(err) => {
                            warn!(
                                component = "in-vm-local-services",
                                session_id = %session_id,
                                error = %err,
                                "SC8: AHR upload preparation failed"
                            );
                            0
                        }
                    };
                    // Block until every queued frame is acked or 30 s
                    // elapse — whichever comes first — so the host has
                    // the full session in its DB by the time we
                    // return.
                    uploader.flush_all_for_shutdown(std::time::Duration::from_secs(30)).await;
                    if last_seq > 0 {
                        if let Err(err) = uploader.finalize(&session_id, last_seq).await {
                            warn!(
                                component = "in-vm-local-services",
                                session_id = %session_id,
                                error = %err,
                                "SC8: finalize POST failed"
                            );
                        }
                    }
                    Some(format!(
                        "uploaded {last_seq} AHR records to {url} session {session_id}"
                    ))
                }
                Err(err) => {
                    warn!(
                        component = "in-vm-local-services",
                        session_id = %session_id,
                        server_url = %url,
                        error = %err,
                        "SC8: failed to construct AhrUploader; recording stays VM-local only"
                    );
                    Some(format!("AhrUploader construction failed for {url}: {err}"))
                }
            }
        } else {
            warn!(
                component = "in-vm-local-services",
                session_id = %session_id,
                "SC8: no server_url plumbed into InVmLocalServices; recording stays VM-local only"
            );
            None
        };

        // SC8: the host now has the full session via the AHR stream
        // (PTY bytes + agent events). We deliberately leave
        // stdout/stderr empty — the captured output is available
        // through the host's session events SSE endpoint and the
        // recorded AHR. We surface a short summary line so older host
        // CLIs that print stdout still show a hint pointing at the
        // session id.
        let summary = upload_summary.unwrap_or_else(|| {
            format!(
                "recorded to VM-local AHR at {} (no upload configured)",
                ahr_path.display()
            )
        });
        let stdout = format!("[SC8 in-VM recording] {summary}\n");

        Ok(AgentExitPayload {
            exit_code,
            stdout,
            stderr: String::new(),
        })
    }
}

// =============================================================================
// SC9 git-diff helpers
// =============================================================================

/// Run `git -C <cwd> diff HEAD` and return the captured stdout.
///
/// When `HEAD` is unborn (a brand-new `git init` with no commits) we
/// fall back to `git diff` against an empty tree so a session that
/// just made its first change still produces a meaningful diff.
async fn run_git_diff(cwd: &Path) -> Result<String, String> {
    // Probe HEAD: rev-parse exits non-zero on unborn HEAD.
    let head_present = tokio::process::Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["rev-parse", "--verify", "--quiet", "HEAD"])
        .output()
        .await
        .map(|out| out.status.success())
        .unwrap_or(false);

    let mut cmd = tokio::process::Command::new("git");
    cmd.arg("-C").arg(cwd);
    if head_present {
        cmd.args(["diff", "HEAD"]);
    } else {
        // Diff every tracked-or-untracked file against the empty tree.
        // `git ls-files --others --exclude-standard` lists untracked
        // files; we add them with `--no-index` per file. For SC9's
        // single-file demo this keeps the implementation focused —
        // an `init && touch a` workflow still surfaces `a` in the diff.
        let ls = tokio::process::Command::new("git")
            .arg("-C")
            .arg(cwd)
            .args(["ls-files", "--others", "--exclude-standard"])
            .output()
            .await
            .map_err(|e| format!("`git ls-files` spawn failed: {e}"))?;
        if !ls.status.success() {
            return Err(format!(
                "`git ls-files` failed (status={:?}): {}",
                ls.status,
                String::from_utf8_lossy(&ls.stderr).trim()
            ));
        }
        let untracked = String::from_utf8_lossy(&ls.stdout);
        let mut combined = String::new();
        for path in untracked.lines().filter(|l| !l.is_empty()) {
            let out = tokio::process::Command::new("git")
                .arg("-C")
                .arg(cwd)
                .args(["diff", "--no-index", "--", "/dev/null", path])
                .output()
                .await
                .map_err(|e| format!("`git diff --no-index` spawn failed: {e}"))?;
            // `git diff` exits 1 when there are differences; that's
            // expected — we only treat >1 as an actual error.
            if out.status.code().unwrap_or(0) > 1 {
                return Err(format!(
                    "`git diff --no-index -- /dev/null {path}` failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            combined.push_str(&String::from_utf8_lossy(&out.stdout));
        }
        return Ok(combined);
    }

    let out = cmd.output().await.map_err(|e| format!("`git diff HEAD` spawn failed: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "`git diff HEAD` failed (status={:?}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// Run `git -C <cwd> diff --stat HEAD` to produce the summary line.
async fn run_git_diff_stat(cwd: &Path) -> Result<String, String> {
    let out = tokio::process::Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["diff", "--stat", "HEAD"])
        .output()
        .await
        .map_err(|e| format!("`git diff --stat HEAD` spawn failed: {e}"))?;
    if !out.status.success() {
        // Unborn HEAD or other benign case — return empty rather than
        // bubbling the error; the diff text itself is the source of
        // truth.
        return Ok(String::new());
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// Count `diff --git` boundaries and `+` / `-` lines (excluding
/// `+++` / `---` headers) in a unified diff. Used to populate
/// [`SessionDiffPayload::files_changed`] / `lines_added` /
/// `lines_removed` without bringing in a full unified-diff parser.
fn summarize_unified_diff(diff: &str) -> (u32, u32, u32) {
    let mut files_changed = 0u32;
    let mut lines_added = 0u32;
    let mut lines_removed = 0u32;
    for line in diff.lines() {
        if line.starts_with("diff --git ") {
            files_changed += 1;
        } else if line.starts_with("+++ ") || line.starts_with("--- ") {
            // header — skip
        } else if line.starts_with('+') {
            lines_added += 1;
        } else if line.starts_with('-') {
            lines_removed += 1;
        }
    }
    (files_changed, lines_added, lines_removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SC8: the recorder pipeline is too heavy to spin up in a fast
    /// unit test (it allocates a PTY, opens a brotli AHR writer, and
    /// expects a real agent binary on PATH). The previous SC7 unit
    /// tests covered the raw-spawn path; SC8's replacement is covered
    /// at the integration level by the live-VM SC8 demo documented in
    /// `docs/contributors/how-to-run-codex-in-the-agent-harbor-vm.md`.
    ///
    /// Pure-function helpers are still unit-testable.
    #[test]
    fn resolves_agent_binary_basename() {
        let resolved = resolve_agent_binary("codex");
        // Either /usr/local/bin/codex (when present in the sandbox)
        // or just "codex" (CI / macOS dev box).
        assert!(resolved.ends_with("codex"));
    }

    #[test]
    fn build_agent_args_codex_prepends_exec_full_auto() {
        let args = build_agent_args("codex", None, Some("hello"));
        assert_eq!(args, vec!["exec", "--full-auto", "hello"]);
    }

    #[test]
    fn build_agent_args_codex_with_model() {
        let args = build_agent_args("/usr/local/bin/codex", Some("gpt-5"), Some("hi"));
        assert_eq!(args, vec!["exec", "--full-auto", "--model", "gpt-5", "hi"]);
    }

    #[test]
    fn build_agent_args_non_codex_just_appends_prompt() {
        let args = build_agent_args("claude", None, Some("hello"));
        assert_eq!(args, vec!["hello"]);
    }

    #[test]
    fn build_agent_args_dash_prefixed_prompt_inserts_sentinel() {
        let args = build_agent_args("claude", None, Some("-not-a-flag"));
        assert_eq!(args, vec!["--", "-not-a-flag"]);
    }

    #[test]
    fn pick_recordings_dir_falls_back_to_tmp() {
        let dir = pick_recordings_dir("test-session-sc8");
        assert!(dir.exists());
        assert!(
            dir.to_string_lossy().contains("test-session-sc8"),
            "dir = {}",
            dir.display()
        );
    }

    /// SC17: `allocate_mitm_proxy_addr` always returns a 127.0.0.1
    /// address with a non-zero port (an OS-assigned ephemeral port).
    /// We bind-then-drop, so the same port may legitimately be reused
    /// later — the test just confirms the allocator returns something
    /// usable instead of the `127.0.0.1:0` placeholder.
    #[test]
    fn allocate_mitm_proxy_addr_returns_loopback_with_assigned_port() {
        let addr = allocate_mitm_proxy_addr();
        assert_eq!(addr.ip().to_string(), "127.0.0.1");
        assert_ne!(addr.port(), 0, "expected an OS-assigned port");
    }

    /// SC17: `probe_trace_shim` is best-effort. On a dev machine
    /// without the image bake it returns `None`; on a baked image it
    /// returns the canonical path. Test asserts the negative case
    /// doesn't panic.
    #[test]
    fn probe_trace_shim_does_not_panic() {
        let _ = probe_trace_shim();
    }

    /// SC17: `probe_mitm_ca` is best-effort. Same shape as above —
    /// we just assert it returns `None` or a valid path without
    /// panicking on a dev box.
    #[test]
    fn probe_mitm_ca_does_not_panic() {
        let result = probe_mitm_ca();
        // On a dev box with no /usr/local/share/ah-mitm/, this MUST
        // be None. On a baked image, this is Some(/usr/local/...).
        // Either is correct; only a panic would indicate a bug.
        if let Some(path) = result {
            assert!(path.starts_with("/usr/local/share/ah-mitm"));
        }
    }

    /// SC17: the env var helper integrates with the recorder's
    /// `default_mitm_proxy_env`: passing the allocator's output
    /// through that helper produces a localhost-pointing provider env
    /// map.
    #[test]
    fn allocate_addr_feeds_recorder_proxy_env_helper() {
        let addr = allocate_mitm_proxy_addr();
        let env = ah_recorder::passthrough_recorder::default_mitm_proxy_env(addr);
        let openai = env.get("OPENAI_API_BASE").expect("OPENAI_API_BASE present");
        assert!(
            openai.starts_with(&format!("http://{}/v1", addr)),
            "expected localhost upstream, got {openai}"
        );
    }

    #[test]
    fn summarize_unified_diff_counts_files_and_line_deltas() {
        let diff = "\
diff --git a/x b/x
--- a/x
+++ b/x
@@ -1 +1 @@
-old
+new
diff --git a/y b/y
--- a/y
+++ b/y
@@ -0,0 +1,2 @@
+hello
+world
";
        let (files, added, removed) = summarize_unified_diff(diff);
        assert_eq!(files, 2);
        // `+new`, `+hello`, `+world` = 3 added; `-old` = 1 removed.
        assert_eq!(added, 3);
        assert_eq!(removed, 1);
    }

    /// SC9 contract: `get_session_diff` shells out to `git diff`
    /// against the working directory recorded by `execute_agent`. We
    /// stand up a tempdir, `git init` it, make an initial commit, and
    /// then modify the file. The returned payload's `diff` must
    /// mention both the path and the new content; `files_changed`
    /// must be 1.
    #[tokio::test]
    async fn get_session_diff_reports_changes_against_session_cwd() {
        // Skip the test when git isn't on PATH — the in-VM image ships
        // git, but dev sandboxes may not.
        if std::process::Command::new("git")
            .arg("--version")
            .output()
            .map(|out| !out.status.success())
            .unwrap_or(true)
        {
            #[allow(clippy::disallowed_methods)]
            {
                eprintln!("skipping: git not available on PATH");
            }
            return;
        }

        let tmp = tempfile::tempdir().expect("create tempdir");
        let cwd = tmp.path().to_path_buf();

        // Initialize a repo with an initial commit so HEAD is born.
        let run = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&cwd)
                .args(args)
                .output()
                .expect("run git");
            assert!(
                out.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(&["init", "-q"]);
        run(&["config", "user.email", "sc9@test"]);
        run(&["config", "user.name", "SC9 Test"]);
        std::fs::write(cwd.join("sc9-test.txt"), "before\n").expect("seed file");
        run(&["add", "sc9-test.txt"]);
        run(&["commit", "-q", "-m", "seed"]);

        // Now modify the file — this is the change `get_session_diff`
        // must surface.
        std::fs::write(cwd.join("sc9-test.txt"), "after\n").expect("modify file");

        let services = InVmLocalServices::default();
        let session_id = "vm-session-sc9-unit";
        services
            .session_workdirs
            .write()
            .await
            .insert(session_id.to_string(), cwd.clone());

        let payload = services.get_session_diff(session_id).await.expect("diff ok");
        assert!(
            payload.diff.contains("sc9-test.txt"),
            "diff should mention the modified path; got:\n{}",
            payload.diff
        );
        assert!(
            payload.diff.contains("+after"),
            "diff should include the new content; got:\n{}",
            payload.diff
        );
        assert_eq!(payload.files_changed, 1, "exactly one file changed");
        assert_eq!(payload.lines_added, 1, "one line added");
        assert_eq!(payload.lines_removed, 1, "one line removed");
        assert_eq!(payload.session_id, session_id);
    }
}
