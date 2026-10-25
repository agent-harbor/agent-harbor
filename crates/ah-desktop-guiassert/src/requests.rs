// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Typed requests for the verbs Agent Harbor uses, rendered to the contract
//! argv (GuiAssert spec §7.5).
//!
//! A [`VerbCall`] is the transport-neutral form of one invocation: the verb,
//! its arguments, and (for secrets) the text that travels on standard input.
//! Both transports send exactly [`VerbCall::argv`] (behind the same global
//! flags), so the CLI child and the serve `run` request are the same
//! invocation.

use crate::contract::{Lifetime, Point, Rect, SessionKind};

/// Whether a verb mutates a session through its input path. Input verbs are
/// serialized per session inside one Agent Harbor process (spec
/// "Concurrency").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerbClass {
    /// Reads and session management.
    Read,
    /// `move`, `click`, `drag`, `scroll`, `type`, `key`, `element-action`.
    Input,
}

/// One GuiAssert invocation, before the global flags are added.
///
/// Its `Debug` output never shows the standard-input text (typed text and
/// `set-value` values), only its length.
#[derive(Clone, PartialEq, Eq)]
pub struct VerbCall {
    verb: &'static str,
    args: Vec<String>,
    stdin: Option<String>,
    class: VerbClass,
    /// Whether the verb accepts the global `--session` (`version`, the vision
    /// verbs and `ocr --image` touch no session and refuse it).
    session_scoped: bool,
    /// An explicit `--timeout-ms` for this call.
    timeout_ms: Option<u64>,
    /// Whether the configured default timeout may be applied. `wait` opts
    /// out: a `--timeout-ms` not larger than `--wait-ms` is `bad-args`.
    default_timeout: bool,
    /// The `--timeout-ms` used when neither the caller nor the configuration
    /// gives one. Only verbs whose running time grows with their input (the
    /// vision verbs) carry one, so they stay bounded on every path.
    fallback_timeout_ms: Option<u64>,
}

impl VerbCall {
    fn new(verb: &'static str, class: VerbClass) -> Self {
        Self {
            verb,
            args: Vec::new(),
            stdin: None,
            class,
            session_scoped: true,
            timeout_ms: None,
            default_timeout: true,
            fallback_timeout_ms: None,
        }
    }

    fn arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }

    fn flag(self, name: &str, value: impl Into<String>) -> Self {
        self.arg(name).arg(value)
    }

    fn opt_flag(self, name: &str, value: Option<impl Into<String>>) -> Self {
        match value {
            Some(v) => self.flag(name, v),
            None => self,
        }
    }

    fn switch(self, name: &str, on: bool) -> Self {
        if on { self.arg(name) } else { self }
    }

    fn sessionless(mut self) -> Self {
        self.session_scoped = false;
        self
    }

    /// Bound this call with `--timeout-ms` (overrides the configured default).
    pub fn with_timeout_ms(mut self, ms: u64) -> Self {
        self.timeout_ms = Some(ms);
        self
    }

    /// The verb name.
    pub fn verb(&self) -> &'static str {
        self.verb
    }

    /// `[verb, args…]`: exactly what both transports send after the global
    /// flags. Typed text and secret values are never in it.
    pub fn argv(&self) -> Vec<String> {
        let mut argv = Vec::with_capacity(self.args.len() + 1);
        argv.push(self.verb.to_string());
        argv.extend(self.args.iter().cloned());
        argv
    }

    /// The text this call sends on standard input, if any.
    pub fn stdin(&self) -> Option<&str> {
        self.stdin.as_deref()
    }

    pub fn class(&self) -> VerbClass {
        self.class
    }

    pub(crate) fn session_scoped(&self) -> bool {
        self.session_scoped
    }

    pub(crate) fn timeout_ms(&self, default: Option<u64>) -> Option<u64> {
        self.timeout_ms
            .or(if self.default_timeout { default } else { None })
            .or(self.fallback_timeout_ms)
    }
}

impl std::fmt::Debug for VerbCall {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VerbCall")
            .field("verb", &self.verb)
            .field("args", &self.args)
            .field("stdin_len", &self.stdin.as_ref().map(|s| s.chars().count()))
            .field("class", &self.class)
            .field("session_scoped", &self.session_scoped)
            .field("timeout_ms", &self.timeout_ms)
            .finish_non_exhaustive()
    }
}

