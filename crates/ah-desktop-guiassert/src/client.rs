// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! [`GuiAssert`]: the binding's entry point.
//!
//! It adds the global flags, picks the transport, serializes input per
//! session, retries `busy` once, and parses each verb's `data` into its typed
//! shape. Everything it does is spelled out in
//! `specs/Computer-Use/GuiAssert-Substrate.md`; nothing here captures,
//! recognizes, reads a tree or synthesizes input itself.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;

use crate::cli::CliTransport;
use crate::config::{GuiAssertConfig, TransportKind};
use crate::contract::{
    AppLaunchData, AppQuitData, AppsData, Capabilities, Display, DisplaysData, ElementActionData,
    ElementData, FindData, ImageData, ImageRef, InputData, InputReport, Node, OcrData,
    PermissionsData, REQUIRED_CONTRACT_MAJOR, Recording, RecordingData, RecordingsData, Session,
    SessionData, SessionsData, TreeData, VersionInfo, VisionCompareData, VisionSegmentData,
    VisionWindowsData, WaitData, Window, WindowData, WindowsData,
};
use crate::error::GuiAssertError;
use crate::requests::{
    AppLaunchRequest, CaptureTarget, ClickRequest, DragRequest, ElementAction, ElementQuery,
    OcrRequest, OcrSource, ScrollRequest, ScrollUnit, SessionStartRequest, TreeScope, VerbCall,
    VerbClass, VisionSegmentRequest, WindowsQuery,
};
use crate::serve::{ReadyInfo, ServeConnection, ServeEndpoint, ServeEvent, ShutdownSummary};
use crate::transport::{RawOutcome, interpret};

/// How long to wait before the one retry of a `busy` answer.
const BUSY_RETRY_DELAY: Duration = Duration::from_millis(250);

/// How long past a verb's own `--timeout-ms` the client waits for its outcome
/// (the CLI child's exit, or the serve `result`) before reporting it unknown.
const CLIENT_DEADLINE_GRACE: Duration = Duration::from_secs(10);

/// The reserved id of the caller's own desktop session (GuiAssert spec §6.1).
pub const HOST_SESSION: &str = "host";

/// Input backends that scroll only by wheel notches and refuse `scroll
/// --unit pixel` (exit 4 / `unsupported-option`). `linux-xtest`: the X core
/// protocol scrolls with buttons 4–7, one click per notch (GuiAssert
/// `Desktop-Substrate.milestones.org`, GS8 Deviations). A pixel scroll for a
/// session on one of these is sent as the nearest number of notches
/// ([`ScrollRequest::in_wheel_notches`]).
const NOTCH_ONLY_INPUT_BACKENDS: &[&str] = &["linux-xtest"];

struct Inner {
    config: GuiAssertConfig,
    cli: CliTransport,
    serve: Mutex<Option<Arc<ServeConnection>>>,
    /// One lock per session id, shared by every clone of the binding, so
    /// concurrent Agent Harbor callers queue instead of interleaving input.
    input_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    /// The input backend GuiAssert selected per session id (`capabilities`
    /// `selected.input`), learned on the first pixel scroll and forgotten
    /// when a scroll fails, so a session re-created under the same name is
    /// asked again.
    input_backends: Mutex<HashMap<String, String>>,
}

/// A handle on GuiAssert, bound to one session (default: GuiAssert's own
/// default, the `host` session).
///
/// Clones share the transport (one serve daemon per binding) and the
/// per-session input locks.
#[derive(Clone)]
pub struct GuiAssert {
    inner: Arc<Inner>,
    session: Option<String>,
}

impl std::fmt::Debug for GuiAssert {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GuiAssert")
            .field("config", &self.inner.config)
            .field("session", &self.session)
            .finish_non_exhaustive()
    }
}

/// A verb sent over serve whose result has not been collected yet.
pub struct InFlight {
    connection: Arc<ServeConnection>,
    id: String,
    verb: &'static str,
    binary: String,
}

