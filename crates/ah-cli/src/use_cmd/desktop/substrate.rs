// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Desktop substrate selection, and the thin routing of `ah desktop` verbs
//! through GuiAssert when it is selected (GuiAssert Desktop Substrate, GA3).
//!
//! Spec: `specs/Computer-Use/GuiAssert-Substrate.md` § "Configuration and
//! selection" and § "Verb mapping".
//!
//! * `ah desktop --substrate native|guiassert` selects the substrate for one
//!   command (and for `ah desktop mcp-server`, every tool call it serves);
//!   `AH_DESKTOP_SUBSTRATE` selects it for every command; the flag wins.
//!   `native` is the default on every platform.
//! * When `guiassert` is selected, each routed verb calls the
//!   `ah-desktop-guiassert` binding instead of its native branch. The
//!   functions here only translate arguments and render results; every
//!   desktop mechanism is a GuiAssert verb.
//! * An explicit selection never falls back: a verb that is not routed yet is
//!   refused ([`prepare`]), and a missing or mismatched `guiassert` binary is
//!   a capability / contract error, not a reason to run natively.
//!
//! The selection is process-wide state (a [`OnceLock`] set once from the
//! parsed command line) because the verbs and the MCP server reach the
//! substrate through many free functions; threading a parameter through every
//! one of them would change dozens of signatures for a value that cannot
//! change during the process's life.

#![allow(clippy::disallowed_methods)] // CLI commands intentionally print to stdout

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use ah_desktop_guiassert::contract::{App, ImageRef, InputReport, OcrData, Window};
use ah_desktop_guiassert::mapping;
use ah_desktop_guiassert::requests::{
    AppLaunchRequest, CaptureTarget, ClickRequest, DragRequest, ElementQuery, OcrRequest,
    OcrSource, PointerButton, ScrollRequest, ScrollUnit, TreeScope, WindowsQuery,
};
use ah_desktop_guiassert::{GuiAssert, GuiAssertError, TransportKind};
use ah_domain_types::desktop_protocol::{AccessibilityNode, DesktopResult};
use anyhow::Result;
use clap::ValueEnum;

use super::{DesktopArgs, DesktopCommands};

/// Selects the desktop substrate for every `ah desktop` command and the MCP
/// server: `native` or `guiassert`. `--substrate` wins over it.
pub const SUBSTRATE_ENV: &str = "AH_DESKTOP_SUBSTRATE";

/// The `ah desktop` implicit-target variable; under the GuiAssert substrate
/// its value names the GuiAssert session (Agent Harbor starts GuiAssert
/// sessions with `--name <sessionId>`, so the ids coincide).
const SESSION_ENV: &str = "AH_DESKTOP_SESSION";

/// Which implementation runs the desktop mechanisms.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum DesktopSubstrate {
    /// Agent Harbor's own per-platform backends (the default).
    #[default]
    Native,
    /// GuiAssert's `guiassert` CLI / `guiassert serve`.
    Guiassert,
}

impl DesktopSubstrate {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "native" => Some(Self::Native),
            "guiassert" => Some(Self::Guiassert),
            _ => None,
        }
    }
}

/// The `--substrate` value of this process's command line, once parsed.
static FLAG: OnceLock<DesktopSubstrate> = OnceLock::new();

/// Set by `ah desktop mcp-server`: long-running callers default to the serve
/// transport (spec "Transports").
static PREFER_SERVE: OnceLock<()> = OnceLock::new();

/// One binding per process, so the serve daemon (when used) is shared by every
/// call and input is serialized per session across all of them.
static BINDING: Mutex<Option<GuiAssert>> = Mutex::new(None);

/// Resolve a selection from the flag and the environment value (pure, for
/// testing). An unknown environment value is a usage error, never `native`.
pub(crate) fn resolve(
    flag: Option<DesktopSubstrate>,
    env: Option<OsString>,
) -> Result<DesktopSubstrate> {
    if let Some(flag) = flag {
        return Ok(flag);
    }
    match env.filter(|v| !v.is_empty()) {
        None => Ok(DesktopSubstrate::Native),
        Some(raw) => {
            let text = raw.to_string_lossy();
            DesktopSubstrate::parse(&text).ok_or_else(|| {
                anyhow::anyhow!(
                    "invalid {SUBSTRATE_ENV}=`{text}`: expected `native` or `guiassert`"
                )
            })
        }
    }
}

/// The substrate selected for this process.
pub fn selected() -> Result<DesktopSubstrate> {
    resolve(FLAG.get().copied(), std::env::var_os(SUBSTRATE_ENV))
}

/// Make long-running callers (the MCP server) use the serve transport unless
/// `AH_GUIASSERT_TRANSPORT` says otherwise.
pub fn prefer_serve_transport() {
    let _ = PREFER_SERVE.set(());
}