fn point(p: Point) -> String {
    format!("{},{}", p[0], p[1])
}

fn rect(r: Rect) -> String {
    format!("{},{},{},{}", r[0], r[1], r[2], r[3])
}

// ---------------------------------------------------------------------------
// Meta
// ---------------------------------------------------------------------------

impl VerbCall {
    /// `version`.
    pub fn version() -> Self {
        Self::new("version", VerbClass::Read).sessionless()
    }

    /// `capabilities [--probe]` (for the bound session's backends).
    pub fn capabilities(probe: bool) -> Self {
        Self::new("capabilities", VerbClass::Read).switch("--probe", probe)
    }

    /// `permissions [--request screen-recording|accessibility]`.
    pub fn permissions(request: Option<&str>) -> Self {
        Self::new("permissions", VerbClass::Read).opt_flag("--request", request)
    }
}

// ---------------------------------------------------------------------------
// Sessions and applications
// ---------------------------------------------------------------------------

/// `session-start` arguments.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionStartRequest {
    pub kind: SessionKind,
    /// Becomes the session id (Agent Harbor passes its own `sessionId`).
    pub name: Option<String>,
    /// `(width, height)` of the primary display.
    pub size: Option<(u32, u32)>,
    /// Physical pixels per logical point of the primary display
    /// (`--scale`); `None` leaves GuiAssert's default.
    pub scale: Option<f64>,
    pub lifetime: Lifetime,
    /// Ask for the session's loopback VNC endpoint (`Session.vnc`).
    pub vnc: bool,
}

impl SessionStartRequest {
    /// A detached session of `kind`, with GuiAssert's defaults otherwise.
    pub fn new(kind: SessionKind) -> Self {
        Self {
            kind,
            name: None,
            size: None,
            scale: None,
            lifetime: Lifetime::Detached,
            vnc: false,
        }
    }
}

impl VerbCall {
    /// `session-start --kind <kind> …`.
    pub fn session_start(request: &SessionStartRequest) -> Self {
        let mut call = Self::new("session-start", VerbClass::Read)
            .flag("--kind", request.kind.as_str())
            .opt_flag("--name", request.name.clone());
        if let Some((w, h)) = request.size {
            call = call.flag("--width", w.to_string()).flag("--height", h.to_string());
        }
        if let Some(scale) = request.scale {
            call = call.flag("--scale", scale.to_string());
        }
        call.flag("--lifetime", request.lifetime.as_str()).switch("--vnc", request.vnc)
    }

    /// `session-list`.
    pub fn session_list() -> Self {
        Self::new("session-list", VerbClass::Read)
    }

    /// `session-info <id>`.
    pub fn session_info(id: &str) -> Self {
        Self::new("session-info", VerbClass::Read).arg(id)
    }

    /// `session-stop <id> [--force]`.
    pub fn session_stop(id: &str, force: bool) -> Self {
        Self::new("session-stop", VerbClass::Read).arg(id).switch("--force", force)
    }

    /// `apps`.
    pub fn apps() -> Self {
        Self::new("apps", VerbClass::Read)
    }
}

/// `app-launch` arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppLaunchRequest {
    /// The program and its arguments (Agent Harbor decides them).
    pub argv: Vec<String>,
    pub wait_window_ms: Option<u64>,
    /// `--env KEY=VALUE`, applied over `Session.env`.
    pub env: Vec<(String, String)>,
}

impl VerbCall {
    /// `app-launch [--wait-window-ms N] [--env K=V]… -- <argv…>`.
    pub fn app_launch(request: &AppLaunchRequest) -> Self {
        let mut call = Self::new("app-launch", VerbClass::Read).opt_flag(
            "--wait-window-ms",
            request.wait_window_ms.map(|ms| ms.to_string()),
        );
        for (key, value) in &request.env {
            call = call.flag("--env", format!("{key}={value}"));
        }
        call = call.arg("--");
        for arg in &request.argv {
            call = call.arg(arg.clone());
        }
        call
    }

    /// `app-quit <pid> [--force]`.
    pub fn app_quit(pid: i64, force: bool) -> Self {
        Self::new("app-quit", VerbClass::Read)
            .arg(pid.to_string())
            .switch("--force", force)
    }
}

// ---------------------------------------------------------------------------
// Displays and windows
// ---------------------------------------------------------------------------