impl InFlight {
    /// The serve request id.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Ask the daemon to cancel this request; returns the `cancel` result's
    /// state (`cancelled` or `already-finished`). The request itself still
    /// answers through [`InFlight::wait`] (exit 8 when it was cancelled).
    pub fn cancel(&self) -> Result<String, GuiAssertError> {
        self.connection.cancel(&self.id)
    }

    /// Wait for the result; returns the verb's `data` and the request's
    /// events, in `seq` order.
    pub fn wait(self) -> Result<(serde_json::Value, Vec<ServeEvent>), GuiAssertError> {
        let (raw, events) = self.connection.wait(&self.id, None)?;
        Ok((interpret(self.verb, raw, &self.binary)?, events))
    }
}

impl GuiAssert {
    /// A binding with `config`. Nothing is spawned until the first verb.
    pub fn new(config: GuiAssertConfig) -> Self {
        let cli = CliTransport::new(config.binary.clone(), config.child_env.clone());
        Self {
            inner: Arc::new(Inner {
                config,
                cli,
                serve: Mutex::new(None),
                input_locks: Mutex::new(HashMap::new()),
                input_backends: Mutex::new(HashMap::new()),
            }),
            session: None,
        }
    }

    /// A binding configured from the `AH_GUIASSERT_*` variables (see
    /// [`crate::config`]).
    pub fn from_env(
        default_transport: TransportKind,
        default_state_dir: Option<PathBuf>,
    ) -> Result<Self, GuiAssertError> {
        Ok(Self::new(GuiAssertConfig::from_env(
            default_transport,
            default_state_dir,
        )?))
    }

