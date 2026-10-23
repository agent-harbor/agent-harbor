// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Typed mirror of the `guiassert-desktop/1` wire objects.
//!
//! The authority is GuiAssert's `Planned-Work/Desktop-Substrate.md`
//! (<https://github.com/metacraft-labs/GuiAssert/blob/agents/Planned-Work/Desktop-Substrate.md>):
//! §7.2 (the envelope), §7.4 (serialization rules) and §7.5 (the objects and
//! each verb's `data`). This module only *parses*; it holds no desktop logic.
//!
//! # How strict the parsing is, and why
//!
//! The contract is strict in two ways a consumer can rely on, and lenient in
//! one it must tolerate:
//!
//! * **Every key is always present** (§7.4: "Absent optional values are
//!   `null`, never omitted, so a key's presence does not depend on the
//!   backend"). Nullable keys are therefore parsed with [`nullable`], which
//!   — unlike serde's default handling of `Option` — rejects a *missing* key.
//!   A response that lacks a documented key is a contract violation, and the
//!   binding reports it as an internal error rather than inventing `None`.
//! * **Closed vocabularies are closed** where the contract does not list them
//!   as extensible (session kinds and states, lifetimes, delivery, feature and
//!   permission states). They are Rust enums, and an unknown value fails the
//!   parse.
//! * **Unknown keys are ignored** (§7.2: "Consumers must ignore unknown keys in
//!   responses (minor versions add keys)"). No response type uses
//!   `deny_unknown_fields`. Vocabularies a minor version may extend (feature
//!   names, `reason`s, backend names, roles) stay strings.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize};

/// The contract name `version` and the serve `ready` line report.
pub const CONTRACT_NAME: &str = "guiassert-desktop";

/// The contract major this binding speaks (spec "Contract version"). Any
/// minor is accepted.
pub const REQUIRED_CONTRACT_MAJOR: u32 = 1;

/// The serve protocol version carried as `"v"` in every serve message
/// (§8.2); it moves with the contract major.
pub const SERVE_PROTOCOL_VERSION: u64 = 1;

/// Deserialize a key that the contract always writes but whose value may be
/// `null`.
///
/// Used with `#[serde(deserialize_with = "nullable")]` and **without**
/// `#[serde(default)]`: serde then reports a missing key as an error instead of
/// silently producing `None`, which is what §7.4's "never omitted" rule needs.
pub(crate) fn nullable<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer)
}

/// `[x, y, w, h]` in integer units (§5).
pub type Rect = [i64; 4];

/// `[x, y]` in integer units (§5).
pub type Point = [i64; 2];

// ---------------------------------------------------------------------------
// The envelope (§7.2)
// ---------------------------------------------------------------------------

/// The `error` object of a failure envelope.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WireError {
    /// The frozen exit code (§7.3); equals the process exit code.
    pub code: i64,
    /// The kind, 1:1 with `code`.
    pub kind: String,
    /// Human text. Carried to the user unchanged; **never** branched on.
    pub message: String,
    /// The machine-readable sub-reason, from the closed per-kind set of §7.3.
    #[serde(deserialize_with = "nullable")]
    pub reason: Option<String>,
    /// What the operator can do.
    #[serde(deserialize_with = "nullable")]
    pub remedy: Option<String>,
    /// Reason-specific details (`feature`, `module`, `backend`, `pids`, …).
    #[serde(deserialize_with = "nullable")]
    pub details: Option<serde_json::Value>,
}

impl WireError {
    /// `details.feature`, the closed-vocabulary capability name every exit 4
    /// and exit 6 envelope carries (§7.2), when present and a string.
    pub fn feature(&self) -> Option<&str> {
        self.details.as_ref()?.get("feature")?.as_str()
    }
}

/// A parsed envelope: the verb and either its `data` or its `error`.
#[derive(Debug, Clone, PartialEq)]
pub struct Envelope {
    /// The canonical verb name (or the token as given, or `""`).
    pub verb: String,
    /// `Ok(data)` for `"ok": true`, `Err(error)` for `"ok": false`.
    pub outcome: Result<serde_json::Value, WireError>,
}