/// `windows` filters.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WindowsQuery {
    pub app: Option<String>,
    pub pid: Option<i64>,
    pub title: Option<String>,
    pub title_contains: Option<String>,
    pub all_layers: bool,
    pub include_offscreen: bool,
}

impl VerbCall {
    /// `displays`.
    pub fn displays() -> Self {
        Self::new("displays", VerbClass::Read)
    }

    /// `windows [filters]`.
    pub fn windows(query: &WindowsQuery) -> Self {
        Self::new("windows", VerbClass::Read)
            .opt_flag("--app", query.app.clone())
            .opt_flag("--pid", query.pid.map(|p| p.to_string()))
            .opt_flag("--title", query.title.clone())
            .opt_flag("--title-contains", query.title_contains.clone())
            .switch("--all-layers", query.all_layers)
            .switch("--include-offscreen", query.include_offscreen)
    }

    /// `window-focus <window-id>`.
    pub fn window_focus(window_id: &str) -> Self {
        Self::new("window-focus", VerbClass::Input).arg(window_id)
    }
}

// ---------------------------------------------------------------------------
// Capture and OCR
// ---------------------------------------------------------------------------

/// What a capture verb captures. `PrimaryDisplay` is the contract's default
/// (no target flag).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureTarget {
    PrimaryDisplay,
    Display(String),
    Window(String),
    /// Desktop coordinates `[x, y, w, h]`.
    Region(Rect),
}

impl CaptureTarget {
    fn apply(&self, call: VerbCall) -> VerbCall {
        match self {
            Self::PrimaryDisplay => call,
            Self::Display(id) => call.flag("--display", id.clone()),
            Self::Window(id) => call.flag("--window", id.clone()),
            Self::Region(r) => call.flag("--region", rect(*r)),
        }
    }
}

impl VerbCall {
    /// `screenshot --out <path> [target]`. Agent Harbor always names `--out`
    /// inside the artifact directory it owns.
    pub fn screenshot(out: &str, target: &CaptureTarget) -> Self {
        target.apply(Self::new("screenshot", VerbClass::Read).flag("--out", out))
    }

    /// `record --out <path> --duration-ms N [target]` (blocking).
    pub fn record(out: &str, duration_ms: u64, target: &CaptureTarget) -> Self {
        target.apply(
            Self::new("record", VerbClass::Read)
                .flag("--out", out)
                .flag("--duration-ms", duration_ms.to_string()),
        )
    }

    /// `record-start --out <path> [target]`.
    pub fn record_start(out: &str, target: &CaptureTarget) -> Self {
        target.apply(Self::new("record-start", VerbClass::Read).flag("--out", out))
    }

    /// `record-stop <recording-id>`.
    pub fn record_stop(recording_id: &str) -> Self {
        Self::new("record-stop", VerbClass::Read).arg(recording_id)
    }

    /// `recordings`.
    pub fn recordings() -> Self {
        Self::new("recordings", VerbClass::Read)
    }
}

/// What `ocr` reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OcrSource {
    /// An existing image file (touches no session).
    Image(String),
    /// Capture `target` to `out` first, so the frame the words refer to is
    /// always available.
    Capture { target: CaptureTarget, out: String },
}

/// `ocr` arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OcrRequest {
    pub source: OcrSource,
    /// `--lang` codes; Tesseract `eng` is Agent Harbor's version-1 language.
    pub languages: Vec<String>,
}

impl VerbCall {
    /// `ocr (--image <path> | [target] --out <path>) [--lang …]`.
    pub fn ocr(request: &OcrRequest) -> Self {
        let mut call = Self::new("ocr", VerbClass::Read);
        call = match &request.source {
            OcrSource::Image(path) => call.flag("--image", path.clone()).sessionless(),
            OcrSource::Capture { target, out } => target.apply(call).flag("--out", out.clone()),
        };
        for lang in &request.languages {
            call = call.flag("--lang", lang.clone());
        }
        call
    }
}

// ---------------------------------------------------------------------------
// Vision (pure core; no session, no permission)
// ---------------------------------------------------------------------------

/// The `--timeout-ms` a vision verb runs under when neither the caller nor
/// `AH_GUIASSERT_TIMEOUT_MS` gives one. A vision verb's running time grows
/// with its input (a long video, a directory of many frames), so it is never
/// left unbounded; two minutes is far above what a frame pair or a capture
/// session's frames take, and an expiry is GuiAssert's own exit 7 /
/// `deadline`.
pub const VISION_DEFAULT_TIMEOUT_MS: u64 = 120_000;