/// The GuiAssert binding when the GuiAssert substrate is selected, else
/// `None`. Built once per process from the `AH_GUIASSERT_*` variables.
pub fn binding() -> Result<Option<GuiAssert>> {
    if selected()? != DesktopSubstrate::Guiassert {
        return Ok(None);
    }
    let mut slot = BINDING.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(binding) = slot.as_ref() {
        return Ok(Some(binding.clone()));
    }
    let transport = if PREFER_SERVE.get().is_some() {
        TransportKind::Serve
    } else {
        TransportKind::Cli
    };
    // GuiAssert's session records live beside Agent Harbor's own desktop
    // session metadata unless AH_GUIASSERT_STATE_DIR says otherwise.
    let default_state_dir = super::session::metadata_dir().join("guiassert");
    let binding = GuiAssert::from_env(transport, Some(default_state_dir))?;
    *slot = Some(binding.clone());
    Ok(Some(binding))
}

/// Record the `--substrate` flag and refuse, up front, a verb that the
/// selected substrate does not route — so `--substrate guiassert` never runs
/// a verb natively by accident.
pub fn prepare(args: &DesktopArgs) -> Result<()> {
    if let Some(flag) = args.substrate {
        let _ = FLAG.set(flag);
    }
    if matches!(args.subcommand, DesktopCommands::McpServer(_)) {
        prefer_serve_transport();
    }
    if selected()? != DesktopSubstrate::Guiassert {
        return Ok(());
    }
    if let Some(verb) = unrouted_verb(&args.subcommand) {
        anyhow::bail!(
            "`ah desktop {verb}` is not routed through the GuiAssert desktop substrate yet \
             (specs/Computer-Use/GuiAssert-Substrate.md); select `--substrate native` to use \
             the native backends"
        );
    }
    Ok(())
}

