// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Application scope enforcement for desktop capabilities (DMI-AREQ1).
//!
//! `specs/Computer-Use/Computer-Use.md` § "Daemon-mediated desktop input
//! (DMI-AREQ1)", **Application scope enforcement**, is the design. A desktop
//! capability names the applications an agent may reach. This module is the
//! one place that decides whether a request stays inside them, and what the
//! daemon must then hold its backend to:
//!
//! - **The OS decides, not the caller.** The decision is made on what the
//!   daemon read from the OS about the processes an operation would reach, a
//!   [`Resolution`]: the owner of the window under a point, the application
//!   holding keyboard focus, the owner of an accessibility tree or of a window,
//!   or the running applications. The application a request names
//!   ([`DesktopOp::app`]) is a claim; it is never taken as the target, and a
//!   claim the OS contradicts is refused.
//! - **Every verb.** [`reach`] classifies every [`DesktopOp`] variant (input,
//!   capture, query and the kill switch) without a wildcard arm, so a verb
//!   added to the vocabulary does not compile until it is decided here. An
//!   accessibility action reaches the window in front of its element as well
//!   as the tree it belongs to, because a backend may perform it with events
//!   synthesized at the element's position.
//! - **Delivery is bound to the decision.** An [`Admission`] names the
//!   processes the backend may deliver input to, read from or capture
//!   ([`Reached`]), the endpoint it must use and the path it must write. Under
//!   a scope a drag stays in one process, and a key combination that the
//!   system handles itself, or that copies, cuts or pastes through the shared
//!   clipboard, is refused.
//! - **A refusal names nothing outside the scope.** The message the caller
//!   gets does not name the application or process the OS reported;
//!   [`ScopeRefusal::audit_detail`] does, for the daemon's audit log.
//! - **Captures stay in the capability's directory.** A capture is written only
//!   as a file directly inside the capture directory bound at the mint, and is
//!   put there without following a link ([`place_capture`]).
//! - **The endpoint is the capability's.** The accessibility (WebDriver)
//!   endpoint is bound at the mint to a loopback address; a request naming
//!   another, or naming a recorded automation session (whose own endpoint
//!   would be used instead), is refused.
//! - **No enforcement, no mint.** A [`CapabilityScope`] can only be made by
//!   [`CapabilityScope::mint`], which applies [`mint_guard`]: unless the
//!   daemon's backend declares exactly [`SCOPE_ENFORCEMENT_VERSION`] (it
//!   produces the resolutions and honours the admissions), no agent capability
//!   exists. A backend built without enforcement declares nothing and fails
//!   closed.
//!
//! The daemon checks a request in two steps: [`CapabilityScope::check_request`]
//! before it asks the OS anything (resolving an accessibility verb contacts
//! its endpoint), then [`CapabilityScope::admit`] on the resolution, which
//! repeats those checks.
//!
//! Everything here is pure policy apart from [`place_capture`]; the OS reads and
//! the delivery are the daemon backend's (`ah-server`'s `DesktopBackend`).

use std::collections::BTreeSet;
use std::fmt;
use std::path::{Component, Path, PathBuf};

use super::{DesktopOp, Target};

/// The version of application scope enforcement this policy implements.
///
/// A desktop backend declares the version whose [`Resolution`]s it produces
/// and whose [`Admission`]s it honours, as a literal in its own code, never by
/// naming this constant; [`mint_guard`] refuses every agent capability unless
/// the two are equal. Bump it whenever the policy needs something new from a
/// backend: a new row in [`reach`] (a new verb), a new [`TargetKind`], a new
/// request rule, or a new field of [`Admission`] the backend must apply. A
/// backend that has not been taught the change then stops minting instead of
/// acting unchecked.
///
/// Version 2 added [`TargetKind::WindowAtElement`] to the accessibility
/// actions (and [`TargetKind::KeyboardFocus`] to `set_value`), and the key
/// combination and drag rules under a scope.
pub const SCOPE_ENFORCEMENT_VERSION: u32 = 2;

/// The accessibility endpoint of the CLI's `--endpoint` default, the loopback
/// Appium server. The daemon binds a capability to the endpoint of the
/// capability's session, and to this one when the session has none of its own.
pub const DEFAULT_ACCESSIBILITY_ENDPOINT: &str = "http://127.0.0.1:4723";

/// The longest application id a scope may name. Bundle identifiers and
/// desktop application ids are far shorter; the bound keeps a mint from
/// carrying arbitrary data.
const MAX_APP_ID_LEN: usize = 255;

/// The longest capture file name (`NAME_MAX` on the platforms the daemon runs
/// on).
const MAX_CAPTURE_NAME_LEN: usize = 255;

// ---------------------------------------------------------------------------
// What the OS reports
// ---------------------------------------------------------------------------

/// One application as the OS reports it to the daemon: the owner of a window,
/// the application holding keyboard focus, the owner of an accessibility tree,
/// or a running application.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OsApp {
    /// The owning process, as the window server or the accessibility API
    /// reports it.
    pub pid: i32,
    /// The platform's stable application identifier, read by the daemon from
    /// the OS for that process: the macOS bundle identifier
    /// (<https://developer.apple.com/documentation/bundleresources/information-property-list/cfbundleidentifier>),
    /// the desktop application id on Linux
    /// (<https://specifications.freedesktop.org/desktop-entry-spec/latest/file-naming.html>)
    /// or the AppUserModelID on Windows. `None` when the OS reports none (an
    /// unbundled executable): such a process is in no named scope.
    pub app_id: Option<String>,
}

/// One target of a targeted verb: what the daemon must ask the OS about to
/// find the process the verb reaches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetKind {
    /// The owner of the topmost window at a screen point: the process a click
    /// or a scroll at that point is delivered to, and either end of a drag.
    WindowAtPoint,
    /// The application holding keyboard focus: the process typed text and keys
    /// are delivered to.
    KeyboardFocus,
    /// The application whose accessibility tree the verb reads or acts on (the
    /// application element at the root of the target session's tree).
    TreeOwner,
    /// The owner of the topmost window at the screen position of the element
    /// an accessibility action names (its hit point, or the centre of its
    /// frame). A backend that performs the action with synthesized events
    /// (XCTest's, in WebDriverAgentMac) delivers them to whatever window is in
    /// front there, which need not be the tree owner's.
    WindowAtElement,
    /// The owner of the window the request names by its id.
    WindowOwner,
}

impl TargetKind {
    /// How a refusal names the target.
    fn describe(self) -> &'static str {
        match self {
            TargetKind::WindowAtPoint => "the window under the pointer",
            TargetKind::KeyboardFocus => "the application with keyboard focus",
            TargetKind::TreeOwner => "the application whose accessibility tree the verb uses",
            TargetKind::WindowAtElement => "the window in front of the element",
            TargetKind::WindowOwner => "the named window",
        }
    }
}

/// What an operation reaches, which decides how the daemon resolves it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// The operation is delivered to, or reads from, the processes behind these
    /// targets, which the backend resolves in this order
    /// ([`Resolution::Targets`]).
    Targets(&'static [TargetKind]),
    /// The operation reads across applications (a window or application
    /// listing, a screenshot, a recording, OCR): the backend reports the running
    /// applications ([`Resolution::Running`]), and only the admitted processes
    /// may appear in the result.
    Across,
    /// The user's kill switch (`stop-all`, `resume`), which no capability
    /// reaches.
    KillSwitch,
}

const AT_POINT: &[TargetKind] = &[TargetKind::WindowAtPoint];
const DRAG_ENDS: &[TargetKind] = &[TargetKind::WindowAtPoint, TargetKind::WindowAtPoint];
const KEYBOARD: &[TargetKind] = &[TargetKind::KeyboardFocus];
const TREE: &[TargetKind] = &[TargetKind::TreeOwner];
const ELEMENT: &[TargetKind] = &[TargetKind::TreeOwner, TargetKind::WindowAtElement];
const ELEMENT_TYPED: &[TargetKind] = &[
    TargetKind::TreeOwner,
    TargetKind::WindowAtElement,
    TargetKind::KeyboardFocus,
];
const WINDOW: &[TargetKind] = &[TargetKind::WindowOwner];

/// Which processes `op` reaches: the table every verb is classified in.
///
/// There is no wildcard arm, so a verb added to [`DesktopOp`] does not compile
/// until it has a row here (and [`SCOPE_ENFORCEMENT_VERSION`] is bumped, so a
/// backend that does not resolve it stops minting).
pub fn reach(op: &DesktopOp) -> Reach {
    match op {
        DesktopOp::Click { .. } | DesktopOp::Scroll { .. } => Reach::Targets(AT_POINT),
        // A drag is pressed over one window and released over another; both
        // receive events, so both ends are targets.
        DesktopOp::Drag { .. } => Reach::Targets(DRAG_ENDS),
        DesktopOp::Type { .. } | DesktopOp::Key { .. } => Reach::Targets(KEYBOARD),
        // An action or a focus change on an element may be performed by events
        // synthesized at the element's position, which land in the window in
        // front of it; `set_value` (any action carrying a value) then types the
        // value into the application holding keyboard focus.
        DesktopOp::Action { action, value, .. } => {
            if value.is_some() || action.eq_ignore_ascii_case("set_value") {
                Reach::Targets(ELEMENT_TYPED)
            } else {
                Reach::Targets(ELEMENT)
            }
        }
        DesktopOp::Focus { .. } => Reach::Targets(ELEMENT),
        DesktopOp::Tree { .. } => Reach::Targets(TREE),
        DesktopOp::FocusWindow { .. } => Reach::Targets(WINDOW),
        DesktopOp::Windows { .. }
        | DesktopOp::ListApps
        | DesktopOp::Screenshot { .. }
        | DesktopOp::Record { .. }
        | DesktopOp::Ocr { .. } => Reach::Across,
        DesktopOp::StopAll | DesktopOp::Resume => Reach::KillSwitch,
    }
}

/// What the daemon read from the OS, immediately before acting, about the
/// processes an operation would reach. The backend produces it, in the form
/// [`reach`] names for the verb; [`CapabilityScope::admit`] decides on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolution {
    /// For [`Reach::Targets`]: one entry per target, in the order the reach
    /// lists them. `None` where the OS reports no owner (no window under the
    /// point, no application holding keyboard focus, no such window).
    Targets(Vec<Option<OsApp>>),
    /// For [`Reach::Across`]: the running applications, from which the
    /// admitted processes are drawn.
    Running(Vec<OsApp>),
}

// ---------------------------------------------------------------------------
// Key combinations under a scope
// ---------------------------------------------------------------------------

/// The keyboard conventions a key combination is judged by: which
/// combinations the platform handles itself, whatever application holds
/// keyboard focus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeyPlatform {
    /// macOS: Command is the applications' modifier, and the system keeps a
    /// set of combinations of its own (the application switcher, Spotlight,
    /// force quit, the screenshots, logging out, the lock screen, Mission
    /// Control and the Spaces, the input sources, the Dock, Zoom).
    MacOs,
    /// Linux and Windows: the Super (Windows) key belongs to the system, and
    /// so do Ctrl+Alt, Alt+Tab, Alt+Escape, Alt+Space and Ctrl+Escape.
    Other,
}

impl KeyPlatform {
    /// The platform the daemon is built for, whose desktop it drives.
    const DAEMON: KeyPlatform = if cfg!(target_os = "macos") {
        KeyPlatform::MacOs
    } else {
        KeyPlatform::Other
    };
}