/// What `vision-segment` reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SegmentInput {
    /// A video file (needs GuiAssert's media backend, `video-decode`).
    Video(String),
    /// A directory of PNG frames, scored in file-name order.
    Frames(String),
}

/// `vision-segment` arguments. `None` leaves GuiAssert's documented default
/// (spec §7.5: `--threshold` 0.35; frames at `--fps` 1 and unscaled; a video
/// at `--fps` 2 scaled to 320 wide), which the result's `params` reports.
#[derive(Debug, Clone, PartialEq)]
pub struct VisionSegmentRequest {
    pub input: SegmentInput,
    /// The sampling rate of a video, or the rate the frames were taken at.
    pub fps: Option<f64>,
    pub scale_width: Option<u32>,
    /// A new segment starts where `1 - SSIM` of the most-changed cell of a
    /// 4x4 grid exceeds this.
    pub threshold: Option<f64>,
}

impl VisionSegmentRequest {
    /// Segment the PNG frames in `dir`, with GuiAssert's defaults.
    pub fn frames(dir: impl Into<String>) -> Self {
        Self {
            input: SegmentInput::Frames(dir.into()),
            fps: None,
            scale_width: None,
            threshold: None,
        }
    }

    /// Segment the video at `path`, with GuiAssert's defaults.
    pub fn video(path: impl Into<String>) -> Self {
        Self {
            input: SegmentInput::Video(path.into()),
            fps: None,
            scale_width: None,
            threshold: None,
        }
    }
}

/// A path given as a positional argument. GuiAssert's argument parser reads
/// a word starting with `--` as a flag, and a bare `--` as the end of the
/// verb's arguments, so a (relative) path starting with `-` is spelled `./-…`,
/// which names the same file and can never be taken for either.
fn positional_path(path: &str) -> String {
    if path.starts_with('-') {
        format!("./{path}")
    } else {
        path.to_string()
    }
}

impl VerbCall {
    fn vision(verb: &'static str) -> Self {
        let mut call = Self::new(verb, VerbClass::Read).sessionless();
        call.fallback_timeout_ms = Some(VISION_DEFAULT_TIMEOUT_MS);
        call
    }

    /// `vision-compare <a.png> <b.png> [--tiles GXxGY]`. Images of different
    /// sizes are GuiAssert's `bad-args` (they are never resized).
    pub fn vision_compare(a: &str, b: &str, tiles: Option<(u32, u32)>) -> Self {
        Self::vision("vision-compare")
            .arg(positional_path(a))
            .arg(positional_path(b))
            .opt_flag("--tiles", tiles.map(|(gx, gy)| format!("{gx}x{gy}")))
    }

    /// `vision-segment (<video> [--fps F] [--scale-width W] | --frames <dir>)
    /// [--threshold T]`.
    pub fn vision_segment(request: &VisionSegmentRequest) -> Self {
        let call = match &request.input {
            SegmentInput::Video(path) => Self::vision("vision-segment").arg(positional_path(path)),
            SegmentInput::Frames(dir) => {
                Self::vision("vision-segment").flag("--frames", dir.clone())
            }
        };
        call.opt_flag("--fps", request.fps.map(|f| f.to_string()))
            .opt_flag("--scale-width", request.scale_width.map(|w| w.to_string()))
            .opt_flag("--threshold", request.threshold.map(|t| t.to_string()))
    }

    /// `vision-windows <image.png> [--ocr]`. With `ocr` each window also
    /// carries its title-band and inner text, read by GuiAssert's OCR.
    pub fn vision_windows(image: &str, ocr: bool) -> Self {
        Self::vision("vision-windows").arg(positional_path(image)).switch("--ocr", ocr)
    }
}

// ---------------------------------------------------------------------------
// Accessibility tree
// ---------------------------------------------------------------------------

/// Which application a tree read covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TreeScope {
    Pid(i64),
    /// `App.name`, exact; an ambiguous name is `bad-args` with candidates.
    App(String),
    Window(String),
    Focused,
}

impl TreeScope {
    fn apply(&self, call: VerbCall) -> VerbCall {
        match self {
            Self::Pid(pid) => call.flag("--pid", pid.to_string()),
            Self::App(name) => call.flag("--app", name.clone()),
            Self::Window(id) => call.flag("--window", id.clone()),
            Self::Focused => call.arg("--focused"),
        }
    }
}