/// The raw two-shape envelope, parsed before the `ok` flag is checked.
#[derive(Deserialize)]
struct RawEnvelope {
    ok: bool,
    verb: String,
    #[serde(default)]
    data: Option<serde_json::Value>,
    #[serde(default)]
    error: Option<WireError>,
}

impl Envelope {
    /// Parse an envelope from its JSON value.
    ///
    /// The CLI's stdout line and serve's `result.envelope` are byte-identical
    /// for the same argv and state (§8.3), and both reach this one function,
    /// so the two transports cannot disagree about what an envelope means.
    pub fn from_value(value: serde_json::Value) -> Result<Self, String> {
        let raw: RawEnvelope =
            serde_json::from_value(value).map_err(|e| format!("not a contract envelope: {e}"))?;
        let outcome = match (raw.ok, raw.data, raw.error) {
            (true, Some(data), None) if data.is_object() => Ok(data),
            (true, _, _) => {
                return Err(
                    "an \"ok\": true envelope must carry a `data` object and no `error`"
                        .to_string(),
                );
            }
            (false, None, Some(error)) => Err(error),
            (false, _, _) => {
                return Err(
                    "an \"ok\": false envelope must carry an `error` object and no `data`"
                        .to_string(),
                );
            }
        };
        Ok(Self {
            verb: raw.verb,
            outcome,
        })
    }
}

// ---------------------------------------------------------------------------
// Common objects (§7.5)
// ---------------------------------------------------------------------------

/// A display of a session.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Display {
    pub id: String,
    #[serde(deserialize_with = "nullable")]
    pub name: Option<String>,
    /// Desktop coordinates (§5).
    pub bounds: Rect,
    /// Physical pixels per logical point.
    pub scale: f64,
    pub primary: bool,
    #[serde(rename = "virtual")]
    pub is_virtual: bool,
}

/// A top-level window.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Window {
    pub id: String,
    pub pid: i64,
    pub app: String,
    #[serde(deserialize_with = "nullable")]
    pub app_id: Option<String>,
    #[serde(deserialize_with = "nullable")]
    pub title: Option<String>,
    /// The document the window shows (macOS `AXDocument`), change request C4.
    #[serde(deserialize_with = "nullable")]
    pub document: Option<String>,
    /// Desktop coordinates (§5).
    pub bounds: Rect,
    #[serde(deserialize_with = "nullable")]
    pub display: Option<String>,
    pub layer: i64,
    pub on_screen: bool,
    pub focused: bool,
    pub minimized: bool,
}

/// A running application.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct App {
    pub pid: i64,
    pub name: String,
    #[serde(deserialize_with = "nullable")]
    pub bundle_id: Option<String>,
    #[serde(deserialize_with = "nullable")]
    pub app_id: Option<String>,
    pub frontmost: bool,
    pub hidden: bool,
    /// Whether the application exposes an accessibility tree (C5); `None`
    /// when that cannot be determined (never `false` for "could not look").
    #[serde(deserialize_with = "nullable")]
    pub accessible: Option<bool>,
}

/// Which properties a session isolates (§6.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub struct Isolation {
    pub pixels: bool,
    pub input: bool,
    pub clipboard: bool,
}

/// The kind of a session (§6.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SessionKind {
    Host,
    VirtualDisplay,
    Isolated,
    Headless,
}

impl SessionKind {
    /// The contract spelling, as `session-start --kind` takes it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::VirtualDisplay => "virtual-display",
            Self::Isolated => "isolated",
            Self::Headless => "headless",
        }
    }
}

/// The lifecycle state of a session (§7.5 `Session.state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SessionState {
    Starting,
    Running,
    Stopping,
    Stopped,
    Error,
}

/// Who owns a session's lifetime (§6.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Lifetime {
    /// Kept until `session-stop` (the default).
    Detached,
    /// Stopped when the serve connection that started it closes; serve only.
    Owner,
}