/// Why a key combination is refused under an application scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyRefusal {
    /// Not exactly one key the policy knows with modifiers: a second key, an
    /// empty part, or a key name outside letters, digits and the named keys
    /// (function keys included, which the platforms bind to system functions).
    Unchecked,
    /// Copy, cut or paste: the clipboard is shared by every application, so it
    /// would carry data into or out of the scope.
    Clipboard,
    /// A combination the platform handles itself rather than the focused
    /// application.
    System,
}

/// The modifiers of a key combination, by what they press on the platform.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Modifiers {
    /// Command on macOS; Super or the Windows key elsewhere.
    command: bool,
    control: bool,
    /// Option on macOS.
    alt: bool,
    shift: bool,
}

/// The named keys a combination may use under a scope, besides one letter or
/// one digit: the names the macOS backend posts, function keys excepted.
const NAMED_KEYS: &[&str] = &[
    "return",
    "enter",
    "tab",
    "space",
    "delete",
    "backspace",
    "escape",
    "esc",
    "left",
    "right",
    "up",
    "down",
    "home",
    "end",
    "pageup",
    "pagedown",
];

/// Read `combo` as the backends do: parts separated by `+`, trimmed and
/// lowercased, every backend's modifier names (`cmd`, `command`, `meta`,
/// `super`, `win`, `logo`; `ctrl`, `control`; `alt`, `option`, `opt`;
/// `shift`), and one key. `None` for anything else: a second key (the macOS
/// backend would press the last one), an empty part, or a key outside
/// [`NAMED_KEYS`], a letter and a digit.
fn parse_key_combo(combo: &str) -> Option<(Modifiers, String)> {
    let mut modifiers = Modifiers::default();
    let mut key: Option<String> = None;
    for part in combo.split('+') {
        // Unicode lowercasing, as the backends do: the Kelvin sign is a `k`
        // to them, and so it is here.
        let part = part.trim().to_lowercase();
        match part.as_str() {
            "cmd" | "command" | "meta" | "super" | "win" | "logo" => modifiers.command = true,
            "ctrl" | "control" => modifiers.control = true,
            "alt" | "option" | "opt" => modifiers.alt = true,
            "shift" => modifiers.shift = true,
            _ => {
                if key.replace(part).is_some() {
                    return None;
                }
            }
        }
    }
    let key = key?;
    let single = key.len() == 1 && key.bytes().all(|byte| byte.is_ascii_alphanumeric());
    (single || NAMED_KEYS.contains(&key.as_str())).then_some((modifiers, key))
}

/// Whether `key` is one digit.
fn is_digit(key: &str) -> bool {
    key.len() == 1 && key.bytes().all(|byte| byte.is_ascii_digit())
}

/// Why `combo` may not be sent under an application scope on `platform`, or
/// `None` when it may: a combination the focused application handles.
fn key_refusal(combo: &str, platform: KeyPlatform) -> Option<KeyRefusal> {
    let Some((held, key)) = parse_key_combo(combo) else {
        return Some(KeyRefusal::Unchecked);
    };
    let key = key.as_str();
    // Copy, cut and paste on every platform, with any further modifier (paste
    // and match style, a terminal's Ctrl+Shift+V).
    if (held.command || held.control) && matches!(key, "c" | "x" | "v") {
        return Some(KeyRefusal::Clipboard);
    }
    let system = match platform {
        KeyPlatform::MacOs => {
            // The lock screen, the character viewer, screenshots to the
            // clipboard.
            (held.command && held.control)
                // The application switcher, Spotlight, force quit.
                || (held.command && matches!(key, "tab" | "space" | "escape" | "esc"))
                // The screenshots; logging out.
                || (held.command && held.shift && matches!(key, "3" | "4" | "5" | "6" | "q"))
                // The Dock, hiding every other application, Zoom.
                || (held.command && held.alt && (matches!(key, "d" | "h") || is_digit(key)))
                // Mission Control and the Spaces, the input sources.
                || (held.control
                    && (matches!(key, "left" | "right" | "up" | "down" | "space") || is_digit(key)))
        }
        KeyPlatform::Other => {
            held.command
                || (held.control && held.alt)
                || (held.alt && matches!(key, "tab" | "escape" | "esc" | "space"))
                || (held.control && matches!(key, "escape" | "esc"))
        }
    };
    system.then_some(KeyRefusal::System)
}

// ---------------------------------------------------------------------------
// What a capability is bound to
// ---------------------------------------------------------------------------

/// The applications a capability may reach.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppScope {
    /// The mint named no application: any application. The endpoint and the
    /// capture directory still bind, and a request's claim must still match
    /// what the OS reports.
    Any,
    /// Only processes whose OS-reported application id is one of these,
    /// compared exactly (no case folding, no pattern).
    Apps(BTreeSet<String>),
}

impl AppScope {
    /// The scope a mint's `apps` name: empty is [`AppScope::Any`].
    ///
    /// # Errors
    ///
    /// [`MintRefusal::BadAppId`] for an entry that is not an application id:
    /// empty, longer than 255 bytes, or holding anything other than ASCII
    /// letters, digits, `.`, `-`, `_` and `!` (the characters of bundle
    /// identifiers, desktop application ids and AppUserModelIDs). That rules
    /// out wildcards, so a scope names applications, never a pattern.
    pub fn parse(apps: &[String]) -> Result<Self, MintRefusal> {
        if apps.is_empty() {
            return Ok(AppScope::Any);
        }
        let mut ids = BTreeSet::new();
        for app in apps {
            if !is_app_id(app) {
                return Err(MintRefusal::BadAppId(app.clone()));
            }
            ids.insert(app.clone());
        }
        Ok(AppScope::Apps(ids))
    }

    /// Whether the OS-reported application `app` is inside the scope. A process
    /// the OS reports no application id for is inside no named scope.
    pub fn contains(&self, app: &OsApp) -> bool {
        match self {
            AppScope::Any => true,
            AppScope::Apps(ids) => app.app_id.as_ref().is_some_and(|id| ids.contains(id)),
        }
    }

    /// The application ids the scope names, for the consent question and the
    /// audit log; empty for [`AppScope::Any`].
    pub fn names(&self) -> Vec<String> {
        match self {
            AppScope::Any => Vec::new(),
            AppScope::Apps(ids) => ids.iter().cloned().collect(),
        }
    }
}

/// Whether `candidate` has the shape of an application id.
fn is_app_id(candidate: &str) -> bool {
    !candidate.is_empty()
        && candidate.len() <= MAX_APP_ID_LEN
        && candidate
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_' | b'!'))
}

/// The loopback address of a [`LoopbackEndpoint`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LoopbackHost {
    V4,
    V6,
}

/// A WebDriver endpoint on this machine's loopback interface,
/// `http://127.0.0.1:<port>` or `http://[::1]:<port>`: the only endpoints a
/// capability may be bound to.
///
/// The daemon is outside the agent's sandbox, so an endpoint it connects to, or
/// starts an Appium server on, is reached with the daemon's network access. A
/// host name is refused because a name can be made to resolve elsewhere; any
/// other address because it leaves the machine or listens beyond it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoopbackEndpoint {
    host: LoopbackHost,
    port: u16,
}

impl LoopbackEndpoint {
    /// Parse `endpoint`, accepting exactly `http://127.0.0.1:<port>` and
    /// `http://[::1]:<port>`, with an optional trailing `/`. The port is decimal
    /// digits with no sign and no leading zero, from 1 to 65535, so the string a
    /// client would connect to is the one that was checked. No user info, path,
    /// query or fragment; no `https` (the loopback Appium server speaks plain
    /// HTTP).
    ///
    /// # Errors
    ///
    /// A message naming the refused endpoint and the accepted forms.
    pub fn parse(endpoint: &str) -> Result<Self, String> {
        let refuse = || {
            format!(
                "`{endpoint}` is not a loopback endpoint \
                 (`http://127.0.0.1:<port>` or `http://[::1]:<port>`)"
            )
        };
        let rest = endpoint.strip_prefix("http://").ok_or_else(refuse)?;
        let rest = rest.strip_suffix('/').unwrap_or(rest);
        let (host, port) = if let Some(port) = rest.strip_prefix("127.0.0.1:") {
            (LoopbackHost::V4, port)
        } else if let Some(port) = rest.strip_prefix("[::1]:") {
            (LoopbackHost::V6, port)
        } else {
            return Err(refuse());
        };
        if port.is_empty()
            || port.len() > 5
            || port.starts_with('0')
            || !port.bytes().all(|byte| byte.is_ascii_digit())
        {
            return Err(refuse());
        }
        let port = port.parse::<u16>().map_err(|_| refuse())?;
        Ok(Self { host, port })
    }

    /// The endpoint's port.
    pub fn port(self) -> u16 {
        self.port
    }
}

/// The canonical form, which is the string the backend uses: never the
/// request's spelling.
impl fmt::Display for LoopbackEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.host {
            LoopbackHost::V4 => write!(f, "http://127.0.0.1:{}", self.port),
            LoopbackHost::V6 => write!(f, "http://[::1]:{}", self.port),
        }
    }
}

/// Everything a desktop capability is bound to besides its session, its verbs
/// and its lifetime: the applications it may reach, the accessibility endpoint
/// it may use, and the directory its captures are written to.
///
/// The fields are private and [`CapabilityScope::mint`] is the only
/// constructor, so a capability that holds a scope was minted through
/// [`mint_guard`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapabilityScope {
    apps: AppScope,
    endpoint: LoopbackEndpoint,
    capture_dir: PathBuf,
    /// The conventions key combinations are judged by: the daemon's platform.
    keys: KeyPlatform,
}

impl CapabilityScope {
    /// Bind a new capability's scope.
    ///
    /// `backend_enforcement` is the [`SCOPE_ENFORCEMENT_VERSION`] the daemon's
    /// desktop backend declares, `None` for a backend built without scope
    /// enforcement. `apps` are the mint's application ids (empty for any),
    /// `endpoint` the accessibility endpoint of the capability's session, and
    /// `capture_dir` the directory the daemon made for this capability's
    /// captures.
    ///
    /// # Errors
    ///
    /// - [`MintRefusal::EnforcementMissing`] unless the backend declares
    ///   enforcement at exactly this policy's version ([`mint_guard`]);
    /// - [`MintRefusal::BadAppId`] for an entry that is not an application id;
    /// - [`MintRefusal::BadEndpoint`] for an endpoint that is not loopback HTTP;
    /// - [`MintRefusal::BadCaptureDir`] for a capture directory that is not an
    ///   absolute path free of `.` and `..`, or is the root.
    pub fn mint(
        backend_enforcement: Option<u32>,
        apps: &[String],
        endpoint: &str,
        capture_dir: &Path,
    ) -> Result<Self, MintRefusal> {
        mint_guard(backend_enforcement)?;
        let apps = AppScope::parse(apps)?;
        let endpoint = LoopbackEndpoint::parse(endpoint).map_err(MintRefusal::BadEndpoint)?;
        if !is_capture_dir(capture_dir) {
            return Err(MintRefusal::BadCaptureDir(capture_dir.to_path_buf()));
        }
        Ok(Self {
            apps,
            endpoint,
            capture_dir: capture_dir.to_path_buf(),
            keys: KeyPlatform::DAEMON,
        })
    }