/// `find` and `wait --element` filters (the contract's matching rules).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ElementQuery {
    /// `None` searches every application (`find`'s default).
    pub scope: Option<TreeScope>,
    pub role: Option<String>,
    pub name: Option<String>,
    pub name_contains: Option<String>,
    pub ignore_case: bool,
    pub states: Vec<String>,
    pub limit: Option<u32>,
}

impl ElementQuery {
    fn apply(&self, mut call: VerbCall) -> VerbCall {
        if let Some(scope) = &self.scope {
            // `find` takes `--pid | --app | --window`; `--focused` is the
            // tree's own scope and is not a find filter.
            if *scope != TreeScope::Focused {
                call = scope.apply(call);
            }
        }
        call = call
            .opt_flag("--role", self.role.clone())
            .opt_flag("--name", self.name.clone())
            .opt_flag("--name-contains", self.name_contains.clone())
            .switch("--ignore-case", self.ignore_case);
        for state in &self.states {
            call = call.flag("--state", state.clone());
        }
        call.opt_flag("--limit", self.limit.map(|l| l.to_string()))
    }
}

/// An `element-action` action (§7.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElementAction {
    Press,
    Focus,
    SetValue,
    Increment,
    Decrement,
    Expand,
    Collapse,
    Select,
    ShowMenu,
    ScrollToVisible,
}

impl ElementAction {
    /// The contract spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Press => "press",
            Self::Focus => "focus",
            Self::SetValue => "set-value",
            Self::Increment => "increment",
            Self::Decrement => "decrement",
            Self::Expand => "expand",
            Self::Collapse => "collapse",
            Self::Select => "select",
            Self::ShowMenu => "show-menu",
            Self::ScrollToVisible => "scroll-to-visible",
        }
    }
}

impl VerbCall {
    /// `tree <scope> [--depth N] [--max-nodes N]`.
    pub fn tree(scope: &TreeScope, depth: Option<u32>, max_nodes: Option<u32>) -> Self {
        scope
            .apply(Self::new("tree", VerbClass::Read))
            .opt_flag("--depth", depth.map(|d| d.to_string()))
            .opt_flag("--max-nodes", max_nodes.map(|n| n.to_string()))
    }

    /// `find [filters]`.
    pub fn find(query: &ElementQuery) -> Self {
        query.apply(Self::new("find", VerbClass::Read))
    }

    /// `element <path>`.
    pub fn element(path: &str) -> Self {
        Self::new("element", VerbClass::Read).arg(path)
    }

    /// `element-action <path> <action>`. A `set-value` value always travels
    /// over standard input (`--value-stdin`, change request C14), never in
    /// `argv`: Agent Harbor cannot tell a secret value from any other, so it
    /// treats them all as one. An empty value clears the field (C16).
    pub fn element_action(path: &str, action: ElementAction, value: Option<&str>) -> Self {
        let mut call = Self::new("element-action", VerbClass::Input).arg(path).arg(action.as_str());
        if action == ElementAction::SetValue {
            call = call.arg("--value-stdin");
            call.stdin = Some(value.unwrap_or_default().to_string());
        }
        call
    }

    /// `wait --element <filters> --wait-ms N [--interval-ms N]`.
    pub fn wait_element(query: &ElementQuery, wait_ms: u64, interval_ms: Option<u64>) -> Self {
        let mut call = query
            .apply(Self::new("wait", VerbClass::Read).arg("--element"))
            .flag("--wait-ms", wait_ms.to_string())
            .opt_flag("--interval-ms", interval_ms.map(|i| i.to_string()));
        call.default_timeout = false;
        call
    }
}

// ---------------------------------------------------------------------------
// Input
// ---------------------------------------------------------------------------

/// A pointer button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerButton {
    Left,
    Right,
    Middle,
}

impl PointerButton {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
            Self::Middle => "middle",
        }
    }
}

/// `click` arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClickRequest {
    pub at: Point,
    pub button: PointerButton,
    pub count: u32,
    /// Canonical or accepted modifier names (`ctrl`, `shift`, `cmd`, …).
    pub modifiers: Vec<String>,
}