impl Lifetime {
    /// The contract spelling, as `session-start --lifetime` takes it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Detached => "detached",
            Self::Owner => "owner",
        }
    }
}

/// A session's optional loopback VNC endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct VncEndpoint {
    pub host: String,
    pub port: u16,
}

/// The backends a session's verbs run on.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct SessionBackends {
    pub capture: String,
    pub tree: String,
    pub input: String,
}

/// A desktop session (§6.1, §7.5).
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub id: String,
    #[serde(deserialize_with = "nullable")]
    pub name: Option<String>,
    pub kind: SessionKind,
    pub backend: String,
    /// `macos`, `linux`, `windows` or `fixture`.
    pub platform: String,
    pub state: SessionState,
    #[serde(deserialize_with = "nullable")]
    pub state_reason: Option<String>,
    pub lifetime: Lifetime,
    pub isolation: Isolation,
    pub displays: Vec<Display>,
    /// Every variable a process in the session needs set.
    pub env: BTreeMap<String, String>,
    /// Every variable a process in the session must not inherit (C6).
    pub env_unset: Vec<String>,
    #[serde(deserialize_with = "nullable")]
    pub vnc: Option<VncEndpoint>,
    pub backends: SessionBackends,
    pub created_at: String,
    #[serde(deserialize_with = "nullable")]
    pub host_pid: Option<i64>,
}

/// Where a captured image came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ImageSourceKind {
    Display,
    Window,
    WindowCrop,
    Region,
    File,
}

/// `ImageRef.source` and `Recording.source`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct ImageSource {
    pub kind: ImageSourceKind,
    #[serde(deserialize_with = "nullable")]
    pub id: Option<String>,
    #[serde(deserialize_with = "nullable")]
    pub session: Option<String>,
}

/// A captured image file and the geometry that maps it to the desktop.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageRef {
    /// Where GuiAssert wrote the image (the caller's `--out`).
    pub path: String,
    pub format: String,
    pub width: i64,
    pub height: i64,
    /// Physical pixels per logical point.
    pub scale: f64,
    /// Desktop coordinates of the image's top-left pixel.
    pub origin: Point,
    pub sha256: String,
    pub captured_at: String,
    pub source: ImageSource,
}

impl ImageRef {
    /// Map an image-pixel point to desktop coordinates:
    /// `desktop = origin + image / scale` (§5). The binding never guesses a
    /// scale; it uses the one the capture reported.
    pub fn desktop_point(&self, image_x: f64, image_y: f64) -> (f64, f64) {
        (
            self.origin[0] as f64 + image_x / self.scale,
            self.origin[1] as f64 + image_y / self.scale,
        )
    }

    /// Map an image-pixel rectangle to a desktop rectangle `[x, y, w, h]`.
    pub fn desktop_rect(&self, rect: Rect) -> [f64; 4] {
        let (x, y) = self.desktop_point(rect[0] as f64, rect[1] as f64);
        [
            x,
            y,
            rect[2] as f64 / self.scale,
            rect[3] as f64 / self.scale,
        ]
    }
}

/// The state of a recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RecordingState {
    Recording,
    Stopped,
    Failed,
}

/// A recording (§7.5).
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Recording {
    pub id: String,
    pub path: String,
    pub state: RecordingState,
    /// `mp4` or `png-sequence`.
    pub format: String,
    pub width: i64,
    pub height: i64,
    pub fps: f64,
    /// Measured from the finalized file (C12).
    #[serde(deserialize_with = "nullable")]
    pub duration_ms: Option<i64>,
    #[serde(deserialize_with = "nullable")]
    pub frames: Option<i64>,
    pub source: ImageSource,
    pub started_at: String,
    #[serde(deserialize_with = "nullable")]
    pub stopped_at: Option<String>,
}

/// One OCR word. `bbox` is in **image pixels** of the captured file.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct OcrWord {
    pub text: String,
    /// 0–100.
    pub confidence: f64,
    pub bbox: Rect,
    pub line: i64,
    pub block: i64,
}