    /// The same scope, judging key combinations by `platform`'s conventions:
    /// the tests decide both platforms' rules on any host.
    #[cfg(test)]
    fn judging_keys_as(mut self, platform: KeyPlatform) -> Self {
        self.keys = platform;
        self
    }

    /// The applications the capability may reach.
    pub fn apps(&self) -> &AppScope {
        &self.apps
    }

    /// The accessibility endpoint the capability is bound to.
    pub fn endpoint(&self) -> LoopbackEndpoint {
        self.endpoint
    }

    /// The directory the capability's captures are written to.
    pub fn capture_dir(&self) -> &Path {
        &self.capture_dir
    }

    /// Decide one request made under this capability, on `resolution`: what
    /// the daemon read from the OS about the processes `op` would reach,
    /// immediately before acting.
    ///
    /// The request is admitted only if:
    /// - the resolution has the form [`reach`] names for the verb (anything else
    ///   is a backend defect, refused rather than guessed at);
    /// - for a targeted verb, every target the OS reports belongs to an
    ///   application in the scope, and the application the request claims, if
    ///   any, is the one the OS reports for every target;
    /// - under a scope, a drag starts and ends in the same process: it is one
    ///   gesture, delivered to one process;
    /// - for a verb that reads across applications, at least one running
    ///   application is in the scope (the result is then restricted to those);
    /// - the request passes [`CapabilityScope::check_request`].
    ///
    /// # Errors
    ///
    /// The [`ScopeRefusal`] that says which rule refused it.
    pub fn admit(
        &self,
        op: &DesktopOp,
        resolution: &Resolution,
    ) -> Result<Admission, ScopeRefusal> {
        let (endpoint, output) = self.bind_request(op)?;
        let (reached, apps) = match reach(op) {
            Reach::KillSwitch => return Err(ScopeRefusal::KillSwitch),
            Reach::Targets(kinds) => {
                let (reached, apps) = self.admit_targets(op.app(), kinds, resolution)?;
                // A drag is one gesture, posted to one process: under a scope
                // its two ends must belong to the same one, even when both
                // applications are in the scope.
                if let (DesktopOp::Drag { .. }, Reached::Only(pids)) = (op, &reached) {
                    if pids.len() > 1 {
                        return Err(ScopeRefusal::DragAcrossProcesses);
                    }
                }
                (reached, apps)
            }
            Reach::Across => self.admit_across(resolution)?,
        };
        Ok(Admission {
            reached,
            apps,
            endpoint,
            output,
        })
    }

    /// The rules that need only the request, which the daemon applies before it
    /// asks the OS anything (resolving an accessibility verb contacts its
    /// endpoint, and may start a session there):
    /// - an accessibility verb names the endpoint the capability is bound to,
    ///   and no recorded automation session, whose own endpoint would be used;
    /// - under a scope, a screenshot or OCR names no screen region, because a
    ///   region shows every application's windows in it;
    /// - under a scope, a key combination is one the focused application
    ///   handles: not one the system handles itself, and not copy, cut or
    ///   paste, whose clipboard every application shares;
    /// - a screenshot or recording is written as a file directly inside the
    ///   capability's capture directory.
    ///
    /// [`CapabilityScope::admit`] applies them again.
    ///
    /// # Errors
    ///
    /// The [`ScopeRefusal`] that says which rule refused it.
    pub fn check_request(&self, op: &DesktopOp) -> Result<(), ScopeRefusal> {
        self.bind_request(op).map(|_| ())
    }

    /// The request rules, and what they bind: the endpoint an accessibility
    /// verb uses and the file a capture writes. The match has no wildcard arm,
    /// so a verb added to the vocabulary is decided here too.
    fn bind_request(
        &self,
        op: &DesktopOp,
    ) -> Result<(Option<LoopbackEndpoint>, Option<PathBuf>), ScopeRefusal> {
        Ok(match op {
            DesktopOp::Action { target, .. }
            | DesktopOp::Focus { target, .. }
            | DesktopOp::Tree { target, .. } => (Some(self.bind_target(target)?), None),
            DesktopOp::Screenshot { region, output } => {
                self.refuse_region(region.as_deref())?;
                let output = self.capture_output(output.as_deref(), "screenshot", "png")?;
                (None, Some(output))
            }
            DesktopOp::Record { output, .. } => {
                let output = self.capture_output(output.as_deref(), "recording", "mov")?;
                (None, Some(output))
            }
            DesktopOp::Ocr { region } => {
                self.refuse_region(region.as_deref())?;
                (None, None)
            }
            DesktopOp::Key { combo, .. } => {
                self.refuse_key(combo)?;
                (None, None)
            }
            DesktopOp::Click { .. }
            | DesktopOp::Type { .. }
            | DesktopOp::Scroll { .. }
            | DesktopOp::Drag { .. }
            | DesktopOp::FocusWindow { .. }
            | DesktopOp::Windows { .. }
            | DesktopOp::ListApps
            | DesktopOp::StopAll
            | DesktopOp::Resume => (None, None),
        })
    }

    /// Under a scope a capture is of the admitted applications' windows only;
    /// a screen region would show whatever else lies in it.
    fn refuse_region(&self, region: Option<&str>) -> Result<(), ScopeRefusal> {
        match (region, &self.apps) {
            (Some(_), AppScope::Apps(_)) => Err(ScopeRefusal::RegionUnderScope),
            _ => Ok(()),
        }
    }

    /// Under a scope a key combination goes to the focused application only:
    /// one the system handles itself would act outside it, and copy, cut or
    /// paste would move data through the clipboard every application shares.
    /// An unscoped capability already reaches every application.
    fn refuse_key(&self, combo: &str) -> Result<(), ScopeRefusal> {
        match (&self.apps, key_refusal(combo, self.keys)) {
            (AppScope::Apps(_), Some(reason)) => Err(ScopeRefusal::KeyUnderScope { reason }),
            _ => Ok(()),
        }
    }

    /// The targeted verbs: every target the OS reports must be in scope, and a
    /// claim must be what the OS reports. Returns the processes reached and the
    /// application ids the OS reported for them.
    fn admit_targets(
        &self,
        claim: Option<&str>,
        kinds: &[TargetKind],
        resolution: &Resolution,
    ) -> Result<(Reached, BTreeSet<String>), ScopeRefusal> {
        let Resolution::Targets(found) = resolution else {
            return Err(ScopeRefusal::ResolutionMismatch);
        };
        if found.len() != kinds.len() {
            return Err(ScopeRefusal::ResolutionMismatch);
        }
        let mut pids = BTreeSet::new();
        let mut apps = BTreeSet::new();
        for (kind, target) in kinds.iter().zip(found) {
            let Some(app) = target else {
                // The OS names no owner: the desktop background under the
                // pointer, or no application with keyboard focus. Only an
                // unscoped capability whose request claims nothing may act
                // there; a scope or a claim cannot be checked against nothing.
                if self.apps == AppScope::Any && claim.is_none() {
                    continue;
                }
                return Err(ScopeRefusal::TargetUnknown { kind: *kind });
            };
            // A claim is checked against every target, so a drag cannot name
            // one application at one end and reach another at the other.
            if let Some(claimed) = claim.filter(|claimed| app.app_id.as_deref() != Some(*claimed)) {
                return Err(ScopeRefusal::ClaimMismatch {
                    claimed: claimed.to_string(),
                    actual: app.app_id.clone(),
                });
            }
            if !self.apps.contains(app) {
                return Err(ScopeRefusal::OutOfScope {
                    kind: *kind,
                    pid: app.pid,
                    app_id: app.app_id.clone(),
                });
            }
            pids.insert(app.pid);
            apps.extend(app.app_id.iter().cloned());
        }
        let reached = match self.apps {
            AppScope::Any => Reached::Any,
            AppScope::Apps(_) => Reached::Only(pids),
        };
        Ok((reached, apps))
    }

    /// The verbs that read across applications: restricted to the running
    /// applications in scope.
    fn admit_across(
        &self,
        resolution: &Resolution,
    ) -> Result<(Reached, BTreeSet<String>), ScopeRefusal> {
        let Resolution::Running(running) = resolution else {
            return Err(ScopeRefusal::ResolutionMismatch);
        };
        match self.apps {
            // Unscoped: every running application, which the audit does not
            // list one by one.
            AppScope::Any => Ok((Reached::Any, BTreeSet::new())),
            AppScope::Apps(_) => {
                let admitted: Vec<&OsApp> =
                    running.iter().filter(|app| self.apps.contains(app)).collect();
                if admitted.is_empty() {
                    return Err(ScopeRefusal::NothingInScope);
                }
                let pids = admitted.iter().map(|app| app.pid).collect();
                let apps = admitted.iter().filter_map(|app| app.app_id.clone()).collect();
                Ok((Reached::Only(pids), apps))
            }
        }
    }

    /// The endpoint an accessibility verb uses: the capability's, provided the
    /// request names that one and no recorded automation session. A named
    /// session is reached at the endpoint its registry entry records, not at
    /// `target.endpoint`, and nothing here can see that record.
    fn bind_target(&self, target: &Target) -> Result<LoopbackEndpoint, ScopeRefusal> {
        if let Some(session) = &target.session {
            return Err(ScopeRefusal::SessionNotBound {
                session: session.clone(),
            });
        }
        match LoopbackEndpoint::parse(&target.endpoint) {
            Ok(requested) if requested == self.endpoint => Ok(self.endpoint),
            _ => Err(ScopeRefusal::EndpointNotBound {
                requested: target.endpoint.clone(),
            }),
        }
    }

    /// Where a capture is written: a file directly inside the capture
    /// directory. The request may name the file, as a bare name or as an
    /// absolute path whose parent is the capture directory; a path anywhere
    /// else, a nested path or a `..` is refused. With no name, a fresh one is
    /// chosen.
    fn capture_output(
        &self,
        requested: Option<&str>,
        stem: &str,
        extension: &str,
    ) -> Result<PathBuf, ScopeRefusal> {
        let Some(requested) = requested else {
            return Ok(self.capture_dir.join(format!("{stem}-{}.{extension}", fresh_suffix())));
        };
        let refuse = || ScopeRefusal::OutputOutsideCaptureDir {
            requested: requested.to_string(),
        };
        let path = Path::new(requested);
        let name = if path.is_absolute() {
            // `Path` compares by components, so `/dir/./x` and `/dir//x` are the
            // capture directory's files; `/dir/../dir/x` is not, because `..`
            // is never folded away.
            if path.parent() != Some(self.capture_dir.as_path()) {
                return Err(refuse());
            }
            path.file_name().and_then(|name| name.to_str()).ok_or_else(refuse)?
        } else {
            requested
        };
        if !is_plain_file_name(name) {
            return Err(refuse());
        }
        // Checked again on the result: `join` replaces the directory when the
        // name is itself a root or a prefix, which no platform may turn into a
        // path outside it.
        let output = self.capture_dir.join(name);
        if output.parent() != Some(self.capture_dir.as_path()) {
            return Err(refuse());
        }
        Ok(output)
    }
}

/// Whether `name` is one plain file name: not empty, not `.` or `..`, no path
/// separator of any platform, no `:` (a Windows drive prefix such as `C:x`, or
/// an NTFS stream), no control character, at most 255 bytes.
fn is_plain_file_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_CAPTURE_NAME_LEN
        && name != "."
        && name != ".."
        && !name.chars().any(|c| c == '/' || c == '\\' || c == ':' || c.is_control())
}