    /// A handle on the same binding bound to session `id`.
    pub fn with_session(&self, id: impl Into<String>) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            session: Some(id.into()),
        }
    }

    /// The session this handle targets (`host` when none was bound).
    pub fn session(&self) -> &str {
        self.session.as_deref().unwrap_or(HOST_SESSION)
    }

    pub fn config(&self) -> &GuiAssertConfig {
        &self.inner.config
    }

    fn binary_label(&self) -> String {
        self.inner.config.binary.display().to_string()
    }

    /// The full argv of `call`: `--contract 1`, the state directory, the
    /// session, the deadline, then the verb. The same on both transports.
    pub fn full_argv(&self, call: &VerbCall) -> Vec<String> {
        let config = &self.inner.config;
        let mut argv = vec![
            "--contract".to_string(),
            REQUIRED_CONTRACT_MAJOR.to_string(),
        ];
        if let Some(dir) = &config.state_dir {
            argv.push("--state-dir".to_string());
            argv.push(dir.display().to_string());
        }
        if call.session_scoped() {
            if let Some(session) = &self.session {
                argv.push("--session".to_string());
                argv.push(session.clone());
            }
        }
        if let Some(ms) = call.timeout_ms(config.timeout_ms) {
            argv.push("--timeout-ms".to_string());
            argv.push(ms.to_string());
        }
        argv.extend(call.argv());
        argv
    }

    /// Run `call` and return its `data`.
    ///
    /// Input verbs hold this process's lock for the session for the whole
    /// call. A `busy` answer (GuiAssert's own per-session lock was held, so the
    /// verb did not start) is retried once after a short delay. No other
    /// outcome is retried — in particular not
    /// [`GuiAssertError::StateUnknown`], since an input verb must never be
    /// delivered twice.
    pub fn call(&self, call: &VerbCall) -> Result<serde_json::Value, GuiAssertError> {
        let lock = (call.class() == VerbClass::Input).then(|| self.input_lock());
        let _held = lock.as_ref().map(|l| l.lock().unwrap_or_else(|e| e.into_inner()));
        match self.attempt(call) {
            Err(e) if e.is_busy() => {
                std::thread::sleep(BUSY_RETRY_DELAY);
                self.attempt(call)
            }
            other => other,
        }
    }

    /// Run `call` and parse its `data` as `T`.
    pub fn call_typed<T: DeserializeOwned>(&self, call: &VerbCall) -> Result<T, GuiAssertError> {
        let data = self.call(call)?;
        serde_json::from_value(data).map_err(|e| GuiAssertError::Internal {
            verb: call.verb().to_string(),
            message: format!(
                "the `{}` data does not match the contract: {e}",
                call.verb()
            ),
        })
    }

    fn input_lock(&self) -> Arc<Mutex<()>> {
        let mut locks = self.inner.input_locks.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(locks.entry(self.session().to_string()).or_default())
    }

    fn attempt(&self, call: &VerbCall) -> Result<serde_json::Value, GuiAssertError> {
        let argv = self.full_argv(call);
        // GuiAssert enforces `--timeout-ms` itself; the client-side deadline
        // only stops a wedged child or daemon from blocking the caller
        // forever, and its expiry is "outcome unknown" on both transports.
        let deadline = call
            .timeout_ms(self.inner.config.timeout_ms)
            .map(|ms| Instant::now() + Duration::from_millis(ms) + CLIENT_DEADLINE_GRACE);
        let raw: RawOutcome = match self.inner.config.transport {
            TransportKind::Cli => self.inner.cli.run(call.verb(), &argv, call.stdin(), deadline)?,
            TransportKind::Serve => {
                let connection = self.connection()?;
                let id = connection.submit(call.verb(), &argv, call.stdin())?;
                connection.wait(&id, deadline)?.0
            }
        };
        interpret(call.verb(), raw, &self.binary_label())
    }

    /// The live serve connection, starting (or restarting) it when needed.
    ///
    /// A connection whose stream ended is replaced for the *next* request;
    /// the request that was in flight is not replayed.
    pub fn connection(&self) -> Result<Arc<ServeConnection>, GuiAssertError> {
        let mut slot = self.inner.serve.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(connection) = slot.as_ref() {
            if connection.is_alive() {
                return Ok(Arc::clone(connection));
            }
        }
        let config = &self.inner.config;
        let endpoint = match &config.socket {
            Some(path) => ServeEndpoint::Socket(path.clone()),
            None => ServeEndpoint::Spawn {
                binary: config.binary.clone(),
                state_dir: config.state_dir.clone(),
                child_env: config.child_env.clone(),
            },
        };
        let connection = ServeConnection::open(&endpoint)?;
        *slot = Some(Arc::clone(&connection));
        Ok(connection)
    }

    /// The serve daemon's `ready` line (starting it if needed).
    pub fn serve_ready(&self) -> Result<ReadyInfo, GuiAssertError> {
        Ok(self.connection()?.ready().clone())
    }

    /// Send `call` over serve without waiting for it, so it can be cancelled.
    /// Serve transport only.
    pub fn begin(&self, call: &VerbCall) -> Result<InFlight, GuiAssertError> {
        if self.inner.config.transport != TransportKind::Serve {
            return Err(GuiAssertError::Configuration {
                variable: crate::config::TRANSPORT_ENV.to_string(),
                message: "a cancellable request needs the serve transport".to_string(),
            });
        }
        let connection = self.connection()?;
        let id = connection.submit(call.verb(), &self.full_argv(call), call.stdin())?;
        Ok(InFlight {
            connection,
            id,
            verb: call.verb(),
            binary: self.binary_label(),
        })
    }

    /// Shut the serve daemon down (§8.7) and return its summary; `None` when
    /// no daemon was running. The next verb starts a new one.
    pub fn shutdown(&self, drain: bool) -> Result<Option<ShutdownSummary>, GuiAssertError> {
        let connection = self.inner.serve.lock().unwrap_or_else(|e| e.into_inner()).take();
        match connection {
            Some(connection) if connection.is_alive() => connection.shutdown(drain).map(Some),
            _ => Ok(None),
        }
    }

    /// The serve connection's `session-state` events so far.
    pub fn connection_events(&self) -> Vec<ServeEvent> {
        self.inner
            .serve
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|c| c.connection_events())
            .unwrap_or_default()
    }

    // -----------------------------------------------------------------------
    // Typed verbs
    // -----------------------------------------------------------------------

    pub fn version(&self) -> Result<VersionInfo, GuiAssertError> {
        let info: VersionInfo = self.call_typed(&VerbCall::version())?;
        if info.contract.major != REQUIRED_CONTRACT_MAJOR {
            return Err(GuiAssertError::ContractMismatch {
                required_major: REQUIRED_CONTRACT_MAJOR,
                binary: self.binary_label(),
                offered: Some(format!("major {}", info.contract.major)),
                message: "`version` reports another contract major".to_string(),
            });
        }
        Ok(info)
    }

    pub fn capabilities(&self, probe: bool) -> Result<Capabilities, GuiAssertError> {
        self.call_typed(&VerbCall::capabilities(probe))
    }

    pub fn permissions(&self, request: Option<&str>) -> Result<PermissionsData, GuiAssertError> {
        self.call_typed(&VerbCall::permissions(request))
    }

    pub fn session_start(&self, request: &SessionStartRequest) -> Result<Session, GuiAssertError> {
        Ok(self.call_typed::<SessionData>(&VerbCall::session_start(request))?.session)
    }

    pub fn session_list(&self) -> Result<Vec<Session>, GuiAssertError> {
        Ok(self.call_typed::<SessionsData>(&VerbCall::session_list())?.sessions)
    }

    pub fn session_info(&self, id: &str) -> Result<Session, GuiAssertError> {
        Ok(self.call_typed::<SessionData>(&VerbCall::session_info(id))?.session)
    }

    pub fn session_stop(&self, id: &str, force: bool) -> Result<Session, GuiAssertError> {
        Ok(self.call_typed::<SessionData>(&VerbCall::session_stop(id, force))?.session)
    }

    pub fn apps(&self) -> Result<Vec<crate::contract::App>, GuiAssertError> {
        Ok(self.call_typed::<AppsData>(&VerbCall::apps())?.apps)
    }

    pub fn app_launch(&self, request: &AppLaunchRequest) -> Result<AppLaunchData, GuiAssertError> {
        self.call_typed(&VerbCall::app_launch(request))
    }

    pub fn app_quit(&self, pid: i64, force: bool) -> Result<AppQuitData, GuiAssertError> {
        self.call_typed(&VerbCall::app_quit(pid, force))
    }

    pub fn displays(&self) -> Result<Vec<Display>, GuiAssertError> {
        Ok(self.call_typed::<DisplaysData>(&VerbCall::displays())?.displays)
    }

    pub fn windows(&self, query: &WindowsQuery) -> Result<WindowsData, GuiAssertError> {
        self.call_typed(&VerbCall::windows(query))
    }

    pub fn window_focus(&self, window_id: &str) -> Result<Window, GuiAssertError> {
        Ok(self.call_typed::<WindowData>(&VerbCall::window_focus(window_id))?.window)
    }

    pub fn screenshot(
        &self,
        out: &str,
        target: &CaptureTarget,
    ) -> Result<ImageRef, GuiAssertError> {
        Ok(self.call_typed::<ImageData>(&VerbCall::screenshot(out, target))?.image)
    }

    pub fn record(
        &self,
        out: &str,
        duration_ms: u64,
        target: &CaptureTarget,
    ) -> Result<Recording, GuiAssertError> {
        Ok(self
            .call_typed::<RecordingData>(&VerbCall::record(out, duration_ms, target))?
            .recording)
    }

    pub fn record_start(
        &self,
        out: &str,
        target: &CaptureTarget,
    ) -> Result<Recording, GuiAssertError> {
        Ok(self
            .call_typed::<RecordingData>(&VerbCall::record_start(out, target))?
            .recording)
    }

    pub fn record_stop(&self, recording_id: &str) -> Result<Recording, GuiAssertError> {
        Ok(self
            .call_typed::<RecordingData>(&VerbCall::record_stop(recording_id))?
            .recording)
    }

    pub fn recordings(&self) -> Result<Vec<Recording>, GuiAssertError> {
        Ok(self.call_typed::<RecordingsData>(&VerbCall::recordings())?.recordings)
    }

    /// `ocr`. A capture of [`CaptureTarget::PrimaryDisplay`] is sent as
    /// `--display <id>` of the session's primary display (`displays`):
    /// GuiAssert's `ocr` requires one of `--display` / `--window` /
    /// `--region` with `--out` and refuses none (exit 2 /
    /// `missing-argument`; GuiAssert `Desktop-Substrate.md` §7.5, the `ocr`
    /// row), whereas the contract's capture verbs default to the primary
    /// display (§7.5, "Capture"). Agent Harbor's `ah desktop ocr` without
    /// `--region` / `--app` reads the whole primary screen on the native
    /// path, so the binding resolves the default itself (GuiAssert
    /// `Desktop-Substrate.milestones.org`, GS13 spec request (a)).
    pub fn ocr(&self, request: &OcrRequest) -> Result<OcrData, GuiAssertError> {
        match &request.source {
            OcrSource::Capture {
                target: CaptureTarget::PrimaryDisplay,
                out,
            } => {
                let target = CaptureTarget::Display(self.primary_display()?.id);
                self.call_typed(&VerbCall::ocr(&OcrRequest {
                    source: OcrSource::Capture {
                        target,
                        out: out.clone(),
                    },
                    languages: request.languages.clone(),
                }))
            }
            _ => self.call_typed(&VerbCall::ocr(request)),
        }
    }

    /// The session's primary display (`Display.primary`), not-found when
    /// `displays` reports none.
    pub fn primary_display(&self) -> Result<Display, GuiAssertError> {
        self.displays()?
            .into_iter()
            .find(|d| d.primary)
            .ok_or_else(|| GuiAssertError::NotFound {
                verb: "displays".to_string(),
                object: crate::error::NotFoundObject::Display,
                message: format!(
                    "the session `{}` reports no primary display to capture",
                    self.session()
                ),
            })
    }

    pub fn tree(
        &self,
        scope: &TreeScope,
        depth: Option<u32>,
        max_nodes: Option<u32>,
    ) -> Result<TreeData, GuiAssertError> {
        self.call_typed(&VerbCall::tree(scope, depth, max_nodes))
    }

    pub fn find(&self, query: &ElementQuery) -> Result<FindData, GuiAssertError> {
        self.call_typed(&VerbCall::find(query))
    }

    pub fn element(&self, path: &str) -> Result<Node, GuiAssertError> {
        Ok(self.call_typed::<ElementData>(&VerbCall::element(path))?.element)
    }

    pub fn element_action(
        &self,
        path: &str,
        action: ElementAction,
        value: Option<&str>,
    ) -> Result<ElementActionData, GuiAssertError> {
        self.call_typed(&VerbCall::element_action(path, action, value))
    }

    pub fn wait_element(
        &self,
        query: &ElementQuery,
        wait_ms: u64,
        interval_ms: Option<u64>,
    ) -> Result<WaitData, GuiAssertError> {
        self.call_typed(&VerbCall::wait_element(query, wait_ms, interval_ms))
    }

    pub fn move_to(&self, to: crate::contract::Point) -> Result<InputReport, GuiAssertError> {
        Ok(self.call_typed::<InputData>(&VerbCall::move_to(to))?.input)
    }

    pub fn click(&self, request: &ClickRequest) -> Result<InputReport, GuiAssertError> {
        Ok(self.call_typed::<InputData>(&VerbCall::click(request))?.input)
    }

    pub fn drag(&self, request: &DragRequest) -> Result<InputReport, GuiAssertError> {
        Ok(self.call_typed::<InputData>(&VerbCall::drag(request))?.input)
    }

    /// Scroll as `request` asks, in a unit the session's input backend takes.
    ///
    /// A pixel scroll on a backend that scrolls only by notches
    /// (`NOTCH_ONLY_INPUT_BACKENDS`: `linux-xtest`, i.e. an X11 session) is sent as
    /// [`ScrollRequest::in_wheel_notches`]; everything else is sent as given.
    /// See [`GuiAssert::scroll_request_for_session`].
    pub fn scroll(&self, request: &ScrollRequest) -> Result<InputReport, GuiAssertError> {
        let sent = self.scroll_request_for_session(request);
        let outcome = self.call_typed::<InputData>(&VerbCall::scroll(&sent));
        if outcome.is_err() {
            // The session may have been replaced (a new session under the
            // same name, on another backend); ask again next time.
            self.inner
                .input_backends
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(self.session());
        }
        Ok(outcome?.input)
    }

    /// The scroll [`GuiAssert::scroll`] sends for `request` on this session.
    ///
    /// GuiAssert's `linux-xtest` backend refuses `--unit pixel` (exit 4 /
    /// `unsupported-option`: the X core protocol scrolls by notches only), and
    /// Agent Harbor's own scroll amounts are pixels, so without this every
    /// scroll on an X11 or Xvfb session would fail. The session's input
    /// backend is the one `capabilities` reports as selected for it; it is
    /// asked once per session (and again after a failed scroll). When it
    /// cannot be learned the request is sent unchanged, and GuiAssert's own
    /// answer (for a gone session, the same error the scroll would give)
    /// reaches the caller.
    pub fn scroll_request_for_session(&self, request: &ScrollRequest) -> ScrollRequest {
        if request.unit != ScrollUnit::Pixel {
            return request.clone();
        }
        match self.selected_input_backend() {
            Some(backend) if NOTCH_ONLY_INPUT_BACKENDS.contains(&backend.as_str()) => {
                request.in_wheel_notches()
            }
            _ => request.clone(),
        }
    }

    /// The input backend GuiAssert selected for this session, cached per
    /// session id; `None` when `capabilities` failed or names none.
    fn selected_input_backend(&self) -> Option<String> {
        let session = self.session().to_string();
        if let Some(known) = self
            .inner
            .input_backends
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&session)
        {
            return Some(known.clone());
        }
        // Unprobed: the selection is what matters here, and an unprobed
        // `capabilities` starts nothing.
        let backend = self.capabilities(false).ok()?.selected.get("input")?.clone();
        self.inner
            .input_backends
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(session, backend.clone());
        Some(backend)
    }

    // -----------------------------------------------------------------------
    // Vision (pure core: no session, no permission)
    // -----------------------------------------------------------------------

    /// How similar two equally sized PNG images are (`vision-compare`),
    /// optionally per cell of a `(columns, rows)` grid. Different sizes are
    /// [`GuiAssertError::InvalidRequest`]: GuiAssert never resizes.
    pub fn vision_compare(
        &self,
        a: &str,
        b: &str,
        tiles: Option<(u32, u32)>,
    ) -> Result<VisionCompareData, GuiAssertError> {
        self.call_typed(&VerbCall::vision_compare(a, b, tiles))
    }

    /// Split a video or a directory of PNG frames into visually distinct
    /// states (`vision-segment`).
    pub fn vision_segment(
        &self,
        request: &VisionSegmentRequest,
    ) -> Result<VisionSegmentData, GuiAssertError> {
        self.call_typed(&VerbCall::vision_segment(request))
    }

    /// Find windows in a PNG image from its pixels alone (`vision-windows`);
    /// with `ocr`, each with its title-band and inner text. Boxes are image
    /// pixels.
    pub fn vision_windows(
        &self,
        image: &str,
        ocr: bool,
    ) -> Result<VisionWindowsData, GuiAssertError> {
        self.call_typed(&VerbCall::vision_windows(image, ocr))
    }

    /// Type `text` at the session's focus. The text goes over standard input
    /// on both transports; the report carries only its length.
    pub fn type_text(
        &self,
        text: &str,
        interval_ms: Option<u64>,
    ) -> Result<InputReport, GuiAssertError> {
        Ok(self.call_typed::<InputData>(&VerbCall::type_text(text, interval_ms))?.input)
    }

    pub fn key(&self, combo: &str) -> Result<InputReport, GuiAssertError> {
        Ok(self.call_typed::<InputData>(&VerbCall::key(combo))?.input)
    }
}