impl OcrWord {
    /// The word's box in desktop coordinates, through the image it was read
    /// from (spec "Coordinates").
    pub fn desktop_bounds(&self, image: &ImageRef) -> [f64; 4] {
        image.desktop_rect(self.bbox)
    }

    /// The desktop point at the centre of the word: where `click --at`
    /// reaches it.
    pub fn desktop_center(&self, image: &ImageRef) -> (f64, f64) {
        let [x, y, w, h] = self.desktop_bounds(image);
        (x + w / 2.0, y + h / 2.0)
    }
}

/// An accessibility node (`Element` is a node with no children).
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Node {
    /// `/app[<pid>]/<role>[<i>]/…` (§7.5).
    pub path: String,
    /// The normalized role vocabulary (`button`, `text-field`, …).
    pub role: String,
    pub native_role: String,
    #[serde(deserialize_with = "nullable")]
    pub name: Option<String>,
    /// `null` for a protected field (C3).
    #[serde(deserialize_with = "nullable")]
    pub value: Option<String>,
    /// The node's text content (C2); `null` for a protected field.
    #[serde(deserialize_with = "nullable")]
    pub text: Option<String>,
    #[serde(deserialize_with = "nullable")]
    pub description: Option<String>,
    /// Desktop coordinates (C1), or `null` when unmappable.
    #[serde(deserialize_with = "nullable")]
    pub bounds: Option<Rect>,
    pub states: Vec<String>,
    pub actions: Vec<String>,
    pub child_count: i64,
    pub children: Vec<Node>,
}

/// How input reached the target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Delivery {
    Injected,
    Posted,
}

/// What an input verb delivered (not what the application did).
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct InputReport {
    pub kind: String,
    #[serde(deserialize_with = "nullable")]
    pub at: Option<Point>,
    #[serde(deserialize_with = "nullable")]
    pub to: Option<Point>,
    #[serde(deserialize_with = "nullable")]
    pub button: Option<String>,
    #[serde(deserialize_with = "nullable")]
    pub count: Option<i64>,
    /// `type` only: the number of characters typed (never the characters).
    #[serde(deserialize_with = "nullable")]
    pub length: Option<i64>,
    /// `key` only: the normalized combination.
    #[serde(deserialize_with = "nullable")]
    pub keys: Option<String>,
    /// `drag` only: every vertex delivered with the button held.
    #[serde(deserialize_with = "nullable")]
    pub path: Option<Vec<Point>>,
    pub delivery: Delivery,
    pub session: String,
}

// ---------------------------------------------------------------------------
// Meta verbs
// ---------------------------------------------------------------------------

/// `guiassert-desktop/<major>.<minor>`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct ContractVersion {
    pub name: String,
    pub major: u32,
    pub minor: u32,
}

/// The backends compiled into the binary, per module.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct CompiledBackends {
    pub capture: Vec<String>,
    pub ocr: Vec<String>,
    pub tree: Vec<String>,
    pub input: Vec<String>,
    pub session: Vec<String>,
    pub media: Vec<String>,
}

/// `version` data.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct VersionInfo {
    /// GuiAssert's own version.
    pub guiassert: String,
    pub contract: ContractVersion,
    pub platform: String,
    pub arch: String,
    pub compiled: CompiledBackends,
}

/// The state of one feature (§7.5 "Features").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FeatureState {
    Supported,
    Available,
    Degraded,
    Unavailable,
}

/// One entry of `capabilities.features`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct FeatureReport {
    /// A name from the feature vocabulary (a minor version may add names).
    pub feature: String,
    pub backend: String,
    pub state: FeatureState,
    #[serde(deserialize_with = "nullable")]
    pub reason: Option<String>,
    #[serde(deserialize_with = "nullable")]
    pub remedy: Option<String>,
}

/// The state of one OS permission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PermissionState {
    Granted,
    Denied,
    NotDetermined,
    NotApplicable,
    Unknown,
}