/// Whether `dir` can be a capture directory: absolute, below the root, and
/// made only of plain components (`Path::components` drops `.` from an
/// absolute path, and a `..` is refused).
fn is_capture_dir(dir: &Path) -> bool {
    dir.is_absolute()
        && dir.components().any(|component| matches!(component, Component::Normal(_)))
        && dir.components().all(|component| {
            matches!(
                component,
                Component::Prefix(_) | Component::RootDir | Component::Normal(_)
            )
        })
}

/// 64 random bits from the operating system, as hex: the name of a capture the
/// request did not name, so two captures never share a file.
fn fresh_suffix() -> String {
    use rand_core::{OsRng, RngCore as _};
    let mut bytes = [0u8; 8];
    OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

// ---------------------------------------------------------------------------
// The decision
// ---------------------------------------------------------------------------

/// The processes an admitted request may reach.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reached {
    /// Any process: the capability is unscoped.
    Any,
    /// Only these processes. The backend delivers input to them (to the pid,
    /// where the platform can, so a window that comes to the front between the
    /// decision and the event does not receive it), reads only their trees and
    /// windows, lists only their windows and applications, and captures only
    /// their windows.
    Only(BTreeSet<i32>),
}

impl Reached {
    /// Whether the process `pid` may be reached. A pid outside the range of a
    /// process id is not.
    pub fn admits(&self, pid: i64) -> bool {
        match self {
            Reached::Any => true,
            Reached::Only(pids) => i32::try_from(pid).is_ok_and(|pid| pids.contains(&pid)),
        }
    }

    /// Keep only the entries of a listing (windows, applications) whose
    /// OS-reported process is admitted. Under [`Reached::Only`] an entry with
    /// no process is dropped, because nothing says it is in scope.
    pub fn retain<T>(&self, entries: &mut Vec<T>, pid_of: impl Fn(&T) -> Option<i64>) {
        if *self == Reached::Any {
            return;
        }
        entries.retain(|entry| pid_of(entry).is_some_and(|pid| self.admits(pid)));
    }
}

/// What [`CapabilityScope::admit`] admitted for one request, which the backend
/// must apply when it acts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Admission {
    /// The processes the request may reach.
    pub reached: Reached,
    /// The application ids the OS reported for the processes reached, which
    /// the audit line names instead of the request's claim. Empty for a listing
    /// or capture under an unscoped capability, which reaches every running
    /// application.
    pub apps: BTreeSet<String>,
    /// For the accessibility verbs: the endpoint to use, the capability's
    /// canonical one, never the request's string.
    pub endpoint: Option<LoopbackEndpoint>,
    /// For `screenshot` and `record`: the file to write, directly inside the
    /// capability's capture directory, put in place with [`place_capture`].
    pub output: Option<PathBuf>,
}

/// Put a finished capture at the admitted `output` path without following or
/// replacing anything already there.
///
/// The backend captures to `staged`, a path only the daemon can write, on the
/// same file system as the capture directory, and then links it into place:
/// `link(2)` fails with `EEXIST` when `output` names any existing file, a
/// symbolic link included, and never follows it
/// (<https://pubs.opengroup.org/onlinepubs/9799919799/functions/link.html>).
/// So a link planted at the admitted name cannot turn the daemon's write into
/// a write elsewhere. The staged name is removed afterwards.
///
/// # Errors
///
/// The I/O error of the link (`AlreadyExists` for an existing `output`) or of
/// removing the staged name.
pub fn place_capture(staged: &Path, output: &Path) -> std::io::Result<()> {
    std::fs::hard_link(staged, output)?;
    std::fs::remove_file(staged)
}

/// Refuse to mint an agent desktop capability unless the daemon's backend
/// enforces application scope at exactly [`SCOPE_ENFORCEMENT_VERSION`].
///
/// `backend_enforcement` is the version the backend declares, `None` for a
/// backend built without enforcement. Minting is gated here, before a token
/// exists, so a daemon that could not keep a capability inside its scope never
/// hands one out. Any other version is refused too: a backend declares the
/// literal version it implements, so a bump of the policy stops it until it is
/// taught the change.
///
/// # Errors
///
/// [`MintRefusal::EnforcementMissing`], naming the version required and the
/// one declared.
pub fn mint_guard(backend_enforcement: Option<u32>) -> Result<(), MintRefusal> {
    match backend_enforcement {
        Some(version) if version == SCOPE_ENFORCEMENT_VERSION => Ok(()),
        backend => Err(MintRefusal::EnforcementMissing {
            required: SCOPE_ENFORCEMENT_VERSION,
            backend,
        }),
    }
}

// ---------------------------------------------------------------------------
// Refusals
// ---------------------------------------------------------------------------

/// Why a capability was not minted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MintRefusal {
    /// The daemon's desktop backend does not enforce application scope at the
    /// version this policy requires.
    EnforcementMissing { required: u32, backend: Option<u32> },
    /// An entry of `apps` is not an application id.
    BadAppId(String),
    /// The endpoint is not loopback HTTP; the message says why.
    BadEndpoint(String),
    /// The capture directory is not an absolute, plain path below the root.
    BadCaptureDir(PathBuf),
}

impl fmt::Display for MintRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MintRefusal::EnforcementMissing {
                required,
                backend: Some(version),
            } => write!(
                f,
                "this daemon's desktop backend enforces application scope at version \
                 {version}, not the version {required} this policy needs; no agent capability \
                 was minted"
            ),
            MintRefusal::EnforcementMissing {
                required,
                backend: None,
            } => write!(
                f,
                "this daemon's desktop backend does not enforce application scope \
                 (version {required} is needed); no agent capability was minted"
            ),
            MintRefusal::BadAppId(app) => write!(
                f,
                "`{app}` is not an application id (a bundle id or app id: letters, digits, \
                 `.`, `-`, `_` and `!`; no pattern)"
            ),
            MintRefusal::BadEndpoint(message) => f.write_str(message),
            MintRefusal::BadCaptureDir(dir) => write!(
                f,
                "`{}` cannot be a capture directory (an absolute path below the root, \
                 without `.` or `..`)",
                dir.display()
            ),
        }
    }
}

impl std::error::Error for MintRefusal {}

/// Why a request made under a capability was refused by its scope. The daemon
/// answers every one with `not-authorized` and its message (`Display`), which
/// never names an application or process outside the scope: an agent could
/// otherwise map what lies under any point or holds focus, which `windows` and
/// `list-apps` hide from it. [`ScopeRefusal::audit_detail`] is the record for
/// the daemon's audit log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScopeRefusal {
    /// The OS reports no application for a target, under a scope or a claim.
    TargetUnknown { kind: TargetKind },
    /// The OS reports an application outside the scope for a target.
    OutOfScope {
        kind: TargetKind,
        pid: i32,
        app_id: Option<String>,
    },
    /// The request claims an application other than the one the OS reports for
    /// its target.
    ClaimMismatch {
        claimed: String,
        actual: Option<String>,
    },
    /// The backend resolved the request in a form that does not fit the verb's
    /// reach: a backend defect, refused rather than guessed at.
    ResolutionMismatch,
    /// No running application is in the scope, so a listing or a capture would
    /// reach nothing it may.
    NothingInScope,
    /// The request names an accessibility endpoint other than the capability's.
    EndpointNotBound { requested: String },
    /// The request names a recorded automation session, which would be reached
    /// at the endpoint its record holds rather than the capability's.
    SessionNotBound { session: String },
    /// Under a scope, a capture names a screen region, which would show the
    /// windows of applications outside the scope.
    RegionUnderScope,
    /// Under a scope, a drag whose two ends belong to different processes.
    DragAcrossProcesses,
    /// Under a scope, a key combination the focused application would not
    /// be the only one to handle.
    KeyUnderScope { reason: KeyRefusal },
    /// The capture output is not a file directly inside the capability's
    /// capture directory.
    OutputOutsideCaptureDir { requested: String },
    /// The kill-switch verbs, which only the user sends.
    KillSwitch,
}

impl ScopeRefusal {
    /// The refusal as the daemon's audit log records it: the caller's message
    /// and, for a target refusal, the application and process the OS
    /// reported, which the caller is not told.
    pub fn audit_detail(&self) -> String {
        match self {
            ScopeRefusal::OutOfScope { pid, app_id, .. } => {
                format!(
                    "{self} (the OS reported {}, pid {pid})",
                    describe_app(app_id)
                )
            }
            ScopeRefusal::ClaimMismatch { claimed, actual } => format!(
                "{self} (the request claimed `{claimed}`; the OS reported {})",
                describe_app(actual)
            ),
            _ => self.to_string(),
        }
    }
}

/// An OS-reported application id as the audit log writes it.
fn describe_app(app_id: &Option<String>) -> String {
    app_id.as_deref().map_or_else(
        || "an application with no id".to_string(),
        |id| format!("`{id}`"),
    )
}

impl fmt::Display for ScopeRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            // The same words whether the OS reported no owner or one outside
            // the scope, and no id or pid: see the type's documentation.
            ScopeRefusal::TargetUnknown { kind } | ScopeRefusal::OutOfScope { kind, .. } => write!(
                f,
                "{} is not inside the desktop capability's application scope",
                kind.describe()
            ),
            ScopeRefusal::ClaimMismatch { .. } => f.write_str(
                "the application the request names is not the one the OS reports for its \
                 target",
            ),
            ScopeRefusal::ResolutionMismatch => f.write_str(
                "the desktop backend resolved the request in a form that does not fit the \
                 verb; nothing was done",
            ),
            ScopeRefusal::NothingInScope => {
                f.write_str("no running application is in the desktop capability's scope")
            }
            ScopeRefusal::EndpointNotBound { requested } => write!(
                f,
                "the accessibility endpoint `{requested}` is not the one the desktop \
                 capability is bound to"
            ),
            ScopeRefusal::SessionNotBound { session } => write!(
                f,
                "the automation session `{session}` is not bound to the desktop capability; \
                 name the capability's endpoint instead"
            ),
            ScopeRefusal::RegionUnderScope => f.write_str(
                "a capture under an application-scoped desktop capability is of the \
                 applications' windows; a screen region is refused",
            ),
            ScopeRefusal::DragAcrossProcesses => f.write_str(
                "under an application-scoped desktop capability a drag starts and ends in the \
                 same application",
            ),
            ScopeRefusal::KeyUnderScope {
                reason: KeyRefusal::Unchecked,
            } => f.write_str(
                "under an application-scoped desktop capability a key combination is one \
                 letter, digit or named key (return, tab, space, delete, escape, an arrow, home, \
                 end, page up or page down) with modifiers",
            ),
            ScopeRefusal::KeyUnderScope {
                reason: KeyRefusal::Clipboard,
            } => f.write_str(
                "copy, cut and paste use the clipboard every application shares, which an \
                 application-scoped desktop capability does not reach",
            ),
            ScopeRefusal::KeyUnderScope {
                reason: KeyRefusal::System,
            } => f.write_str(
                "the system handles this key combination itself, outside the focused \
                 application; an application-scoped desktop capability does not send it",
            ),
            ScopeRefusal::OutputOutsideCaptureDir { requested } => write!(
                f,
                "the capture output `{requested}` is not a file name inside the desktop \
                 capability's capture directory"
            ),
            ScopeRefusal::KillSwitch => {
                f.write_str("only the user may stop or resume desktop automation")
            }
        }
    }
}