/// `drag` arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DragRequest {
    pub from: Point,
    pub to: Point,
    /// Waypoints between `from` and `to` (change request C17).
    pub path: Vec<Point>,
    pub button: Option<PointerButton>,
    /// How long the whole drag takes (`--duration-ms`); `None` leaves
    /// GuiAssert's default. Agent Harbor's human-cadence motion sets it to
    /// the duration of the path it generated.
    pub duration_ms: Option<u64>,
}

/// The unit of a scroll.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollUnit {
    /// Wheel notches (`--unit line`).
    Line,
    /// Logical pixels, scrolled smoothly (`--unit pixel`).
    Pixel,
}

/// Logical pixels per wheel notch, used to express a pixel scroll in notches
/// for an input backend that only scrolls by notches.
///
/// 15 is the conventional axis value of one wheel click on Wayland
/// (`wl_pointer.axis`; libinput reports a 15° click as a 15-unit step:
/// <https://wayland.freedesktop.org/libinput/doc/latest/wheel-api.html>), and
/// it is what GuiAssert's own Linux Wayland input backends send for one
/// `--unit line` notch. Converting with the same factor keeps a scroll of N
/// pixels about as far on an X11 session as on a Wayland one.
pub const PIXELS_PER_WHEEL_NOTCH: i64 = 15;

/// `scroll` arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScrollRequest {
    pub at: Point,
    pub dx: i64,
    pub dy: i64,
    pub unit: ScrollUnit,
}

impl ScrollRequest {
    /// The same scroll expressed in wheel notches (`--unit line`).
    ///
    /// A pixel amount becomes the nearest whole number of notches
    /// ([`PIXELS_PER_WHEEL_NOTCH`] each), keeping its sign, and never rounds
    /// a non-zero amount down to zero: a requested scroll always moves. A
    /// request already in lines is returned unchanged.
    pub fn in_wheel_notches(&self) -> Self {
        if self.unit == ScrollUnit::Line {
            return self.clone();
        }
        Self {
            at: self.at,
            dx: pixels_to_notches(self.dx),
            dy: pixels_to_notches(self.dy),
            unit: ScrollUnit::Line,
        }
    }
}

/// `pixels` as the nearest whole number of notches, at least one for a
/// non-zero amount, with the same sign. Saturating, so no input overflows.
fn pixels_to_notches(pixels: i64) -> i64 {
    let magnitude = pixels.unsigned_abs();
    let step = PIXELS_PER_WHEEL_NOTCH.unsigned_abs();
    // Round half up: (m + step/2) / step, without overflowing near u64::MAX.
    let rounded = magnitude / step + u64::from(magnitude % step >= step.div_ceil(2));
    let notches = if magnitude == 0 { 0 } else { rounded.max(1) };
    let notches = i64::try_from(notches).unwrap_or(i64::MAX);
    if pixels < 0 { -notches } else { notches }
}

impl VerbCall {
    /// `move --to x,y`.
    pub fn move_to(to: Point) -> Self {
        Self::new("move", VerbClass::Input).flag("--to", point(to))
    }

    /// `click --at x,y [--button b] [--count N] [--modifiers m,…]`.
    pub fn click(request: &ClickRequest) -> Self {
        let mut call = Self::new("click", VerbClass::Input)
            .flag("--at", point(request.at))
            .flag("--button", request.button.as_str());
        if request.count != 1 {
            call = call.flag("--count", request.count.to_string());
        }
        if !request.modifiers.is_empty() {
            call = call.flag("--modifiers", request.modifiers.join(","));
        }
        call
    }

    /// `drag --from x,y --to x,y [--path …] [--button b]`.
    pub fn drag(request: &DragRequest) -> Self {
        let mut call = Self::new("drag", VerbClass::Input)
            .flag("--from", point(request.from))
            .flag("--to", point(request.to));
        if !request.path.is_empty() {
            let path: Vec<String> = request.path.iter().copied().map(point).collect();
            call = call.flag("--path", path.join(";"));
        }
        call.opt_flag("--button", request.button.map(PointerButton::as_str)).opt_flag(
            "--duration-ms",
            request.duration_ms.map(|ms| ms.to_string()),
        )
    }

    /// `scroll --at x,y --dx N --dy N --unit line|pixel`.
    pub fn scroll(request: &ScrollRequest) -> Self {
        Self::new("scroll", VerbClass::Input)
            .flag("--at", point(request.at))
            .flag("--dx", request.dx.to_string())
            .flag("--dy", request.dy.to_string())
            .flag(
                "--unit",
                match request.unit {
                    ScrollUnit::Line => "line",
                    ScrollUnit::Pixel => "pixel",
                },
            )
    }