/// `Permissions` (§7.5 `permissions`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Permissions {
    pub screen_recording: PermissionState,
    pub accessibility: PermissionState,
    pub input_synthesis: PermissionState,
    pub desktop_access: PermissionState,
    /// The bundle or binary the OS evaluates.
    #[serde(deserialize_with = "nullable")]
    pub identity: Option<String>,
}

/// `capabilities` data.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Capabilities {
    pub platform: String,
    /// The backend selected per module.
    pub selected: BTreeMap<String, String>,
    pub features: Vec<FeatureReport>,
    pub permissions: Permissions,
}

/// `permissions` data.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct PermissionsData {
    pub permissions: Permissions,
    #[serde(deserialize_with = "nullable")]
    pub requested: Option<String>,
}

// ---------------------------------------------------------------------------
// Per-verb `data` shapes
// ---------------------------------------------------------------------------

/// `session-start`, `session-info`, `session-stop` data.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct SessionData {
    pub session: Session,
}

/// `session-list` data.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct SessionsData {
    pub sessions: Vec<Session>,
}

/// `apps` data.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct AppsData {
    pub apps: Vec<App>,
}

/// `app-launch` data.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct AppLaunchData {
    pub app: App,
    #[serde(deserialize_with = "nullable")]
    pub window: Option<Window>,
}

/// `app-quit` data.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppQuitData {
    pub pid: i64,
    pub exited: bool,
    #[serde(deserialize_with = "nullable")]
    pub exit_code: Option<i64>,
}

/// `displays` data.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct DisplaysData {
    pub displays: Vec<Display>,
}

/// `windows` data (ordered front to back).
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowsData {
    pub windows: Vec<Window>,
    pub titles_visible: bool,
}

/// `window-focus` data.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct WindowData {
    pub window: Window,
}

/// `screenshot` data.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct ImageData {
    pub image: ImageRef,
}

/// `record`, `record-start`, `record-stop` data.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct RecordingData {
    pub recording: Recording,
}

/// `recordings` data.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct RecordingsData {
    pub recordings: Vec<Recording>,
}

/// `ocr` data.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct OcrData {
    /// The image the word boxes refer to.
    pub image: ImageRef,
    pub backend: String,
    pub languages: Vec<String>,
    pub words: Vec<OcrWord>,
    /// All words in reading order.
    pub text: String,
}

/// `tree` data.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TreeData {
    pub root: Node,
    pub node_count: i64,
    pub truncated: bool,
}

/// `find` data.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct FindData {
    pub elements: Vec<Node>,
    pub truncated: bool,
}

/// `element` data.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct ElementData {
    pub element: Node,
}

/// `element-action` data: the element re-read after the action.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct ElementActionData {
    pub element: Node,
    pub action: String,
}

/// `wait` data.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WaitData {
    pub matched: bool,
    pub elapsed_ms: i64,
    pub attempts: i64,
    #[serde(deserialize_with = "nullable")]
    pub element: Option<Node>,
    #[serde(deserialize_with = "nullable")]
    pub word: Option<OcrWord>,
    #[serde(deserialize_with = "nullable")]
    pub image: Option<ImageRef>,
    #[serde(deserialize_with = "nullable")]
    pub window: Option<Window>,
}

/// `move`, `click`, `drag`, `scroll`, `type`, `key` data.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct InputData {
    pub input: InputReport,
}

// ---------------------------------------------------------------------------
// Vision verbs (§7.5 "Vision (pure core; no session, no permission)")
// ---------------------------------------------------------------------------
//
// Every vision result is in **image pixels** of the file it was computed
// from; a caller that knows the capture's `ImageRef` maps a `bbox` to the
// desktop with [`ImageRef::desktop_rect`].

/// `vision-compare --tiles GXxGY`: one SSIM per cell, row by row.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct VisionTiles {
    /// `[columns, rows]`.
    pub grid: [u32; 2],
    /// `columns * rows` SSIM values, row-major.
    pub values: Vec<f64>,
    /// The SSIM of the most-changed cell.
    pub min: f64,
}