impl std::error::Error for ScopeRefusal {}

#[cfg(test)]
mod tests {
    //! The scope rules, one verb class at a time. The resolutions stand for
    //! what the daemon's backend reads from the OS; the requests are what an
    //! agent sends, including claims the OS contradicts.

    use super::*;
    use crate::desktop_input::TreeVerb;

    const NOTES: &str = "com.apple.Notes";
    const TERMINAL: &str = "com.apple.Terminal";
    const NOTES_PID: i32 = 410;
    const TERMINAL_PID: i32 = 420;

    fn notes() -> OsApp {
        OsApp {
            pid: NOTES_PID,
            app_id: Some(NOTES.to_string()),
        }
    }

    fn terminal() -> OsApp {
        OsApp {
            pid: TERMINAL_PID,
            app_id: Some(TERMINAL.to_string()),
        }
    }

    /// A capture directory that is absolute on every platform the tests run on.
    fn capture_dir() -> PathBuf {
        std::env::temp_dir().join("ah-desktop-captures").join("capability-1")
    }

    fn scope_of(apps: &[&str]) -> CapabilityScope {
        let apps: Vec<String> = apps.iter().map(|app| app.to_string()).collect();
        CapabilityScope::mint(
            Some(SCOPE_ENFORCEMENT_VERSION),
            &apps,
            DEFAULT_ACCESSIBILITY_ENDPOINT,
            &capture_dir(),
        )
        .expect("a well-formed scope is minted")
    }

    /// A capability scoped to Notes.
    fn notes_only() -> CapabilityScope {
        scope_of(&[NOTES])
    }

    /// An unscoped capability.
    fn any_app() -> CapabilityScope {
        scope_of(&[])
    }

    fn target_at(endpoint: &str) -> Target {
        Target {
            session: None,
            force_new: false,
            endpoint: endpoint.to_string(),
        }
    }

    fn target() -> Target {
        target_at(DEFAULT_ACCESSIBILITY_ENDPOINT)
    }

    fn click(app: Option<&str>) -> DesktopOp {
        DesktopOp::Click {
            x: 10.0,
            y: 20.0,
            button: "left".to_string(),
            app: app.map(str::to_string),
        }
    }

    fn tree(app: Option<&str>, endpoint: &str) -> DesktopOp {
        DesktopOp::Tree {
            verb: TreeVerb::Tree,
            target: target_at(endpoint),
            app: app.map(str::to_string),
            max_depth: 4,
        }
    }

    fn screenshot(output: Option<&str>) -> DesktopOp {
        DesktopOp::Screenshot {
            region: None,
            output: output.map(str::to_string),
        }
    }

    fn record(output: Option<&str>) -> DesktopOp {
        DesktopOp::Record {
            duration_secs: 1.0,
            output: output.map(str::to_string),
        }
    }

    /// One target the OS reports for every target the verb has.
    fn every_target_is(op: &DesktopOp, app: &OsApp) -> Resolution {
        match reach(op) {
            Reach::Targets(kinds) => {
                Resolution::Targets(kinds.iter().map(|_| Some(app.clone())).collect())
            }
            Reach::Across | Reach::KillSwitch => panic!("{} is not a targeted verb", op.verb()),
        }
    }

    fn running() -> Resolution {
        Resolution::Running(vec![
            notes(),
            terminal(),
            OsApp {
                pid: 430,
                app_id: None,
            },
        ])
    }

    /// Every input verb, none of them claiming an application.
    fn input_verbs() -> Vec<DesktopOp> {
        vec![
            click(None),
            DesktopOp::Scroll {
                x: 1.0,
                y: 2.0,
                delta_y: -3,
                app: None,
            },
            DesktopOp::Drag {
                from: (1.0, 2.0),
                to: (3.0, 4.0),
                app: None,
            },
            DesktopOp::Type {
                text: "invented".to_string(),
                app: None,
            },
            // A combination the focused application handles on every
            // platform; the key rules have tests of their own.
            DesktopOp::Key {
                combo: "ctrl+s".to_string(),
                app: None,
            },
            DesktopOp::Action {
                target: target(),
                app: None,
                path: "0/1".to_string(),
                action: "press".to_string(),
                value: None,
            },
            set_value(),
            DesktopOp::Focus {
                target: target(),
                app: None,
                path: "0".to_string(),
            },
            DesktopOp::FocusWindow {
                window_id: "w-7".to_string(),
                app: None,
            },
        ]
    }

    /// An accessibility action that writes a value: it types into the element.
    fn set_value() -> DesktopOp {
        DesktopOp::Action {
            target: target(),
            app: None,
            path: "0/2".to_string(),
            action: "set_value".to_string(),
            value: Some("invented".to_string()),
        }
    }

    fn key(combo: &str) -> DesktopOp {
        DesktopOp::Key {
            combo: combo.to_string(),
            app: None,
        }
    }

    /// Every observation verb that reads one application's tree.
    fn tree_verbs() -> Vec<DesktopOp> {
        [
            TreeVerb::Tree,
            TreeVerb::Find,
            TreeVerb::Element,
            TreeVerb::Text,
            TreeVerb::Wait,
        ]
        .into_iter()
        .map(|verb| DesktopOp::Tree {
            verb,
            target: target(),
            app: None,
            max_depth: 4,
        })
        .collect()
    }

    /// Every verb that names an accessibility target: the two tree actions
    /// and the tree reads.
    fn accessibility_verbs() -> Vec<DesktopOp> {
        input_verbs()
            .into_iter()
            .filter(|op| matches!(op, DesktopOp::Action { .. } | DesktopOp::Focus { .. }))
            .chain(tree_verbs())
            .collect()
    }

    /// `op` with its accessibility target replaced by `target`.
    fn retargeted(op: &DesktopOp, target: Target) -> DesktopOp {
        let mut op = op.clone();
        match &mut op {
            DesktopOp::Action { target: slot, .. }
            | DesktopOp::Focus { target: slot, .. }
            | DesktopOp::Tree { target: slot, .. } => *slot = target,
            other => panic!("{} has no accessibility target", other.verb()),
        }
        op
    }

    /// Every verb that reads across applications.
    fn across_verbs() -> Vec<DesktopOp> {
        vec![
            DesktopOp::Windows {
                app: None,
                focused: false,
                workspace: None,
            },
            DesktopOp::ListApps,
            screenshot(Some("shot.png")),
            record(Some("clip.mov")),
            DesktopOp::Ocr { region: None },
        ]
    }

    /// #515: the request names an application the capability allows, while the
    /// OS reports that the click lands in another one. The base code compared
    /// the claim with the scope and admitted it; the claim is now checked
    /// against the OS, scoped or not.
    #[test]
    fn a_claimed_app_that_differs_from_the_os_target_is_refused() {
        let lands_in_terminal = Resolution::Targets(vec![Some(terminal())]);
        for scope in [notes_only(), any_app()] {
            let refusal = scope
                .admit(&click(Some(NOTES)), &lands_in_terminal)
                .expect_err("a claim the OS contradicts is refused");
            assert_eq!(
                refusal,
                ScopeRefusal::ClaimMismatch {
                    claimed: NOTES.to_string(),
                    actual: Some(TERMINAL.to_string()),
                },
                "{:?}",
                scope.apps()
            );
        }

        // A claim the OS cannot confirm (an owner with no application id, or no
        // owner at all) is refused as well.
        let unnamed = Resolution::Targets(vec![Some(OsApp {
            pid: 430,
            app_id: None,
        })]);
        assert!(matches!(
            notes_only().admit(&click(Some(NOTES)), &unnamed),
            Err(ScopeRefusal::ClaimMismatch { actual: None, .. })
        ));
        assert_eq!(
            any_app().admit(&click(Some(NOTES)), &Resolution::Targets(vec![None])),
            Err(ScopeRefusal::TargetUnknown {
                kind: TargetKind::WindowAtPoint
            })
        );

        // The same claim on a tree read whose owner is another application.
        let owned_by_terminal =
            every_target_is(&tree(None, DEFAULT_ACCESSIBILITY_ENDPOINT), &terminal());
        assert!(matches!(
            notes_only().admit(
                &tree(Some(NOTES), DEFAULT_ACCESSIBILITY_ENDPOINT),
                &owned_by_terminal
            ),
            Err(ScopeRefusal::ClaimMismatch { .. })
        ));

        // A true claim does not stand in for the scope: claiming the
        // application the click really lands in, when the scope does not name
        // it, is refused as out of scope.
        for op in [
            click(Some(TERMINAL)),
            tree(Some(TERMINAL), DEFAULT_ACCESSIBILITY_ENDPOINT),
        ] {
            assert!(
                matches!(
                    notes_only().admit(&op, &every_target_is(&op, &terminal())),
                    Err(ScopeRefusal::OutOfScope {
                        pid: TERMINAL_PID,
                        ..
                    })
                ),
                "{}",
                op.verb()
            );
        }

        // A claim is checked against both ends of a drag, scoped or not.
        let drag = DesktopOp::Drag {
            from: (1.0, 2.0),
            to: (3.0, 4.0),
            app: Some(NOTES.to_string()),
        };
        let ends = Resolution::Targets(vec![Some(notes()), Some(terminal())]);
        for scope in [notes_only(), any_app()] {
            assert_eq!(
                scope.admit(&drag, &ends),
                Err(ScopeRefusal::ClaimMismatch {
                    claimed: NOTES.to_string(),
                    actual: Some(TERMINAL.to_string()),
                })
            );
        }

        // A claim that matches the OS is admitted, and delivery is bound to the
        // process the OS reported.
        let lands_in_notes = Resolution::Targets(vec![Some(notes())]);
        let admitted = notes_only()
            .admit(&click(Some(NOTES)), &lands_in_notes)
            .expect("a true claim inside the scope is admitted");
        assert_eq!(admitted.reached, Reached::Only(BTreeSet::from([NOTES_PID])));
        // The audit names what the OS reported, not the claim.
        assert_eq!(admitted.apps, BTreeSet::from([NOTES.to_string()]));
    }