    /// `type --stdin [--interval-ms N]`, with `text` on standard input: the
    /// text is never in `argv` on either transport (C14).
    pub fn type_text(text: &str, interval_ms: Option<u64>) -> Self {
        let mut call = Self::new("type", VerbClass::Input)
            .arg("--stdin")
            .opt_flag("--interval-ms", interval_ms.map(|i| i.to_string()));
        call.stdin = Some(text.to_string());
        call
    }

    /// `key <combo>` (names from the contract's key table).
    pub fn key(combo: &str) -> Self {
        Self::new("key", VerbClass::Input).arg(combo)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_text_and_values_travel_on_stdin_only() {
        let secret = "correct horse battery staple";
        let call = VerbCall::type_text(secret, None);
        assert_eq!(call.argv(), ["type", "--stdin"]);
        assert_eq!(call.stdin(), Some(secret));
        assert!(
            !format!("{call:?}").contains(secret),
            "Debug never shows the text"
        );

        let call = VerbCall::element_action(
            "/app[1]/text-field[0]",
            ElementAction::SetValue,
            Some(secret),
        );
        assert!(!call.argv().iter().any(|a| a.contains(secret)));
        assert_eq!(call.stdin(), Some(secret));

        // Clearing sends the empty string, still over stdin.
        let call = VerbCall::element_action("/p", ElementAction::SetValue, None);
        assert_eq!(
            call.argv(),
            ["element-action", "/p", "set-value", "--value-stdin"]
        );
        assert_eq!(call.stdin(), Some(""));

        let call = VerbCall::element_action("/p", ElementAction::Press, None);
        assert_eq!(call.stdin(), None);
    }

    #[test]
    fn argv_follows_the_contract_spellings() {
        assert_eq!(
            VerbCall::click(&ClickRequest {
                at: [10, 20],
                button: PointerButton::Left,
                count: 2,
                modifiers: vec!["ctrl".into(), "shift".into()],
            })
            .argv(),
            [
                "click",
                "--at",
                "10,20",
                "--button",
                "left",
                "--count",
                "2",
                "--modifiers",
                "ctrl,shift"
            ]
        );
        assert_eq!(
            VerbCall::screenshot("/o.png", &CaptureTarget::Region([1, 2, 3, 4])).argv(),
            ["screenshot", "--out", "/o.png", "--region", "1,2,3,4"]
        );
        assert_eq!(
            VerbCall::drag(&DragRequest {
                from: [0, 0],
                to: [5, 5],
                path: vec![[1, 1], [2, 3]],
                button: None,
                duration_ms: None,
            })
            .argv(),
            ["drag", "--from", "0,0", "--to", "5,5", "--path", "1,1;2,3"]
        );
        assert_eq!(
            VerbCall::drag(&DragRequest {
                from: [0, 0],
                to: [5, 5],
                path: Vec::new(),
                button: None,
                duration_ms: Some(420),
            })
            .argv(),
            [
                "drag",
                "--from",
                "0,0",
                "--to",
                "5,5",
                "--duration-ms",
                "420"
            ]
        );
        let mut start = SessionStartRequest::new(SessionKind::Headless);
        start.name = Some("d-0123456789ab".into());
        start.size = Some((1280, 800));
        start.scale = Some(2.0);
        start.vnc = true;
        assert_eq!(
            VerbCall::session_start(&start).argv(),
            [
                "session-start",
                "--kind",
                "headless",
                "--name",
                "d-0123456789ab",
                "--width",
                "1280",
                "--height",
                "800",
                "--scale",
                "2",
                "--lifetime",
                "detached",
                "--vnc"
            ]
        );
        assert_eq!(
            VerbCall::app_launch(&AppLaunchRequest {
                argv: vec!["/bin/app".into(), "--flag".into()],
                wait_window_ms: Some(500),
                env: vec![("K".into(), "V".into())],
            })
            .argv(),
            [
                "app-launch",
                "--wait-window-ms",
                "500",
                "--env",
                "K=V",
                "--",
                "/bin/app",
                "--flag"
            ]
        );
        assert_eq!(
            VerbCall::find(&ElementQuery {
                role: Some("label".into()),
                name_contains: Some("Submitted".into()),
                ignore_case: true,
                ..ElementQuery::default()
            })
            .argv(),
            [
                "find",
                "--role",
                "label",
                "--name-contains",
                "Submitted",
                "--ignore-case"
            ]
        );
    }

    #[test]
    fn vision_verbs_are_sessionless_bounded_reads() {
        let compare = VerbCall::vision_compare("/a.png", "--b.png", Some((4, 3)));
        assert_eq!(
            compare.argv(),
            ["vision-compare", "/a.png", "./--b.png", "--tiles", "4x3"]
        );
        let segment = VerbCall::vision_segment(&VisionSegmentRequest {
            threshold: Some(0.1),
            fps: Some(2.5),
            ..VisionSegmentRequest::frames("/frames")
        });
        assert_eq!(
            segment.argv(),
            [
                "vision-segment",
                "--frames",
                "/frames",
                "--fps",
                "2.5",
                "--threshold",
                "0.1"
            ]
        );
        assert_eq!(
            VerbCall::vision_segment(&VisionSegmentRequest {
                scale_width: Some(320),
                ..VisionSegmentRequest::video("/v.mp4")
            })
            .argv(),
            ["vision-segment", "/v.mp4", "--scale-width", "320"]
        );
        let windows = VerbCall::vision_windows("/f.png", true);
        assert_eq!(windows.argv(), ["vision-windows", "/f.png", "--ocr"]);

        for call in [&compare, &segment, &windows] {
            assert!(!call.session_scoped(), "{call:?} refuses --session");
            assert_eq!(call.class(), VerbClass::Read);
            // Bounded even with no configured default, and the configured
            // default or the caller's own deadline still wins.
            assert_eq!(call.timeout_ms(None), Some(VISION_DEFAULT_TIMEOUT_MS));
            assert_eq!(call.timeout_ms(Some(5)), Some(5));
            assert_eq!(call.clone().with_timeout_ms(9).timeout_ms(Some(5)), Some(9));
        }
        // Other verbs stay as they were: no deadline unless one is configured.
        assert_eq!(VerbCall::apps().timeout_ms(None), None);
    }

    #[test]
    fn pixel_scrolls_convert_to_the_nearest_notch() {
        let pixels = |dx, dy| ScrollRequest {
            at: [5, 6],
            dx,
            dy,
            unit: ScrollUnit::Pixel,
        };
        let notches = |r: ScrollRequest| {
            let n = r.in_wheel_notches();
            assert_eq!(n.unit, ScrollUnit::Line);
            assert_eq!(n.at, [5, 6]);
            (n.dx, n.dy)
        };
        assert_eq!(notches(pixels(0, 45)), (0, 3));
        assert_eq!(notches(pixels(0, -45)), (0, -3));
        assert_eq!(notches(pixels(22, 23)), (1, 2), "rounds to the nearest");
        assert_eq!(notches(pixels(1, -1)), (1, -1), "never rounds to no scroll");
        assert_eq!(notches(pixels(0, 0)), (0, 0));
        assert_eq!(notches(pixels(120, 0)), (8, 0));
        let (_, huge) = notches(pixels(0, i64::MIN));
        assert!(huge < 0, "no overflow at the extremes");
        let lines = ScrollRequest {
            unit: ScrollUnit::Line,
            ..pixels(0, 3)
        };
        assert_eq!(
            lines.in_wheel_notches(),
            lines,
            "lines are left as they are"
        );
        assert_eq!(
            VerbCall::scroll(&pixels(0, 45).in_wheel_notches()).argv(),
            [
                "scroll", "--at", "5,6", "--dx", "0", "--dy", "3", "--unit", "line"
            ]
        );
    }

    #[test]
    fn sessionless_verbs_and_wait_timeouts_are_marked() {
        assert!(!VerbCall::version().session_scoped());
        assert!(
            !VerbCall::ocr(&OcrRequest {
                source: OcrSource::Image("/a.png".into()),
                languages: vec![],
            })
            .session_scoped()
        );
        assert!(VerbCall::windows(&WindowsQuery::default()).session_scoped());
        let wait = VerbCall::wait_element(&ElementQuery::default(), 100, None);
        assert_eq!(wait.timeout_ms(Some(5000)), None);
        assert_eq!(VerbCall::apps().timeout_ms(Some(5000)), Some(5000));
        assert_eq!(
            VerbCall::apps().with_timeout_ms(7).timeout_ms(Some(5000)),
            Some(7)
        );
    }
}
