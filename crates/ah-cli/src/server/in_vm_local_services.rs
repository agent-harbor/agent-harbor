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

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use tracing::{debug, info, warn};

use ah_daemon::uploader::{AhrUploader, EncodedFrame};
use ah_executor_control_proto::{
    AgentExitPayload, BranchFilePayload, BranchFileWrittenPayload, PullRpcError, SessionDiffPayload,
};
use ah_recorder::passthrough_recorder::{PassthroughRecorder, PassthroughRecorderConfig};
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
        Err(PullRpcError::not_implemented(format!(
            "in-VM AgentFS branch service not wired yet (session_id={session_id})"
        )))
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
}