    /// #515: every input verb is decided on the process the OS reports for its
    /// target. The base code decided on the request's `app` alone, which the
    /// backend never used to deliver the event, so the scope said nothing about
    /// where input landed; here the request claims nothing and the window under
    /// the pointer, the focused application or the tree owner decides.
    #[test]
    fn every_input_verb_refuses_an_out_of_scope_window() {
        for op in input_verbs() {
            assert!(op.is_input(), "{} is an input verb", op.verb());
            let refusal = notes_only()
                .admit(&op, &every_target_is(&op, &terminal()))
                .expect_err("input into an application outside the scope is refused");
            assert!(
                matches!(
                    &refusal,
                    ScopeRefusal::OutOfScope { pid: TERMINAL_PID, app_id: Some(id), .. }
                        if id == TERMINAL
                ),
                "{}: {refusal:?}",
                op.verb()
            );

            let admitted = notes_only()
                .admit(&op, &every_target_is(&op, &notes()))
                .unwrap_or_else(|refusal| panic!("{}: {refusal}", op.verb()));
            assert_eq!(
                admitted.reached,
                Reached::Only(BTreeSet::from([NOTES_PID])),
                "{}: input is delivered only to the admitted process",
                op.verb()
            );
        }

        // Ids are compared exactly: an id that differs only in case is another
        // application.
        let lookalike = OsApp {
            pid: 411,
            app_id: Some("com.apple.notes".to_string()),
        };
        assert!(matches!(
            notes_only().admit(&click(None), &Resolution::Targets(vec![Some(lookalike)])),
            Err(ScopeRefusal::OutOfScope { pid: 411, .. })
        ));

        // A drag that starts in scope and ends outside it (or the reverse)
        // reaches an application the capability does not name.
        let drag = DesktopOp::Drag {
            from: (1.0, 2.0),
            to: (300.0, 400.0),
            app: None,
        };
        for ends in [
            vec![Some(notes()), Some(terminal())],
            vec![Some(terminal()), Some(notes())],
        ] {
            assert!(matches!(
                notes_only().admit(&drag, &Resolution::Targets(ends)),
                Err(ScopeRefusal::OutOfScope {
                    pid: TERMINAL_PID,
                    ..
                })
            ));
        }

        // Under a scope, a target the OS names no owner for is refused.
        assert_eq!(
            notes_only().admit(&click(None), &Resolution::Targets(vec![None])),
            Err(ScopeRefusal::TargetUnknown {
                kind: TargetKind::WindowAtPoint
            })
        );
        // An unscoped capability may click where no window is.
        assert_eq!(
            any_app()
                .admit(&click(None), &Resolution::Targets(vec![None]))
                .map(|admission| admission.reached),
            Ok(Reached::Any)
        );
    }

    /// The tree verbs read one application's accessibility tree: the owner the
    /// OS reports must be in scope.
    #[test]
    fn every_tree_verb_refuses_a_tree_outside_the_scope() {
        for op in tree_verbs() {
            assert!(matches!(
                notes_only().admit(&op, &every_target_is(&op, &terminal())),
                Err(ScopeRefusal::OutOfScope {
                    kind: TargetKind::TreeOwner,
                    ..
                })
            ));
            let admitted = notes_only()
                .admit(&op, &every_target_is(&op, &notes()))
                .expect("a tree owned by an application in scope is admitted");
            assert_eq!(admitted.reached, Reached::Only(BTreeSet::from([NOTES_PID])));
        }
    }

    /// Listings and captures read across applications: under a scope they
    /// reach only the running applications the scope names.
    #[test]
    fn the_verbs_that_read_across_applications_reach_only_the_scope() {
        for op in across_verbs() {
            let admitted = notes_only()
                .admit(&op, &running())
                .unwrap_or_else(|refusal| panic!("{}: {refusal}", op.verb()));
            assert_eq!(
                admitted.reached,
                Reached::Only(BTreeSet::from([NOTES_PID])),
                "{}",
                op.verb()
            );
            assert_eq!(
                admitted.apps,
                BTreeSet::from([NOTES.to_string()]),
                "{}",
                op.verb()
            );
            assert_eq!(
                notes_only().admit(
                    &op,
                    &Resolution::Running(vec![
                        terminal(),
                        OsApp {
                            pid: 430,
                            app_id: None
                        }
                    ])
                ),
                Err(ScopeRefusal::NothingInScope),
                "{}",
                op.verb()
            );
            assert_eq!(
                any_app().admit(&op, &running()).map(|admission| admission.reached),
                Ok(Reached::Any),
                "{}",
                op.verb()
            );
        }
    }

    /// A listing keeps only the entries of admitted processes; an entry the OS
    /// gave no process is dropped under a scope.
    #[test]
    fn a_listing_keeps_only_admitted_processes() {
        let only_notes = Reached::Only(BTreeSet::from([NOTES_PID]));
        let mut windows = vec![
            ("Notes window", Some(i64::from(NOTES_PID))),
            ("Terminal window", Some(i64::from(TERMINAL_PID))),
            ("unowned window", None),
            ("out of range", Some(i64::from(i32::MAX) + 1)),
        ];
        only_notes.retain(&mut windows, |window| window.1);
        assert_eq!(windows, vec![("Notes window", Some(i64::from(NOTES_PID)))]);

        let mut all = vec![("a", Some(1)), ("b", None)];
        Reached::Any.retain(&mut all, |entry| entry.1);
        assert_eq!(all.len(), 2);
        assert!(!only_notes.admits(i64::from(TERMINAL_PID)));
        assert!(only_notes.admits(i64::from(NOTES_PID)));
    }

    /// #515: a capture is written only directly inside the capability's capture
    /// directory, whatever path the request names, scoped capability or not.
    #[test]
    fn a_capture_to_an_arbitrary_path_is_refused() {
        let dir = capture_dir();
        let outside = std::env::temp_dir().join("invented-home").join(".zshrc");
        let outside = outside.to_str().expect("a UTF-8 temp path");
        let dotdot_out = format!("{}/../escape.png", dir.display());
        let dotdot_in = format!("{}/../capability-1/shot.png", dir.display());
        let nested = format!("{}/sub/shot.png", dir.display());
        let too_long = "a".repeat(MAX_CAPTURE_NAME_LEN + 1);
        let refused = [
            outside,
            "../escape.png",
            "sub/shot.png",
            "..\\escape.png",
            dotdot_out.as_str(),
            dotdot_in.as_str(),
            nested.as_str(),
            "..",
            ".",
            "",
            "shot\u{0}.png",
            "shot\n.png",
            "C:evil.png",
            "shot.png:stream",
            too_long.as_str(),
        ];
        for scope in [notes_only(), any_app()] {
            for requested in refused {
                for op in [screenshot(Some(requested)), record(Some(requested))] {
                    let refusal = ScopeRefusal::OutputOutsideCaptureDir {
                        requested: requested.to_string(),
                    };
                    assert_eq!(
                        scope.admit(&op, &running()),
                        Err(refusal.clone()),
                        "{} to {requested:?}",
                        op.verb()
                    );
                    // Refused before the daemon asks the OS anything.
                    assert_eq!(scope.check_request(&op), Err(refusal));
                }
            }
        }

        // A bare name, or an absolute path whose parent is the capture
        // directory, is written there.
        let inside = dir.join("shot.png");
        let inside = inside.to_str().expect("a UTF-8 temp path");
        for requested in ["shot.png", inside] {
            let admitted = notes_only()
                .admit(&screenshot(Some(requested)), &running())
                .expect("a file inside the capture directory is admitted");
            assert_eq!(admitted.output, Some(dir.join("shot.png")), "{requested}");
        }
        let longest = "a".repeat(MAX_CAPTURE_NAME_LEN);
        assert_eq!(
            notes_only()
                .admit(&screenshot(Some(&longest)), &running())
                .map(|admission| admission.output),
            Ok(Some(dir.join(&longest)))
        );

        // With no name, a fresh one is chosen inside the directory.
        let first = notes_only()
            .admit(&screenshot(None), &running())
            .expect("admitted")
            .output
            .expect("a capture has an output");
        let second = notes_only()
            .admit(&screenshot(None), &running())
            .expect("admitted")
            .output
            .expect("a capture has an output");
        assert_eq!(first.parent(), Some(dir.as_path()));
        assert_eq!(second.parent(), Some(dir.as_path()));
        assert_ne!(first, second, "two unnamed screenshots never share a file");
        let first_name = first.file_name().and_then(|name| name.to_str()).expect("a name");
        assert!(first_name.starts_with("screenshot-") && first_name.ends_with(".png"));
        let recording = notes_only()
            .admit(&record(None), &running())
            .expect("admitted")
            .output
            .expect("a capture has an output");
        assert_eq!(recording.parent(), Some(dir.as_path()));
        let recording_name = recording.file_name().and_then(|name| name.to_str()).expect("a name");
        assert!(recording_name.starts_with("recording-") && recording_name.ends_with(".mov"));

        // Only the capture verbs write a file.
        assert_eq!(
            notes_only()
                .admit(&DesktopOp::ListApps, &running())
                .map(|admission| admission.output),
            Ok(None)
        );
    }

    /// A capture is put in place with a link that neither follows nor replaces
    /// what is already at the admitted name, so a symbolic link planted there
    /// does not redirect the daemon's write.
    #[cfg(unix)]
    #[test]
    fn a_capture_is_never_placed_through_a_planted_link() {
        let root = tempfile::tempdir().expect("a temporary directory");
        let captures = root.path().join("captures");
        let staging = root.path().join("staging");
        std::fs::create_dir(&captures).expect("captures");
        std::fs::create_dir(&staging).expect("staging");
        let victim = root.path().join("victim");
        std::fs::write(&victim, b"the user's file").expect("victim");

        let staged = staging.join("shot.png");
        std::fs::write(&staged, b"captured pixels").expect("staged");
        let planted = captures.join("shot.png");
        std::os::unix::fs::symlink(&victim, &planted).expect("planted link");

        let error = place_capture(&staged, &planted).expect_err("an existing name is refused");
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(
            std::fs::read(&victim).expect("victim"),
            b"the user's file",
            "the link's target is untouched"
        );
        assert!(
            staged.exists(),
            "the staged capture is kept for the daemon to discard"
        );

        // A free name is filled with the capture, and the staged name goes.
        let fresh = captures.join("fresh.png");
        place_capture(&staged, &fresh).expect("a free name is written");
        assert_eq!(std::fs::read(&fresh).expect("placed"), b"captured pixels");
        assert!(!staged.exists());
    }

    /// #515: the accessibility endpoint is the capability's. A request naming
    /// another (a remote host, another loopback port, a host name) is refused,
    /// and an admitted one carries the canonical endpoint, not the request's
    /// spelling.
    #[test]
    fn the_accessibility_endpoint_is_the_one_bound_at_the_mint() {
        let refused = [
            "http://192.0.2.10:4723",
            "http://0.0.0.0:4723",
            "http://localhost:4723",
            "http://127.0.0.1:4724",
            "http://[::1]:4723",
            "https://127.0.0.1:4723",
            "http://127.0.0.1:4723/wd/hub",
            "http://user@127.0.0.1:4723",
            "http://127.0.0.1:04723",
            "",
        ];
        for scope in [notes_only(), any_app()] {
            for op in accessibility_verbs() {
                for endpoint in refused {
                    let op = retargeted(&op, target_at(endpoint));
                    let refusal = ScopeRefusal::EndpointNotBound {
                        requested: endpoint.to_string(),
                    };
                    assert_eq!(
                        scope.admit(&op, &every_target_is(&op, &notes())),
                        Err(refusal.clone()),
                        "{} at {endpoint:?}",
                        op.verb()
                    );
                    // Refused before the daemon contacts the endpoint.
                    assert_eq!(scope.check_request(&op), Err(refusal));
                }

                // A recorded session is reached at its own endpoint, so naming
                // one is refused even beside the bound endpoint.
                let named = retargeted(
                    &op,
                    Target {
                        session: Some("s1".to_string()),
                        force_new: false,
                        endpoint: DEFAULT_ACCESSIBILITY_ENDPOINT.to_string(),
                    },
                );
                let refusal = ScopeRefusal::SessionNotBound {
                    session: "s1".to_string(),
                };
                assert_eq!(
                    scope.admit(&named, &every_target_is(&named, &notes())),
                    Err(refusal.clone()),
                    "{}",
                    named.verb()
                );
                assert_eq!(scope.check_request(&named), Err(refusal));
            }
        }
        // Exactly the accessibility verbs carry a target for this check.
        let mut every_op = input_verbs();
        every_op.extend(tree_verbs());
        every_op.extend(across_verbs());
        every_op.extend([DesktopOp::StopAll, DesktopOp::Resume]);
        for op in &every_op {
            let accessibility = matches!(
                op,
                DesktopOp::Action { .. } | DesktopOp::Focus { .. } | DesktopOp::Tree { .. }
            );
            assert_eq!(op.target().is_some(), accessibility, "{}", op.verb());
        }
        // A press, a `set_value`, a focus and the five tree reads.
        assert_eq!(accessibility_verbs().len(), 8);
        let canonical = LoopbackEndpoint::parse(DEFAULT_ACCESSIBILITY_ENDPOINT).expect("loopback");
        for endpoint in [DEFAULT_ACCESSIBILITY_ENDPOINT, "http://127.0.0.1:4723/"] {
            let op = tree(None, endpoint);
            let admitted = notes_only()
                .admit(&op, &every_target_is(&op, &notes()))
                .expect("the bound endpoint is admitted");
            assert_eq!(admitted.endpoint, Some(canonical));
            assert_eq!(canonical.to_string(), DEFAULT_ACCESSIBILITY_ENDPOINT);
        }
        // The verbs that name no accessibility session carry no endpoint.
        let admitted = notes_only()
            .admit(&click(None), &Resolution::Targets(vec![Some(notes())]))
            .expect("admitted");
        assert_eq!(admitted.endpoint, None);
        assert_eq!(notes_only().check_request(&click(None)), Ok(()));
    }