/// The verbs that need the GuiAssert substrate but are not routed through it
/// yet. Verbs that are Agent Harbor policy and not delegated (remote view,
/// login sessions, speech capture, browser profiles) run unchanged on both
/// substrates and are not listed.
fn unrouted_verb(command: &DesktopCommands) -> Option<&'static str> {
    use super::session::SessionCommands;
    match command {
        DesktopCommands::Session(args) => match args.command {
            SessionCommands::RemoteView(_) => None,
            _ => Some("session"),
        },
        DesktopCommands::CapturePass(_) => Some("capture-pass"),
        DesktopCommands::RecordStart(_) => Some("record-start"),
        DesktopCommands::RecordStop(_) => Some("record-stop"),
        DesktopCommands::RunScript(_) => Some("run-script"),
        DesktopCommands::InternalSessionHost(_) => Some("internal-session-host"),
        DesktopCommands::WebdriverRun(_) => Some("webdriver-run"),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Plumbing
// ---------------------------------------------------------------------------

/// The binding bound to the session a verb targets: the explicit `--session`,
/// else `AH_DESKTOP_SESSION`, else GuiAssert's default (`host`).
fn in_session(ga: &GuiAssert, explicit: Option<&str>) -> GuiAssert {
    let implicit = std::env::var(SESSION_ENV).ok().filter(|s| !s.is_empty());
    match explicit.map(str::to_string).or(implicit) {
        Some(session) => ga.with_session(session),
        None => ga.clone(),
    }
}

/// Run a blocking binding call off the async runtime.
async fn blocking<T, F>(call: F) -> Result<T, GuiAssertError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, GuiAssertError> + Send + 'static,
{
    tokio::task::spawn_blocking(call).await.unwrap_or_else(|join| {
        Err(GuiAssertError::Internal {
            verb: String::new(),
            message: format!("the GuiAssert call panicked or was cancelled: {join}"),
        })
    })
}

/// Print a verb's outcome the way the native Linux verbs do: a
/// [`DesktopResult`] under `--json`, a one-line summary otherwise. A failure
/// is also returned, so the process exits non-zero.
fn report(
    command: &str,
    json: bool,
    session: &str,
    outcome: Result<(serde_json::Value, String), GuiAssertError>,
) -> Result<()> {
    match outcome {
        Ok((data, summary)) => {
            if json {
                let result = DesktopResult {
                    session_id: session.to_string(),
                    command: command.to_string(),
                    success: true,
                    data: Some(data),
                    error: None,
                };
                println!("{}", serde_json::to_string_pretty(&result)?);
            } else {
                println!("{summary}");
            }
            Ok(())
        }
        Err(error) => {
            if json {
                let result = DesktopResult {
                    session_id: session.to_string(),
                    command: command.to_string(),
                    success: false,
                    data: None,
                    error: Some(error.to_desktop_error(session)),
                };
                println!("{}", serde_json::to_string_pretty(&result)?);
            }
            Err(error.into())
        }
    }
}

fn to_value<T: serde::Serialize>(value: &T) -> serde_json::Value {
    serde_json::to_value(value).unwrap_or(serde_json::Value::Null)
}

fn point(x: f64, y: f64) -> Result<[i64; 2], GuiAssertError> {
    mapping::desktop_point(x, y).map_err(invalid)
}

fn invalid(message: String) -> GuiAssertError {
    GuiAssertError::InvalidRequest {
        verb: String::new(),
        reason: Some("invalid-value".to_string()),
        message,
    }
}

/// An absolute output path inside the current directory, as the native
/// capture verbs default to; GuiAssert writes exactly where it is told.
fn absolute(path: PathBuf) -> Result<PathBuf, GuiAssertError> {
    if path.is_absolute() {
        return Ok(path);
    }
    std::env::current_dir()
        .map(|cwd| cwd.join(path))
        .map_err(|e| invalid(format!("cannot resolve the output path: {e}")))
}

/// `--app` (an application name) as the capture target: its front window.
fn window_of_app(ga: &GuiAssert, app: &str) -> Result<CaptureTarget, GuiAssertError> {
    let windows = ga.windows(&WindowsQuery {
        app: Some(app.to_string()),
        ..WindowsQuery::default()
    })?;
    windows
        .windows
        .first()
        .map(|w| CaptureTarget::Window(w.id.clone()))
        .ok_or_else(|| GuiAssertError::NotFound {
            verb: "windows".to_string(),
            object: ah_desktop_guiassert::NotFoundObject::Window,
            message: format!("`{app}` has no window to capture"),
        })
}

fn capture_target(
    ga: &GuiAssert,
    app: Option<&str>,
    region: Option<&str>,
) -> Result<CaptureTarget, GuiAssertError> {
    match (region, app) {
        (Some(region), _) => Ok(CaptureTarget::Region(
            mapping::region_from_corners(region).map_err(invalid)?,
        )),
        (None, Some(app)) => window_of_app(ga, app),
        (None, None) => Ok(CaptureTarget::PrimaryDisplay),
    }
}

// ---------------------------------------------------------------------------
// The provider seam (shared by the CLI verbs and the MCP server)
// ---------------------------------------------------------------------------

/// `tree` (no `--app` → `--focused`), as Agent Harbor's canonical node.
pub(crate) async fn fetch_tree(
    ga: &GuiAssert,
    session: Option<&str>,
    app: Option<&str>,
    max_depth: u32,
) -> Result<AccessibilityNode> {
    let ga = in_session(ga, session);
    let scope = app.map_or(TreeScope::Focused, |a| TreeScope::App(a.to_string()));
    let tree = blocking(move || ga.tree(&scope, Some(max_depth), None)).await?;
    Ok(mapping::accessibility_node(&tree.root))
}

/// `element-action` for an Agent Harbor action name; returns the element as
/// re-read after the action.
pub(crate) async fn perform_action(
    ga: &GuiAssert,
    session: Option<&str>,
    path: &str,
    action: &str,
    value: Option<&str>,
) -> Result<AccessibilityNode> {
    let (mapped, implied) = mapping::element_action(action).ok_or_else(|| {
        anyhow::anyhow!(
            "unknown desktop action `{action}` (expected click, activate, set_value, clear, \
             select, expand, collapse, scroll or focus)"
        )
    })?;
    let ga = in_session(ga, session);
    let path = path.to_string();
    let value = implied.map(str::to_string).or_else(|| value.map(str::to_string));
    let data = blocking(move || ga.element_action(&path, mapped, value.as_deref())).await?;
    Ok(mapping::accessibility_node(&data.element))
}

// ---------------------------------------------------------------------------
// The CLI verbs
// ---------------------------------------------------------------------------

/// `ah desktop action`.
pub(crate) async fn run_action(ga: &GuiAssert, args: &super::actions::DoActionArgs) -> Result<()> {
    let session = in_session(ga, args.session.as_deref());
    let outcome = perform_action(
        ga,
        args.session.as_deref(),
        &args.path,
        &args.action,
        args.value.as_deref(),
    )
    .await;
    report_node(
        "desktop_do_action",
        args.json,
        session.session(),
        outcome,
        &format!("performed {} on {}", args.action, args.path),
    )
}

/// `ah desktop focus <path>`.
pub(crate) async fn run_focus(ga: &GuiAssert, args: &super::actions::FocusArgs) -> Result<()> {
    let session = in_session(ga, args.session.as_deref());
    let outcome = perform_action(ga, args.session.as_deref(), &args.path, "focus", None).await;
    report_node(
        "desktop_focus",
        args.json,
        session.session(),
        outcome,
        &format!("focused {}", args.path),
    )
}

fn report_node(
    command: &str,
    json: bool,
    session: &str,
    outcome: Result<AccessibilityNode>,
    summary: &str,
) -> Result<()> {
    let outcome = match outcome {
        Ok(node) => Ok((serde_json::json!({ "element": node }), summary.to_string())),
        Err(error) => match error.downcast::<GuiAssertError>() {
            Ok(typed) => Err(typed),
            Err(other) => return Err(other),
        },
    };
    report(command, json, session, outcome)
}

fn input_outcome(
    outcome: Result<InputReport, GuiAssertError>,
    summary: impl FnOnce(&InputReport) -> String,
) -> Result<(serde_json::Value, String), GuiAssertError> {
    outcome.map(|input| {
        let text = summary(&input);
        (serde_json::json!({ "input": input }), text)
    })
}

/// `ah desktop type`. The text goes to GuiAssert over standard input, and
/// Agent Harbor's own output reports only its length.
pub(crate) async fn run_type(ga: &GuiAssert, args: &super::actions::TypeArgs) -> Result<()> {
    if args.cadence.is_some() {
        anyhow::bail!(
            "--cadence is composed from per-step requests and needs the serve transport; \
             it is not routed through the GuiAssert substrate yet"
        );
    }
    let ga = in_session(ga, args.session.as_deref());
    let session = ga.session().to_string();
    let text = args.text.clone();
    let outcome = blocking(move || ga.type_text(&text, None)).await;
    report(
        "desktop_type",
        args.json,
        &session,
        input_outcome(outcome, |input| {
            format!("typed {} character(s)", input.length.unwrap_or_default())
        }),
    )
}

/// `ah desktop key`.
pub(crate) async fn run_key(ga: &GuiAssert, args: &super::actions::KeyArgs) -> Result<()> {
    let ga = in_session(ga, args.session.as_deref());
    let session = ga.session().to_string();
    let combo = mapping::key_combo(&args.key);
    let outcome = blocking(move || ga.key(&combo)).await;
    report(
        "desktop_key",
        args.json,
        &session,
        input_outcome(outcome, |input| {
            format!("pressed {}", input.keys.as_deref().unwrap_or_default())
        }),
    )
}

fn click_request(
    x: f64,
    y: f64,
    button: &super::pointer::MouseButton,
    modifiers: Option<&str>,
) -> Result<ClickRequest, GuiAssertError> {
    use super::pointer::MouseButton;
    let (button, count) = match button {
        MouseButton::Left => (PointerButton::Left, 1),
        MouseButton::Right => (PointerButton::Right, 1),
        MouseButton::Middle => (PointerButton::Middle, 1),
        // `--button double` → `--button left --count 2` (mapping table).
        MouseButton::Double => (PointerButton::Left, 2),
    };
    let modifiers = modifiers
        .map(|m| {
            m.split(['+', ','])
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(mapping::key_combo)
                .collect()
        })
        .unwrap_or_default();
    Ok(ClickRequest {
        at: point(x, y)?,
        button,
        count,
        modifiers,
    })
}

/// `ah desktop click`.
pub(crate) async fn run_click(ga: &GuiAssert, args: &super::pointer::ClickArgs) -> Result<()> {
    if args.motion.is_some() {
        anyhow::bail!(
            "--motion is composed from per-step requests and needs the serve transport; \
             it is not routed through the GuiAssert substrate yet"
        );
    }
    let ga = in_session(ga, args.session.as_deref());
    let session = ga.session().to_string();
    let request = click_request(args.x, args.y, &args.button, args.modifiers.as_deref());
    let outcome = match request {
        Ok(request) => blocking(move || ga.click(&request)).await,
        Err(e) => Err(e),
    };
    report(
        "desktop_click",
        args.json,
        &session,
        input_outcome(outcome, |input| {
            let at = input.at.unwrap_or_default();
            format!(
                "clicked {} at ({}, {})",
                input.button.as_deref().unwrap_or("left"),
                at[0],
                at[1]
            )
        }),
    )
}

fn scroll_direction(direction: &super::pointer::ScrollDirection) -> mapping::ScrollDirection {
    use super::pointer::ScrollDirection;
    match direction {
        ScrollDirection::Up => mapping::ScrollDirection::Up,
        ScrollDirection::Down => mapping::ScrollDirection::Down,
        ScrollDirection::Left => mapping::ScrollDirection::Left,
        ScrollDirection::Right => mapping::ScrollDirection::Right,
    }
}

/// `ah desktop scroll` (`--amount` is in pixels).
pub(crate) async fn run_scroll(ga: &GuiAssert, args: &super::pointer::ScrollArgs) -> Result<()> {
    let ga = in_session(ga, args.session.as_deref());
    let session = ga.session().to_string();
    let request = mapping::scroll_delta(scroll_direction(&args.direction), args.amount)
        .map_err(invalid)
        .and_then(|(dx, dy)| {
            Ok(ScrollRequest {
                at: point(args.x, args.y)?,
                dx,
                dy,
                unit: ScrollUnit::Pixel,
            })
        });
    let outcome = match request {
        Ok(request) => blocking(move || ga.scroll(&request)).await,
        Err(e) => Err(e),
    };
    report(
        "desktop_scroll",
        args.json,
        &session,
        input_outcome(outcome, |_| {
            format!(
                "scrolled {:?} by {} at ({}, {})",
                args.direction, args.amount, args.x, args.y
            )
        }),
    )
}

/// `ah desktop drag`.
pub(crate) async fn run_drag(ga: &GuiAssert, args: &super::pointer::DragArgs) -> Result<()> {
    if args.motion.is_some() {
        anyhow::bail!(
            "--motion is a curved `drag --path` composed by Agent Harbor; it is not routed \
             through the GuiAssert substrate yet"
        );
    }
    let ga = in_session(ga, args.session.as_deref());
    let session = ga.session().to_string();
    let from = super::pointer::parse_coordinate_pair(&args.from)?;
    let to = super::pointer::parse_coordinate_pair(&args.to)?;
    let request = point(from.0, from.1).and_then(|from| {
        Ok(DragRequest {
            from,
            to: point(to.0, to.1)?,
            path: Vec::new(),
            button: None,
        })
    });
    let outcome = match request {
        Ok(request) => blocking(move || ga.drag(&request)).await,
        Err(e) => Err(e),
    };
    report(
        "desktop_drag",
        args.json,
        &session,
        input_outcome(outcome, |_| format!("dragged {from:?} -> {to:?}")),
    )
}

/// Agent Harbor's window filters over a GuiAssert listing: `--focused`
/// (`Window.focused`) and `--workspace` (`Window.document`, or the title).
pub(crate) async fn list_windows(
    ga: &GuiAssert,
    session: Option<&str>,
    app: Option<&str>,
    focused: bool,
    workspace: Option<&str>,
) -> Result<Vec<Window>> {
    let ga = in_session(ga, session);
    let query = WindowsQuery {
        app: app.map(str::to_string),
        ..WindowsQuery::default()
    };
    let mut windows = blocking(move || ga.windows(&query)).await?.windows;
    if focused {
        windows.retain(|w| w.focused);
    }
    if let Some(workspace) = workspace {
        windows.retain(|w| {
            w.document.as_deref().is_some_and(|d| d.contains(workspace))
                || w.title.as_deref().is_some_and(|t| t.contains(workspace))
        });
    }
    Ok(windows)
}

/// `ah desktop windows`.
pub(crate) async fn run_windows(ga: &GuiAssert, args: &super::windows::WindowsArgs) -> Result<()> {
    let windows = list_windows(
        ga,
        None,
        args.app.as_deref(),
        args.focused,
        args.workspace.as_deref(),
    )
    .await?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&windows)?);
    } else if windows.is_empty() {
        println!("No matching windows found.");
    } else {
        for window in &windows {
            let focus = if window.focused { " *focused*" } else { "" };
            let document =
                window.document.as_deref().map(|d| format!(" [{d}]")).unwrap_or_default();
            println!(
                "{}: \"{}\"{}{}",
                window.app,
                window.title.as_deref().unwrap_or_default(),
                document,
                focus
            );
        }
        println!("\n{} window(s) found.", windows.len());
    }
    Ok(())
}