/// `vision-compare` data: how similar two equally sized PNG images are.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VisionCompareData {
    pub width: i64,
    pub height: i64,
    /// Whole-image structural similarity, 1.0 for identical images.
    pub ssim: f64,
    /// Present only when `--tiles` was given.
    #[serde(deserialize_with = "nullable")]
    pub tiles: Option<VisionTiles>,
    /// Hamming distance of the two images' perceptual hashes.
    pub phash_distance: i64,
    /// The fraction of edge pixels that differ.
    pub edge_change_ratio: f64,
}

/// `vision-segment` data: `source`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VisionSegmentSource {
    /// The video file, or the `--frames` directory.
    pub path: String,
    /// The frame count over the rate for `--frames`, the container's
    /// duration for a video (`None` when the container states none).
    #[serde(deserialize_with = "nullable")]
    pub duration_s: Option<f64>,
    /// The source's own size (the first frame's), whatever the scaling.
    pub width: i64,
    pub height: i64,
}

/// `vision-segment` data: the parameters GuiAssert applied.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VisionSegmentParams {
    #[serde(deserialize_with = "nullable")]
    pub fps: Option<f64>,
    #[serde(deserialize_with = "nullable")]
    pub scale_width: Option<i64>,
    pub threshold: f64,
}

/// One visually distinct state of a frame sequence.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VisionSegment {
    pub index: i64,
    /// Seconds from the start of the source.
    pub t_start: f64,
    pub t_end: f64,
    /// How much the segment's first frame differs from the one before it
    /// (1.0 for the first segment).
    pub change_score: f64,
}

/// `vision-segment` data.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct VisionSegmentData {
    pub source: VisionSegmentSource,
    pub params: VisionSegmentParams,
    pub segments: Vec<VisionSegment>,
}

/// `vision-windows` data: `image`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct VisionImage {
    pub path: String,
    pub width: i64,
    pub height: i64,
}

/// One window found from pixels alone.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DetectedWindow {
    /// Image pixels `[x, y, w, h]`.
    pub bbox: Rect,
    /// 0–1.
    pub confidence: f64,
    /// The words in the window's title band (`--ocr` only).
    #[serde(deserialize_with = "nullable")]
    pub title_text: Option<String>,
    /// Every word inside the window, in reading order (`--ocr` only).
    #[serde(deserialize_with = "nullable")]
    pub text: Option<String>,
}

/// `vision-windows` data.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct VisionWindowsData {
    pub image: VisionImage,
    pub windows: Vec<DetectedWindow>,
}

/// serve `cancel` data (§8.6).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct CancelData {
    pub target: String,
    /// `cancelled` or `already-finished`.
    pub state: String,
}