    /// #515: under a scope a capture shows only the admitted applications'
    /// windows, so a screen region (which shows whatever lies in it) is
    /// refused. An unscoped capability may capture a region.
    #[test]
    fn a_region_capture_is_refused_under_a_scope() {
        let region = Some("0,0,3000,2000".to_string());
        let shot = DesktopOp::Screenshot {
            region: region.clone(),
            output: Some("shot.png".to_string()),
        };
        let ocr = DesktopOp::Ocr { region };
        for op in [&shot, &ocr] {
            assert_eq!(
                notes_only().admit(op, &running()),
                Err(ScopeRefusal::RegionUnderScope),
                "{}",
                op.verb()
            );
            assert_eq!(
                notes_only().check_request(op),
                Err(ScopeRefusal::RegionUnderScope)
            );
            assert_eq!(
                any_app().admit(op, &running()).map(|admission| admission.reached),
                Ok(Reached::Any),
                "{}",
                op.verb()
            );
        }
    }

    /// #515: with no scope enforcement in the backend, no agent capability can
    /// be minted, so a daemon built without it fails closed.
    #[test]
    fn the_mint_guard_refuses_without_enforcement() {
        assert_eq!(
            mint_guard(None),
            Err(MintRefusal::EnforcementMissing {
                required: SCOPE_ENFORCEMENT_VERSION,
                backend: None
            })
        );
        assert_eq!(
            mint_guard(Some(SCOPE_ENFORCEMENT_VERSION - 1)),
            Err(MintRefusal::EnforcementMissing {
                required: SCOPE_ENFORCEMENT_VERSION,
                backend: Some(SCOPE_ENFORCEMENT_VERSION - 1)
            })
        );
        assert_eq!(mint_guard(Some(SCOPE_ENFORCEMENT_VERSION)), Ok(()));
        // A version the policy does not know is not "newer, so fine": a
        // backend declares the literal version it implements.
        assert_eq!(
            mint_guard(Some(SCOPE_ENFORCEMENT_VERSION + 1)),
            Err(MintRefusal::EnforcementMissing {
                required: SCOPE_ENFORCEMENT_VERSION,
                backend: Some(SCOPE_ENFORCEMENT_VERSION + 1)
            })
        );

        // The scope a capability holds can only be minted through the guard:
        // a backend that declares nothing gets no scope, scoped or not.
        for apps in [Vec::new(), vec![NOTES.to_string()]] {
            for enforcement in [None, Some(0)] {
                assert!(
                    matches!(
                        CapabilityScope::mint(
                            enforcement,
                            &apps,
                            DEFAULT_ACCESSIBILITY_ENDPOINT,
                            &capture_dir()
                        ),
                        Err(MintRefusal::EnforcementMissing { .. })
                    ),
                    "{enforcement:?} {apps:?}"
                );
            }
        }
        let message = mint_guard(None).expect_err("refused").to_string();
        assert!(
            message.contains("does not enforce application scope"),
            "{message}"
        );
        // A newer version is not "below" the policy's; the message says what
        // is needed either way.
        for declared in [SCOPE_ENFORCEMENT_VERSION - 1, SCOPE_ENFORCEMENT_VERSION + 1] {
            let message = mint_guard(Some(declared)).expect_err("refused").to_string();
            assert!(
                message.contains(&format!(
                    "at version {declared}, not the version {SCOPE_ENFORCEMENT_VERSION}"
                )),
                "{message}"
            );
            assert!(!message.contains("below"), "{message}");
        }
    }

    /// A mint is refused when its scope cannot be enforced exactly: a pattern
    /// or a malformed application id, an endpoint off the loopback interface,
    /// or a capture directory that is not a plain absolute path.
    #[test]
    fn a_mint_refuses_a_scope_it_cannot_enforce_exactly() {
        let mint = |apps: &[&str], endpoint: &str, dir: &Path| {
            let apps: Vec<String> = apps.iter().map(|app| app.to_string()).collect();
            CapabilityScope::mint(Some(SCOPE_ENFORCEMENT_VERSION), &apps, endpoint, dir)
        };
        let dir = capture_dir();
        let long = "a".repeat(MAX_APP_ID_LEN + 1);
        for bad in [
            "*",
            "com.apple.*",
            "",
            "Notes app",
            "../Notes",
            "com.apple.Notes?",
            long.as_str(),
        ] {
            assert_eq!(
                mint(&[NOTES, bad], DEFAULT_ACCESSIBILITY_ENDPOINT, &dir),
                Err(MintRefusal::BadAppId(bad.to_string())),
                "{bad:?}"
            );
        }
        for good in [
            NOTES,
            "org.gnome.TextEditor",
            "firefox",
            "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App",
        ] {
            assert!(
                mint(&[good], DEFAULT_ACCESSIBILITY_ENDPOINT, &dir).is_ok(),
                "{good}"
            );
        }
        for endpoint in [
            "http://0.0.0.0:4723",
            "http://192.0.2.10:4723",
            "http://localhost:4723",
            "https://127.0.0.1:4723",
            "http://127.0.0.1:0",
            "http://127.0.0.1:65536",
            "http://127.0.0.1:+4723",
            "http://127.0.0.1:",
            "http://127.0.0.1",
            "127.0.0.1:4723",
        ] {
            assert!(
                matches!(mint(&[], endpoint, &dir), Err(MintRefusal::BadEndpoint(_))),
                "{endpoint:?}"
            );
        }
        assert_eq!(
            mint(&[], "http://[::1]:9", &dir).map(|scope| scope.endpoint().port()),
            Ok(9)
        );
        let relative = PathBuf::from("captures");
        let climbing = dir.join("..").join("elsewhere");
        let root = dir.ancestors().last().expect("an absolute path has a root").to_path_buf();
        for bad in [relative, climbing, root] {
            assert_eq!(
                mint(&[], DEFAULT_ACCESSIBILITY_ENDPOINT, &bad),
                Err(MintRefusal::BadCaptureDir(bad.clone())),
                "{}",
                bad.display()
            );
        }
    }

    /// A resolution in a form that does not fit the verb (or that resolves
    /// fewer targets than the verb has) is a backend defect: refused, never
    /// read as "nothing to check".
    #[test]
    fn a_resolution_that_does_not_fit_the_verb_is_refused() {
        for scope in [notes_only(), any_app()] {
            assert_eq!(
                scope.admit(&click(None), &running()),
                Err(ScopeRefusal::ResolutionMismatch)
            );
            assert_eq!(
                scope.admit(
                    &screenshot(Some("shot.png")),
                    &Resolution::Targets(vec![Some(notes())])
                ),
                Err(ScopeRefusal::ResolutionMismatch)
            );
            let drag = DesktopOp::Drag {
                from: (1.0, 2.0),
                to: (3.0, 4.0),
                app: None,
            };
            assert_eq!(
                scope.admit(&drag, &Resolution::Targets(vec![Some(notes())])),
                Err(ScopeRefusal::ResolutionMismatch)
            );
            assert_eq!(
                scope.admit(&click(None), &Resolution::Targets(Vec::new())),
                Err(ScopeRefusal::ResolutionMismatch)
            );
            assert_eq!(
                scope.admit(
                    &click(None),
                    &Resolution::Targets(vec![Some(notes()), Some(terminal())])
                ),
                Err(ScopeRefusal::ResolutionMismatch),
                "a second target the verb does not have is not ignored"
            );
        }
    }

    /// The kill switch is the user's: no capability reaches it.
    #[test]
    fn the_kill_switch_is_never_reached_through_a_capability() {
        for op in [DesktopOp::StopAll, DesktopOp::Resume] {
            assert_eq!(
                any_app().admit(&op, &Resolution::Targets(Vec::new())),
                Err(ScopeRefusal::KillSwitch)
            );
        }
    }

    /// The reach of every verb, written out. A verb added to the vocabulary
    /// must get a row in `reach` (the match has no wildcard) and here, and
    /// `SCOPE_ENFORCEMENT_VERSION` must be bumped so a backend that does not
    /// resolve it stops minting.
    #[test]
    fn every_verb_has_the_reach_its_scope_check_needs() {
        let mut ops: Vec<(DesktopOp, Reach)> = Vec::new();
        for op in input_verbs() {
            // Written out, not the table's own constants, so a wrong row in
            // the table is caught here.
            let expected = match op {
                DesktopOp::Click { .. } | DesktopOp::Scroll { .. } => {
                    Reach::Targets(&[TargetKind::WindowAtPoint])
                }
                DesktopOp::Drag { .. } => {
                    Reach::Targets(&[TargetKind::WindowAtPoint, TargetKind::WindowAtPoint])
                }
                DesktopOp::Type { .. } | DesktopOp::Key { .. } => {
                    Reach::Targets(&[TargetKind::KeyboardFocus])
                }
                DesktopOp::Action { value: Some(_), .. } => Reach::Targets(&[
                    TargetKind::TreeOwner,
                    TargetKind::WindowAtElement,
                    TargetKind::KeyboardFocus,
                ]),
                DesktopOp::Action { .. } | DesktopOp::Focus { .. } => {
                    Reach::Targets(&[TargetKind::TreeOwner, TargetKind::WindowAtElement])
                }
                DesktopOp::FocusWindow { .. } => Reach::Targets(&[TargetKind::WindowOwner]),
                _ => panic!("{} is not an input verb", op.verb()),
            };
            ops.push((op, expected));
        }
        for op in tree_verbs() {
            ops.push((op, Reach::Targets(&[TargetKind::TreeOwner])));
        }
        for op in across_verbs() {
            ops.push((op, Reach::Across));
        }
        ops.push((DesktopOp::StopAll, Reach::KillSwitch));
        ops.push((DesktopOp::Resume, Reach::KillSwitch));
        // `set_value` named without a value is still a write.
        let mut named = set_value();
        if let DesktopOp::Action { value, .. } = &mut named {
            *value = None;
        }
        ops.push((
            named,
            Reach::Targets(&[
                TargetKind::TreeOwner,
                TargetKind::WindowAtElement,
                TargetKind::KeyboardFocus,
            ]),
        ));
        for (op, expected) in &ops {
            assert_eq!(reach(op), *expected, "reach of {}", op.verb());
        }
        let mut verbs: Vec<&str> = ops.iter().map(|(op, _)| op.verb()).collect();
        verbs.sort_unstable();
        verbs.dedup();
        assert_eq!(
            verbs,
            [
                "action",
                "click",
                "drag",
                "element",
                "find",
                "focus",
                "focus-window",
                "key",
                "list-apps",
                "ocr",
                "record",
                "resume",
                "screenshot",
                "scroll",
                "stop-all",
                "text",
                "tree",
                "type",
                "wait",
                "windows",
            ],
            "every verb of the vocabulary at enforcement version {SCOPE_ENFORCEMENT_VERSION}"
        );
        assert_eq!(SCOPE_ENFORCEMENT_VERSION, 2);
    }