/// `apps`.
pub(crate) async fn list_apps(ga: &GuiAssert, session: Option<&str>) -> Result<Vec<App>> {
    let ga = in_session(ga, session);
    Ok(blocking(move || ga.apps()).await?)
}

/// `ah desktop list-apps`.
pub(crate) async fn run_list_apps(
    ga: &GuiAssert,
    args: &super::convenience::ListAppsArgs,
) -> Result<()> {
    let apps = list_apps(ga, args.session.as_deref()).await?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&apps)?);
    } else {
        for app in &apps {
            let accessible = match app.accessible {
                Some(true) => "accessible",
                Some(false) => "no accessibility tree",
                None => "accessibility unknown",
            };
            println!("{} (pid {}, {accessible})", app.name, app.pid);
        }
        println!("\n{} application(s).", apps.len());
    }
    Ok(())
}

/// `ah desktop launch <command> [args…]`: `app-launch` into the session,
/// waiting `--timeout` seconds for a window.
pub(crate) async fn run_launch(
    ga: &GuiAssert,
    args: &super::convenience::LaunchArgs,
) -> Result<()> {
    let ga = in_session(ga, args.session.as_deref());
    let session = ga.session().to_string();
    let mut argv = vec![args.command.clone()];
    argv.extend(args.args.iter().cloned());
    let request = AppLaunchRequest {
        argv,
        wait_window_ms: Some(args.timeout.saturating_mul(1000)),
        env: Vec::new(),
    };
    let outcome = blocking(move || ga.app_launch(&request)).await.map(|launched| {
        let summary = match &launched.window {
            Some(window) => format!(
                "launched {} (pid {}) with window \"{}\"",
                launched.app.name,
                launched.app.pid,
                window.title.as_deref().unwrap_or_default()
            ),
            None => format!("launched {} (pid {})", launched.app.name, launched.app.pid),
        };
        (to_value(&launched), summary)
    });
    report("desktop_launch", args.json, &session, outcome)
}