/// serve `hello` data (§8.3).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct HelloData {
    pub contract: ContractVersion,
    pub accepted: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nullable_keys_must_be_present() {
        let complete = serde_json::json!({
            "text": "Submit", "confidence": 96.5, "bbox": [1, 2, 3, 4], "line": 1, "block": 2
        });
        assert!(serde_json::from_value::<OcrWord>(complete).is_ok());

        let window = serde_json::json!({
            "id": "w", "pid": 1, "app": "A", "appId": null, "title": null,
            "document": null, "bounds": [0, 0, 1, 1], "display": null, "layer": 0,
            "onScreen": true, "focused": false, "minimized": false
        });
        assert!(serde_json::from_value::<Window>(window.clone()).is_ok());
        let mut missing = window;
        missing.as_object_mut().unwrap().remove("document");
        let err = serde_json::from_value::<Window>(missing).unwrap_err();
        assert!(err.to_string().contains("document"), "{err}");
    }

    #[test]
    fn vision_shapes_follow_the_contract() {
        // Shapes as §7.5 states them; the values are invented.
        let compare = serde_json::json!({
            "width": 8, "height": 4, "ssim": 0.5, "tiles": null,
            "phashDistance": 3, "edgeChangeRatio": 0.25
        });
        let parsed: VisionCompareData = serde_json::from_value(compare.clone()).unwrap();
        assert_eq!(parsed.tiles, None);
        let mut missing = compare;
        missing.as_object_mut().unwrap().remove("tiles");
        assert!(
            serde_json::from_value::<VisionCompareData>(missing).is_err(),
            "a nullable key must still be present"
        );

        let segment = serde_json::json!({
            "source": {"path": "/f", "durationS": null, "width": 8, "height": 4},
            "params": {"fps": 1.0, "scaleWidth": null, "threshold": 0.35},
            "segments": [{"index": 0, "tStart": 0.0, "tEnd": 1.0, "changeScore": 1.0}]
        });
        let parsed: VisionSegmentData = serde_json::from_value(segment).unwrap();
        assert_eq!(parsed.segments.len(), 1);
        assert_eq!(parsed.source.duration_s, None);

        let windows = serde_json::json!({
            "image": {"path": "/i.png", "width": 8, "height": 4},
            "windows": [{"bbox": [1, 1, 2, 2], "confidence": 0.9,
                         "titleText": null, "text": null}]
        });
        let parsed: VisionWindowsData = serde_json::from_value(windows).unwrap();
        assert_eq!(parsed.windows[0].bbox, [1, 1, 2, 2]);
    }

    #[test]
    fn unknown_response_keys_are_ignored() {
        let word = serde_json::json!({
            "text": "a", "confidence": 1.0, "bbox": [0, 0, 1, 1], "line": 1, "block": 1,
            "addedInAMinorVersion": {"anything": true}
        });
        assert!(serde_json::from_value::<OcrWord>(word).is_ok());
    }

    #[test]
    fn closed_vocabularies_reject_unknown_values() {
        let iso = serde_json::json!({"pixels": true, "input": true, "clipboard": true});
        assert!(serde_json::from_value::<Isolation>(iso).is_ok());
        assert!(serde_json::from_value::<SessionState>(serde_json::json!("hibernating")).is_err());
        assert!(serde_json::from_value::<Delivery>(serde_json::json!("teleported")).is_err());
    }

    #[test]
    fn envelope_shapes_are_checked() {
        let ok = serde_json::json!({"ok": true, "verb": "version", "data": {}});
        assert!(Envelope::from_value(ok).unwrap().outcome.is_ok());

        let ok_without_data = serde_json::json!({"ok": true, "verb": "version"});
        assert!(Envelope::from_value(ok_without_data).is_err());

        let ok_with_error = serde_json::json!({
            "ok": true, "verb": "v", "data": {},
            "error": {"code": 1, "kind": "internal", "message": "m",
                      "reason": null, "remedy": null, "details": null}
        });
        assert!(Envelope::from_value(ok_with_error).is_err());

        let failure = serde_json::json!({
            "ok": false, "verb": "click",
            "error": {"code": 4, "kind": "backend-unavailable", "message": "m",
                      "reason": "missing-tool", "remedy": null,
                      "details": {"feature": "pointer-input"}}
        });
        let parsed = Envelope::from_value(failure).unwrap();
        let error = parsed.outcome.unwrap_err();
        assert_eq!(error.feature(), Some("pointer-input"));

        let failure_missing_reason = serde_json::json!({
            "ok": false, "verb": "click",
            "error": {"code": 4, "kind": "backend-unavailable", "message": "m",
                      "remedy": null, "details": null}
        });
        assert!(Envelope::from_value(failure_missing_reason).is_err());
    }

    #[test]
    fn image_points_map_through_origin_and_scale() {
        let image = ImageRef {
            path: "/x.png".into(),
            format: "png".into(),
            width: 200,
            height: 100,
            scale: 2.0,
            origin: [100, 80],
            sha256: String::new(),
            captured_at: String::new(),
            source: ImageSource {
                kind: ImageSourceKind::Region,
                id: None,
                session: None,
            },
        };
        assert_eq!(image.desktop_point(0.0, 0.0), (100.0, 80.0));
        assert_eq!(image.desktop_point(60.0, 20.0), (130.0, 90.0));
        assert_eq!(
            image.desktop_rect([60, 20, 40, 10]),
            [130.0, 90.0, 20.0, 5.0]
        );
    }
}