    /// An accessibility action may be performed by events synthesized at the
    /// element's position, which land in whatever window is in front of it:
    /// a tree owned by an application in the scope is not enough when another
    /// application's window covers the element. A written value is typed into
    /// the application holding keyboard focus, which must be in scope too.
    #[test]
    fn an_action_on_an_element_another_application_covers_is_refused() {
        let press = input_verbs()
            .into_iter()
            .find(|op| matches!(op, DesktopOp::Action { value: None, .. }))
            .expect("a press");
        let focus = input_verbs()
            .into_iter()
            .find(|op| matches!(op, DesktopOp::Focus { .. }))
            .expect("a focus");
        for op in [press, focus, set_value()] {
            let mut covered = every_target_is(&op, &notes());
            if let Resolution::Targets(found) = &mut covered {
                found[1] = Some(terminal());
            }
            assert!(
                matches!(
                    notes_only().admit(&op, &covered),
                    Err(ScopeRefusal::OutOfScope {
                        kind: TargetKind::WindowAtElement,
                        pid: TERMINAL_PID,
                        ..
                    })
                ),
                "{}",
                op.verb()
            );
        }

        let focused_elsewhere =
            Resolution::Targets(vec![Some(notes()), Some(notes()), Some(terminal())]);
        assert!(matches!(
            notes_only().admit(&set_value(), &focused_elsewhere),
            Err(ScopeRefusal::OutOfScope {
                kind: TargetKind::KeyboardFocus,
                pid: TERMINAL_PID,
                ..
            })
        ));
        let admitted = notes_only()
            .admit(&set_value(), &every_target_is(&set_value(), &notes()))
            .expect("an element of an application in scope, in front, with focus");
        assert_eq!(admitted.reached, Reached::Only(BTreeSet::from([NOTES_PID])));
    }

    /// Under a scope a key combination goes to the focused application only.
    /// The system's own combinations act outside it, and copy, cut and paste
    /// move data through the clipboard every application shares (paste in an
    /// application in scope would bring in what was copied in one outside
    /// it). Each platform's rules are decided here on any host.
    #[test]
    fn a_key_combination_the_system_or_the_clipboard_handles_is_refused_under_a_scope() {
        use KeyPlatform::{MacOs, Other};
        use KeyRefusal::{Clipboard, System, Unchecked};
        let cases: &[(&str, KeyPlatform, Option<KeyRefusal>)] = &[
            // The clipboard, every spelling and platform.
            ("cmd+v", MacOs, Some(Clipboard)),
            ("CMD + V", MacOs, Some(Clipboard)),
            ("command+shift+option+v", MacOs, Some(Clipboard)),
            ("meta+c", MacOs, Some(Clipboard)),
            ("super+x", MacOs, Some(Clipboard)),
            ("ctrl+v", MacOs, Some(Clipboard)),
            ("ctrl+v", Other, Some(Clipboard)),
            ("control+shift+v", Other, Some(Clipboard)),
            ("ctrl+shift+c", Other, Some(Clipboard)),
            // macOS's own combinations.
            ("cmd+tab", MacOs, Some(System)),
            ("cmd+shift+tab", MacOs, Some(System)),
            ("cmd+space", MacOs, Some(System)),
            ("cmd+option+space", MacOs, Some(System)),
            ("cmd+alt+esc", MacOs, Some(System)),
            ("cmd+shift+3", MacOs, Some(System)),
            ("cmd+shift+5", MacOs, Some(System)),
            ("cmd+shift+q", MacOs, Some(System)),
            ("cmd+option+shift+q", MacOs, Some(System)),
            ("cmd+ctrl+q", MacOs, Some(System)),
            ("cmd+ctrl+space", MacOs, Some(System)),
            ("cmd+option+d", MacOs, Some(System)),
            ("cmd+option+h", MacOs, Some(System)),
            ("cmd+option+8", MacOs, Some(System)),
            ("ctrl+up", MacOs, Some(System)),
            ("ctrl+right", MacOs, Some(System)),
            ("ctrl+2", MacOs, Some(System)),
            ("ctrl+space", MacOs, Some(System)),
            // Linux's and Windows'.
            ("super+l", Other, Some(System)),
            ("win+r", Other, Some(System)),
            ("cmd+s", Other, Some(System)),
            ("ctrl+alt+t", Other, Some(System)),
            ("ctrl+alt+delete", Other, Some(System)),
            ("alt+tab", Other, Some(System)),
            ("alt+esc", Other, Some(System)),
            ("alt+space", Other, Some(System)),
            ("ctrl+escape", Other, Some(System)),
            ("ctrl+shift+esc", Other, Some(System)),
            // Not one key the policy can check: refused, not guessed at. The
            // macOS backend presses the last of two keys, so `cmd+a+v` would
            // paste.
            ("cmd+a+v", MacOs, Some(Unchecked)),
            ("v+a", Other, Some(Unchecked)),
            ("cmd+", MacOs, Some(Unchecked)),
            ("cmd++v", MacOs, Some(Unchecked)),
            ("", MacOs, Some(Unchecked)),
            ("cmd", MacOs, Some(Unchecked)),
            ("super", Other, Some(Unchecked)),
            ("f3", MacOs, Some(Unchecked)),
            ("cmd+f5", MacOs, Some(Unchecked)),
            ("alt+f4", Other, Some(Unchecked)),
            ("shift+insert", Other, Some(Unchecked)),
            ("print", Other, Some(Unchecked)),
            ("cmd+\u{0432}", MacOs, Some(Unchecked)),
            // The focused application's own.
            ("return", MacOs, None),
            ("shift+tab", MacOs, None),
            ("a", Other, None),
            ("ctrl+s", MacOs, None),
            ("ctrl+s", Other, None),
            ("cmd+s", MacOs, None),
            ("cmd+z", MacOs, None),
            ("cmd+shift+z", MacOs, None),
            ("cmd+a", MacOs, None),
            ("cmd+q", MacOs, None),
            ("cmd+w", MacOs, None),
            ("ctrl+a", MacOs, None),
            ("ctrl+z", Other, None),
            ("ctrl+shift+t", Other, None),
            ("alt+left", Other, None),
            ("pagedown", Other, None),
            // The Kelvin sign lowercases to `k`, for the backends and here.
            ("cmd+\u{212A}", MacOs, None),
        ];
        for (combo, platform, expected) in cases {
            assert_eq!(
                key_refusal(combo, *platform),
                *expected,
                "`{combo}` on {platform:?}"
            );
        }

        // Through the scope, before the OS is asked and again on the
        // resolution, on each platform's rules; an unscoped capability is not
        // restricted.
        let focused_notes = Resolution::Targets(vec![Some(notes())]);
        for platform in [MacOs, Other] {
            let scope = notes_only().judging_keys_as(platform);
            let paste = key("ctrl+v");
            let refusal = ScopeRefusal::KeyUnderScope { reason: Clipboard };
            assert_eq!(scope.check_request(&paste), Err(refusal.clone()));
            assert_eq!(scope.admit(&paste, &focused_notes), Err(refusal));
            assert!(scope.admit(&key("ctrl+s"), &focused_notes).is_ok());
            assert!(any_app().judging_keys_as(platform).admit(&paste, &focused_notes).is_ok());
        }
        assert_eq!(
            notes_only().judging_keys_as(MacOs).admit(&key("cmd+tab"), &focused_notes),
            Err(ScopeRefusal::KeyUnderScope { reason: System })
        );
    }

    /// A drag is one gesture, delivered to one process: under a scope its two
    /// ends belong to the same one, even when both applications are in it.
    #[test]
    fn a_drag_across_two_applications_is_refused_under_a_scope() {
        const TEXTEDIT: &str = "com.apple.TextEdit";
        let textedit = OsApp {
            pid: 440,
            app_id: Some(TEXTEDIT.to_string()),
        };
        let drag = DesktopOp::Drag {
            from: (1.0, 2.0),
            to: (300.0, 400.0),
            app: None,
        };
        let across = Resolution::Targets(vec![Some(notes()), Some(textedit)]);
        assert_eq!(
            scope_of(&[NOTES, TEXTEDIT]).admit(&drag, &across),
            Err(ScopeRefusal::DragAcrossProcesses)
        );
        let within = Resolution::Targets(vec![Some(notes()), Some(notes())]);
        assert_eq!(
            scope_of(&[NOTES, TEXTEDIT])
                .admit(&drag, &within)
                .map(|admission| admission.reached),
            Ok(Reached::Only(BTreeSet::from([NOTES_PID])))
        );
        // An unscoped capability is not restricted.
        assert_eq!(
            any_app().admit(&drag, &across).map(|admission| admission.reached),
            Ok(Reached::Any)
        );
    }

    /// The caller's refusal names no application or process the OS reported,
    /// so a refused request does not map what lies outside the scope; the
    /// audit record does name them.
    #[test]
    fn a_refusal_names_nothing_outside_the_scope_except_in_the_audit() {
        let in_terminal = Resolution::Targets(vec![Some(terminal())]);
        let refusals = [
            notes_only().admit(&click(None), &in_terminal).expect_err("out of scope"),
            any_app()
                .admit(&click(Some(NOTES)), &in_terminal)
                .expect_err("a claim the OS contradicts"),
        ];
        let pid = TERMINAL_PID.to_string();
        for refusal in &refusals {
            let message = refusal.to_string();
            assert!(!message.contains(TERMINAL), "{message}");
            assert!(!message.contains(&pid), "{message}");
            let detail = refusal.audit_detail();
            assert!(detail.contains(TERMINAL), "{detail}");
        }
        assert!(refusals[0].audit_detail().contains(&pid));
        assert_eq!(
            notes_only()
                .admit(&click(None), &Resolution::Targets(vec![None]))
                .expect_err("no owner")
                .to_string(),
            refusals[0].to_string(),
            "no owner and an owner outside the scope read the same"
        );
    }

    /// The application ids a scope names are what the consent question shows.
    #[test]
    fn the_scope_names_its_applications_for_the_consent_question() {
        assert_eq!(notes_only().apps().names(), vec![NOTES.to_string()]);
        assert!(any_app().apps().names().is_empty());
        assert_eq!(notes_only().capture_dir(), capture_dir().as_path());
    }
}