/// `ah desktop screenshot`, rendered as the native capture manifest.
pub(crate) async fn run_screenshot(
    ga: &GuiAssert,
    args: &super::capture::ScreenshotArgs,
) -> Result<()> {
    let ga = in_session(ga, args.session.as_deref());
    let session = ga.session().to_string();
    let output = absolute(super::capture::resolve_output(
        &args.output,
        "screenshot",
        "png",
    ))?;
    let app = args.app.clone();
    let region = args.region.clone();
    let out = output.display().to_string();
    let image: ImageRef = blocking(move || {
        let target = capture_target(&ga, app.as_deref(), region.as_deref())?;
        ga.screenshot(&out, &target)
    })
    .await?;
    let dims = [image.width, image.height].map(|d| u32::try_from(d).unwrap_or(u32::MAX));
    let entry =
        super::capture::build_screenshot_artifact(std::path::Path::new(&image.path), Some(dims))?;
    let manifest = super::capture::single_artifact_manifest_for_session(session, entry);
    super::capture::print_capture_manifest(&manifest, args.json, "Screenshot");
    Ok(())
}

/// `ah desktop record --duration S` (blocking), rendered as the native
/// capture manifest with the measured duration (C12).
pub(crate) async fn run_record(ga: &GuiAssert, args: &super::capture::RecordArgs) -> Result<()> {
    if !(args.duration.is_finite() && args.duration > 0.0) {
        anyhow::bail!("--duration must be a positive number of seconds");
    }
    let session = in_session(ga, None);
    let session_id = session.session().to_string();
    let output = absolute(super::capture::resolve_output(
        &args.output,
        "recording",
        "mp4",
    ))?;
    let out = output.display().to_string();
    let duration_ms = (args.duration * 1000.0).round() as u64;
    let recording =
        blocking(move || session.record(&out, duration_ms, &CaptureTarget::PrimaryDisplay)).await?;
    let dims = [recording.width, recording.height].map(|d| u32::try_from(d).unwrap_or(u32::MAX));
    let mime = if recording.format == "mp4" {
        "video/mp4"
    } else {
        "image/png"
    };
    let measured = recording.duration_ms.unwrap_or_default() as f64 / 1000.0;
    let entry = super::capture::build_video_artifact_measured(
        std::path::Path::new(&recording.path),
        mime,
        dims,
        measured,
    )?;
    let manifest = super::capture::single_artifact_manifest_for_session(session_id, entry);
    super::capture::print_capture_manifest(&manifest, args.json, "Recording");
    Ok(())
}

/// OCR of the display, a region or an application's window, with every word
/// box mapped to **desktop** coordinates (`desktop = origin + image / scale`),
/// so a box is a click target.
pub(crate) async fn ocr(
    ga: &GuiAssert,
    session: Option<&str>,
    app: Option<&str>,
    region: Option<&str>,
    out: PathBuf,
) -> Result<OcrData> {
    let ga = in_session(ga, session);
    let app = app.map(str::to_string);
    let region = region.map(str::to_string);
    let out = absolute(out)?.display().to_string();
    Ok(blocking(move || {
        let target = capture_target(&ga, app.as_deref(), region.as_deref())?;
        ga.ocr(&OcrRequest {
            source: OcrSource::Capture { target, out },
            // Tesseract `eng` stays the version-1 language (Computer-Use.md).
            languages: vec!["eng".to_string()],
        })
    })
    .await?)
}

/// `ah desktop ocr`, in the native `OcrResult` shape.
pub(crate) async fn run_ocr(ga: &GuiAssert, args: &super::ocr::OcrArgs) -> Result<()> {
    let ts = chrono::Utc::now().format("%Y%m%dT%H%M%S");
    let out = PathBuf::from(format!("ocr-screenshot-{ts}.png"));
    let data = ocr(
        ga,
        args.session.as_deref(),
        args.app.as_deref(),
        args.region.as_deref(),
        out,
    )
    .await?;
    let words: Vec<super::ocr::OcrWord> = data
        .words
        .iter()
        .map(|word| {
            let [x, y, w, h] = word.desktop_bounds(&data.image);
            super::ocr::OcrWord {
                text: word.text.clone(),
                confidence: word.confidence as f32,
                bbox: [
                    x.round() as i32,
                    y.round() as i32,
                    w.round() as i32,
                    h.round() as i32,
                ],
                level: 5,
                line_num: i32::try_from(word.line).unwrap_or_default(),
                block_num: i32::try_from(word.block).unwrap_or_default(),
            }
        })
        .collect();
    let result = super::ocr::OcrResult {
        screenshot_path: data.image.path.clone(),
        words,
        full_text: data.text.clone(),
    };
    if args.json {
        println!("{}", serde_json::to_string_pretty(&result)?);
    } else {
        if result.full_text.is_empty() {
            println!("(no text recognised)");
        } else {
            println!("{}", result.full_text);
        }
        println!(
            "\n[OCR: {} word(s) from {}; boxes in desktop coordinates]",
            result.words.len(),
            result.screenshot_path
        );
    }
    // As on the native path, the capture is a temporary.
    let _ = std::fs::remove_file(&data.image.path);
    Ok(())
}

/// `ah desktop doctor`: `version` and `capabilities --probe`, with Agent
/// Harbor's features derived from `capabilities.features`.
pub(crate) async fn run_doctor(ga: &GuiAssert, args: &super::doctor::DoctorArgs) -> Result<()> {
    use super::doctor::{CapabilityEntry, CapabilityReport, CapabilityState};
    use ah_desktop_guiassert::contract::FeatureState;

    let ga = in_session(ga, None);
    let request_permissions = args.request_permissions;
    let (version, capabilities) = blocking(move || {
        if request_permissions {
            ga.permissions(Some("accessibility"))?;
        }
        Ok((ga.version()?, ga.capabilities(true)?))
    })
    .await?;
    let report = CapabilityReport {
        host: capabilities.platform.clone(),
        execution_mode: format!(
            "guiassert {} ({} {}.{})",
            version.guiassert,
            version.contract.name,
            version.contract.major,
            version.contract.minor
        ),
        capabilities: capabilities
            .features
            .iter()
            .map(|feature| CapabilityEntry {
                feature: feature.feature.clone(),
                state: match feature.state {
                    FeatureState::Supported => CapabilityState::Supported,
                    FeatureState::Available => CapabilityState::Available,
                    FeatureState::Degraded => CapabilityState::Degraded,
                    FeatureState::Unavailable => CapabilityState::Unavailable,
                },
                requires: vec![format!("guiassert:{}", feature.backend)],
                reason_code: feature.reason.clone(),
                details: feature.remedy.clone(),
            })
            .collect(),
    };
    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        super::doctor::render_human(&report);
        let c = &version.compiled;
        println!();
        println!(
            "GuiAssert backends: capture {:?}, ocr {:?}, tree {:?}, input {:?}, session {:?}, media {:?}",
            c.capture, c.ocr, c.tree, c.input, c.session, c.media
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// The MCP server
// ---------------------------------------------------------------------------

/// Execute one MCP tool call through GuiAssert (the serve transport, by
/// default, since the MCP server is long-running). A tool that is not routed
/// yet is refused by name, never answered with an empty success.
pub(crate) async fn execute_mcp(
    ga: &GuiAssert,
    request: &super::mcp_tools::DesktopToolRequest,
    session: Option<&str>,
) -> Result<serde_json::Value> {
    use super::mcp_tools::DesktopToolRequest;
    use ah_domain_types::desktop_requests::DesktopRequest;

    const DEFAULT_MAX_DEPTH: u32 = 10;
    let shared = match request {
        DesktopToolRequest::Windows(windows) => {
            let listed = list_windows(
                ga,
                session,
                windows.app.as_deref(),
                windows.focused,
                windows.workspace.as_deref(),
            )
            .await?;
            return Ok(to_value(&listed));
        }
        DesktopToolRequest::Shared(shared) => shared,
    };
    let bound = in_session(ga, session);
    match shared {
        DesktopRequest::GetTree { app, max_depth } => Ok(to_value(
            &fetch_tree(
                ga,
                session,
                app.as_deref(),
                max_depth.unwrap_or(DEFAULT_MAX_DEPTH),
            )
            .await?,
        )),
        DesktopRequest::FindElements {
            role,
            name,
            state,
            app,
        } => {
            // Agent Harbor's `--name` is a case-insensitive substring (C13).
            let query = ElementQuery {
                scope: app.clone().map(TreeScope::App),
                role: role.clone(),
                name_contains: name.clone(),
                ignore_case: name.is_some(),
                states: state.iter().cloned().collect(),
                ..ElementQuery::default()
            };
            let found = blocking(move || bound.find(&query)).await?;
            let nodes: Vec<AccessibilityNode> =
                found.elements.iter().map(mapping::accessibility_node).collect();
            Ok(to_value(&nodes))
        }
        DesktopRequest::GetElement { path } => {
            let path = path.clone();
            let node = blocking(move || bound.element(&path)).await?;
            Ok(to_value(&mapping::accessibility_node(&node)))
        }
        DesktopRequest::GetText { path } => {
            let lookup = path.clone();
            let node = blocking(move || bound.element(&lookup)).await?;
            // The first non-empty of `Node.text` (C2), `value`, `name`.
            let text = [&node.text, &node.value, &node.name]
                .into_iter()
                .flatten()
                .find(|t| !t.is_empty())
                .cloned()
                .unwrap_or_default();
            Ok(serde_json::json!({ "path": path, "text": text }))
        }
        DesktopRequest::DoAction {
            path,
            action,
            value,
        } => {
            let node = perform_action(ga, session, path, action, value.as_deref()).await?;
            Ok(serde_json::json!({ "ok": true, "path": path, "action": action, "element": node }))
        }
        DesktopRequest::Focus { path } => {
            let node = perform_action(ga, session, path, "focus", None).await?;
            Ok(serde_json::json!({ "ok": true, "path": path, "action": "focus", "element": node }))
        }
        DesktopRequest::Type { text, cadence } => {
            if cadence.is_some() {
                anyhow::bail!(
                    "desktop_type cadence is not routed through the GuiAssert substrate yet"
                );
            }
            let text = text.clone();
            let input = blocking(move || bound.type_text(&text, None)).await?;
            // The length, never the text (spec "Secrets are not echoed").
            Ok(serde_json::json!({ "ok": true, "action": "type", "length": input.length }))
        }
        DesktopRequest::Key { key } => {
            let combo = mapping::key_combo(key);
            let input = blocking(move || bound.key(&combo)).await?;
            Ok(serde_json::json!({ "ok": true, "action": "key", "keys": input.keys }))
        }
        DesktopRequest::Click {
            x,
            y,
            button,
            modifiers,
            motion,
        } => {
            if motion.is_some() {
                anyhow::bail!(
                    "desktop_click motion is not routed through the GuiAssert substrate yet"
                );
            }
            let button = match button.as_deref().unwrap_or("left") {
                "left" => super::pointer::MouseButton::Left,
                "right" => super::pointer::MouseButton::Right,
                "middle" => super::pointer::MouseButton::Middle,
                "double" => super::pointer::MouseButton::Double,
                other => anyhow::bail!("unknown mouse button `{other}`"),
            };
            let request = click_request(*x, *y, &button, modifiers.as_deref())?;
            let input = blocking(move || bound.click(&request)).await?;
            Ok(serde_json::json!({ "ok": true, "action": "click", "input": input }))
        }
        DesktopRequest::ListApps => Ok(to_value(&list_apps(ga, session).await?)),
        other => anyhow::bail!(
            "the MCP server does not yet execute {} through the GuiAssert substrate; \
             select the native substrate for it",
            other.mcp_tool_name()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_is_the_default_and_the_flag_wins() {
        assert_eq!(resolve(None, None).unwrap(), DesktopSubstrate::Native);
        assert_eq!(
            resolve(None, Some("".into())).unwrap(),
            DesktopSubstrate::Native
        );
        assert_eq!(
            resolve(None, Some("guiassert".into())).unwrap(),
            DesktopSubstrate::Guiassert
        );
        assert_eq!(
            resolve(Some(DesktopSubstrate::Native), Some("guiassert".into())).unwrap(),
            DesktopSubstrate::Native
        );
        assert_eq!(
            resolve(Some(DesktopSubstrate::Guiassert), None).unwrap(),
            DesktopSubstrate::Guiassert
        );
    }

    #[test]
    fn an_unknown_environment_value_is_an_error_not_native() {
        let err = resolve(None, Some("gosti".into())).unwrap_err();
        assert!(err.to_string().contains(SUBSTRATE_ENV), "{err}");
    }

    #[test]
    fn double_click_is_a_left_click_counted_twice() {
        let request = click_request(
            10.4,
            20.6,
            &super::super::pointer::MouseButton::Double,
            Some("ctrl+shift"),
        )
        .unwrap();
        assert_eq!(request.at, [10, 21]);
        assert_eq!(request.button, PointerButton::Left);
        assert_eq!(request.count, 2);
        assert_eq!(
            request.modifiers,
            vec!["ctrl".to_string(), "shift".to_string()]
        );
    }
}
