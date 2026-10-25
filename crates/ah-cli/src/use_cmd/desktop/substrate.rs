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
//!   With neither, the platform default applies ([`PLATFORM_DEFAULT`]):
//!   `guiassert` on Linux (GA5a, after GuiAssert's Linux parity, GS13/GS15),
//!   `native` on macOS and Windows until their parity milestones (GS12,
//!   GS14). `native` stays selectable everywhere until the native backends
//!   are removed (GA6 / GS16).
//! * When `guiassert` is selected, each routed verb calls the
//!   `ah-desktop-guiassert` binding instead of its native branch. The
//!   functions here only translate arguments and render results; every
//!   desktop mechanism is a GuiAssert verb.
//! * A selection never falls back, the platform default included: a verb
//!   that is not routed yet is refused ([`prepare`]), and a missing or
//!   mismatched `guiassert` binary is a capability / contract error naming
//!   the fix (the dev shell, the `ah` package, `AH_GUIASSERT_BIN`, or
//!   `--substrate native`), not a reason to run natively.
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

use super::substrate_pacing;
use super::{DesktopArgs, DesktopCommands};

/// Selects the desktop substrate for every `ah desktop` command and the MCP
/// server: `native` or `guiassert`. `--substrate` wins over it.
pub const SUBSTRATE_ENV: &str = "AH_DESKTOP_SUBSTRATE";

/// The `ah desktop` implicit-target variable; under the GuiAssert substrate
/// its value names the GuiAssert session (Agent Harbor starts GuiAssert
/// sessions with `--name <sessionId>`, so the ids coincide).
const SESSION_ENV: &str = "AH_DESKTOP_SESSION";

/// Which implementation runs the desktop mechanisms.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum DesktopSubstrate {
    /// Agent Harbor's own per-platform backends (the default on macOS and
    /// Windows).
    Native,
    /// GuiAssert's `guiassert` CLI / `guiassert serve` (the default on
    /// Linux).
    Guiassert,
}

/// The substrate used when neither `--substrate` nor `AH_DESKTOP_SUBSTRATE`
/// selects one (specs/Computer-Use/GuiAssert-Substrate.md § "Configuration
/// and selection"). The default flips per platform only after GuiAssert's
/// parity evidence for that platform: Linux has it (GuiAssert GS13, Agent
/// Harbor GA5a); macOS waits for GS12 and Windows for GS14.
#[cfg(target_os = "linux")]
pub const PLATFORM_DEFAULT: DesktopSubstrate = DesktopSubstrate::Guiassert;
/// The substrate used when neither `--substrate` nor `AH_DESKTOP_SUBSTRATE`
/// selects one; see the Linux definition.
#[cfg(not(target_os = "linux"))]
pub const PLATFORM_DEFAULT: DesktopSubstrate = DesktopSubstrate::Native;

impl DesktopSubstrate {
    /// The spelling of `--substrate` and `AH_DESKTOP_SUBSTRATE` (and of the
    /// `substrate` field `ah desktop doctor` reports).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Guiassert => "guiassert",
        }
    }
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

/// Resolve a selection from the flag and the environment value, with this
/// platform's default ([`PLATFORM_DEFAULT`]).
pub(crate) fn resolve(
    flag: Option<DesktopSubstrate>,
    env: Option<OsString>,
) -> Result<DesktopSubstrate> {
    resolve_with_default(flag, env, PLATFORM_DEFAULT)
}

/// Resolve a selection from the flag, the environment value and a platform
/// default (pure, so every platform's default is testable on one host). The
/// flag wins, then a non-empty variable; an unknown variable value is a
/// usage error, never the default.
pub(crate) fn resolve_with_default(
    flag: Option<DesktopSubstrate>,
    env: Option<OsString>,
    default: DesktopSubstrate,
) -> Result<DesktopSubstrate> {
    if let Some(flag) = flag {
        return Ok(flag);
    }
    match env.filter(|v| !v.is_empty()) {
        None => Ok(default),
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

/// Select the native substrate for this whole test process, as
/// `--substrate native` does for a command: for unit tests of the native
/// paths, which would otherwise run on the Linux default (GuiAssert). A
/// process-wide choice, like the flag it stands in for.
#[cfg(test)]
pub(crate) fn select_native_for_tests() {
    let _ = FLAG.set(DesktopSubstrate::Native);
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
    if prefers_serve(&args.subcommand) {
        prefer_serve_transport();
    }
    if selected()? != DesktopSubstrate::Guiassert {
        return Ok(());
    }
    if let Some(verb) = unrouted_verb(&args.subcommand) {
        anyhow::bail!(
            "`ah desktop {verb}` is not routed through the GuiAssert desktop substrate \
             (specs/Computer-Use/GuiAssert-Substrate.md); select `--substrate native` to use \
             the native backends"
        );
    }
    if requests_new_session(&args.subcommand) {
        anyhow::bail!(
            "--new is not supported on the GuiAssert desktop substrate: start the session with \
             `ah desktop session new` and pass it with --session (or AH_DESKTOP_SESSION)"
        );
    }
    Ok(())
}

/// Whether a verb asks for a fresh session with `--new`. The native verbs
/// create one through the native lifecycle host; on the GuiAssert substrate a
/// session is started only by `session new` (spec § "Sessions"), so `--new`
/// is refused up front rather than silently ignored.
fn requests_new_session(command: &DesktopCommands) -> bool {
    match command {
        DesktopCommands::Tree(args) => args.new_session,
        DesktopCommands::Find(args) => args.new_session,
        DesktopCommands::Element(args) => args.new_session,
        DesktopCommands::Text(args) => args.new_session,
        DesktopCommands::Wait(args) => args.new_session,
        DesktopCommands::Action(args) => args.new_session,
        DesktopCommands::Focus(args) => args.new_session,
        DesktopCommands::Type(args) => args.new_session,
        DesktopCommands::Key(args) => args.new_session,
        DesktopCommands::Click(args) => args.new_session,
        DesktopCommands::Scroll(args) => args.new_session,
        DesktopCommands::Drag(args) => args.new_session,
        DesktopCommands::RunScript(args) => args.new_session,
        DesktopCommands::Launch(args) => args.new_session,
        DesktopCommands::ListApps(args) => args.new_session,
        DesktopCommands::Screenshot(args) => args.new_session,
        DesktopCommands::Ocr(args) => args.new_session,
        DesktopCommands::SrNavigate(args) => args.new_session,
        DesktopCommands::SrSpeakElement(args) => args.new_session,
        _ => false,
    }
}

/// Whether a command is a long-running or multi-step user of GuiAssert, which
/// defaults to the serve transport (spec "Transports"): the MCP server, a
/// script, a capture pass, and an input verb with human cadence or motion,
/// which is composed from per-step requests that are ordered per session and
/// cost no process start only over serve (spec "Inputs that differ between
/// transports"). `AH_GUIASSERT_TRANSPORT` still overrides the default.
fn prefers_serve(command: &DesktopCommands) -> bool {
    match command {
        DesktopCommands::McpServer(_)
        | DesktopCommands::RunScript(_)
        | DesktopCommands::CapturePass(_) => true,
        DesktopCommands::Type(args) => args.cadence.is_some(),
        DesktopCommands::Click(args) => args.motion.is_some(),
        DesktopCommands::Drag(args) => args.motion.is_some(),
        _ => false,
    }
}

/// The verbs that need the GuiAssert substrate but are not routed through it.
/// Verbs that are Agent Harbor policy and not delegated (remote view, login
/// sessions, speech capture, browser profiles, and the registry-only session
/// verbs `attach`, `shell`, `bind` and `show`) run unchanged on both
/// substrates and are not listed.
///
/// * `session restart-appium` restarts the native session's Appium server;
///   a GuiAssert session has none.
/// * `webdriver-run` runs an application under the native AT-SPI WebDriver,
///   which GuiAssert's own session host replaces.
/// * `internal-session-host` is routed only as the policy host of a GuiAssert
///   session (`--guiassert-session`, spawned by `session new`); without it
///   the host would bootstrap the native desktop.
fn unrouted_verb(command: &DesktopCommands) -> Option<&'static str> {
    use super::session::SessionCommands;
    match command {
        DesktopCommands::Session(args) => match args.command {
            SessionCommands::RestartAppium(_) => Some("session restart-appium"),
            _ => None,
        },
        DesktopCommands::InternalSessionHost(args) if args.guiassert_session.is_none() => {
            Some("internal-session-host")
        }
        DesktopCommands::WebdriverRun(_) => Some("webdriver-run"),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Plumbing
// ---------------------------------------------------------------------------

/// The binding bound to the session a verb targets ([`target_session`]).
pub(crate) fn in_session(ga: &GuiAssert, explicit: Option<&str>) -> GuiAssert {
    match target_session(explicit) {
        Some(session) => ga.with_session(session),
        None => ga.clone(),
    }
}

/// The GuiAssert session a verb targets, resolved the way every `ah desktop`
/// verb resolves its session (specs/Computer-Use/GuiAssert-Substrate.md §
/// "Sessions", "Session targeting"):
///
/// 1. the explicit `--session`, else `AH_DESKTOP_SESSION`: an Agent Harbor
///    session id or friendly name in the registry is translated to the
///    GuiAssert session its desktop is (the same id for an isolated session,
///    `host` for a `local` one); any other value is passed through as a
///    GuiAssert session id, so a GuiAssert session Agent Harbor did not start
///    (and `host`) can still be named, and an unknown name is GuiAssert's
///    session-gone error, never another session;
/// 2. otherwise Agent Harbor's default resolution (the process-tree owner
///    walk, then the unique live session), over GuiAssert-backed sessions
///    only;
/// 3. otherwise `None`: GuiAssert's own default, the `host` session.
///
/// A resolved registry entry is touched, which keeps the lifecycle host's
/// idle reaper from ending a session that is in use. The registry is
/// best-effort here: when it cannot be opened (no runtime directory), the
/// name is passed through unchanged.
pub(crate) fn target_session(explicit: Option<&str>) -> Option<String> {
    use ah_automation_sessions::{EntityKind, Registry};
    let named = explicit
        .map(str::to_string)
        .or_else(|| std::env::var(SESSION_ENV).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let registry = Registry::open(EntityKind::Desktop).ok();
    let entity = match (&named, &registry) {
        (Some(name), Some(registry)) => registry.get(name).ok().flatten(),
        (None, Some(registry)) => registry
            .resolve_default(std::process::id(), Some(super::session::GUIASSERT_PROFILE))
            .ok()
            .flatten(),
        (_, None) => None,
    };
    let resolved = entity.as_ref().and_then(super::session::guiassert_session_of);
    if let (Some(entity), Some(_), Some(registry)) = (&entity, &resolved, &registry) {
        let _ = registry.touch(&entity.id);
    }
    resolved.or(named)
}

/// A binding for stopping a GuiAssert-backed session's desktop, whichever
/// substrate this command selected: the session's registry entry records that
/// GuiAssert owns its desktop, so this is not a fallback.
pub(crate) fn teardown_binding() -> Result<GuiAssert> {
    if let Some(binding) = binding()? {
        return Ok(binding);
    }
    let default_state_dir = super::session::metadata_dir().join("guiassert");
    Ok(GuiAssert::from_env(
        TransportKind::Cli,
        Some(default_state_dir),
    )?)
}

/// A binding of its own for an agent-owned (`--lifetime owner`) session
/// (spec § "Sessions"): always the serve transport over a `--stdio` daemon
/// that is this process's child, never the shared [`binding`] and never a
/// socket of another daemon, whatever `AH_GUIASSERT_TRANSPORT` and
/// `AH_GUIASSERT_SOCKET` say. GuiAssert ties an owner session to its
/// client's connection, so the session ends when this process does, however
/// it ends: a killed process closes the daemon's standard input, and the
/// daemon stops the session (GuiAssert spec §8.7). The other `AH_GUIASSERT_*`
/// variables apply as for every binding.
pub(crate) fn owner_binding() -> Result<GuiAssert> {
    let default_state_dir = super::session::metadata_dir().join("guiassert");
    let mut config = ah_desktop_guiassert::GuiAssertConfig::from_env(
        TransportKind::Serve,
        Some(default_state_dir),
    )?;
    config.transport = TransportKind::Serve;
    config.socket = None;
    Ok(GuiAssert::new(config))
}

/// Run a blocking binding call off the async runtime.
pub(crate) async fn blocking<T, F>(call: F) -> Result<T, GuiAssertError>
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
pub(crate) fn absolute(path: PathBuf) -> Result<PathBuf, GuiAssertError> {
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
    let ga = in_session(ga, session);
    let path = path.to_string();
    let action = action.to_string();
    let value = value.map(str::to_string);
    tokio::task::spawn_blocking(move || {
        perform_action_blocking(&ga, &path, &action, value.as_deref())
    })
    .await
    .map_err(|join| anyhow::anyhow!("the GuiAssert call panicked or was cancelled: {join}"))?
}

/// [`perform_action`] on an already bound handle, blocking.
pub(crate) fn perform_action_blocking(
    ga: &GuiAssert,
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
    let value = implied.or(value);
    let data = ga.element_action(path, mapped, value)?;
    Ok(mapping::accessibility_node(&data.element))
}

/// `find` with an Agent Harbor `--role` (its AT-SPI spellings, see
/// [`mapping::ah_role`]): one `find --role` per GuiAssert role that can carry
/// that name ([`mapping::contract_roles`]), then only the nodes whose
/// translated role is the one asked for (`password text` and `text` are both
/// GuiAssert `text-field`s). A name outside the table (a platform role name
/// that [`mapping::ah_role`] passes through, or GuiAssert's own spelling) is
/// matched the same way against an unfiltered `find`, so the result is
/// always exactly the nodes whose Agent Harbor role is `role`, as the CLI's
/// `find --role` filter over the mapped tree gives (`elements::ElementFilter`).
fn find_by_ah_role(
    ga: &GuiAssert,
    query: ElementQuery,
    role: Option<&str>,
) -> Result<Vec<AccessibilityNode>, GuiAssertError> {
    let Some(role) = role else {
        let found = ga.find(&query)?;
        return Ok(found.elements.iter().map(mapping::accessibility_node).collect());
    };
    let contract: Vec<Option<String>> = match mapping::contract_roles(role) {
        roles if roles.is_empty() => vec![None],
        roles => roles.into_iter().map(|r| Some(r.to_string())).collect(),
    };
    let mut nodes = Vec::new();
    for contract_role in contract {
        let found = ga.find(&ElementQuery {
            role: contract_role,
            ..query.clone()
        })?;
        nodes.extend(
            found
                .elements
                .iter()
                .map(mapping::accessibility_node)
                .filter(|node| node.role.eq_ignore_ascii_case(role)),
        );
    }
    Ok(nodes)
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
        serde_json::json!({ "path": args.path, "action": args.action }),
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
        serde_json::json!({ "path": args.path }),
        &format!("focused {}", args.path),
    )
}

/// Report an element verb: the fields the native verb reports (`fields`,
/// see [`with_native_fields`]) and the element GuiAssert acted on.
fn report_node(
    command: &str,
    json: bool,
    session: &str,
    outcome: Result<AccessibilityNode>,
    fields: serde_json::Value,
    summary: &str,
) -> Result<()> {
    let outcome = match outcome {
        Ok(node) => Ok((
            with_native_fields(fields, "element", to_value(&node)),
            summary.to_string(),
        )),
        Err(error) => match error.downcast::<GuiAssertError>() {
            Ok(typed) => Err(typed),
            Err(other) => return Err(other),
        },
    };
    report(command, json, session, outcome)
}

/// The `data` of a GuiAssert-routed verb's `--json` result: the fields the
/// native verb reports (`fields`, an object), so a caller reads the same
/// keys whichever substrate answered (specs/CLI/desktop.md § "JSON
/// results"), plus GuiAssert's own report under `key` (`input`, `element`,
/// and so on). The native implementation details (`provider`,
/// `injectionPoint`, `tree_confirmed`) are not imitated.
pub(crate) fn with_native_fields(
    fields: serde_json::Value,
    key: &str,
    report: serde_json::Value,
) -> serde_json::Value {
    let mut data = match fields {
        serde_json::Value::Object(map) => map,
        _ => serde_json::Map::new(),
    };
    data.insert(key.to_string(), report);
    serde_json::Value::Object(data)
}

/// The native `x` / `y` of a pointer verb.
fn native_point(x: f64, y: f64) -> serde_json::Value {
    serde_json::json!({ "x": x, "y": y })
}

fn input_outcome(
    outcome: Result<InputReport, GuiAssertError>,
    fields: impl FnOnce(&InputReport) -> serde_json::Value,
    summary: impl FnOnce(&InputReport) -> String,
) -> Result<(serde_json::Value, String), GuiAssertError> {
    outcome.map(|input| {
        let text = summary(&input);
        let fields = fields(&input);
        (with_native_fields(fields, "input", to_value(&input)), text)
    })
}

/// `ah desktop type`. The text goes to GuiAssert over standard input, and
/// Agent Harbor's own output reports only its length.
pub(crate) async fn run_type(ga: &GuiAssert, args: &super::actions::TypeArgs) -> Result<()> {
    let cadence = args.cadence.as_deref().map(substrate_pacing::parse_cadence).transpose()?;
    let ga = in_session(ga, args.session.as_deref());
    let session = ga.session().to_string();
    let text = args.text.clone();
    if let Some(cadence) = cadence {
        let delivery =
            substrate_pacing::delivery(&ga, "--cadence", substrate_pacing::is_strict(&cadence))?;
        if delivery == substrate_pacing::Delivery::Composed {
            let outcome =
                blocking(move || substrate_pacing::type_with_cadence(&ga, &text, &cadence)).await;
            return report(
                "desktop_type",
                args.json,
                &session,
                outcome.map(|paced| {
                    (
                        serde_json::json!({ "length": paced.length,
                                            "input": { "kind": "type", "length": paced.length },
                                            "cadence": paced }),
                        format!(
                            "typed {} character(s) with human cadence ({} keystroke(s), {} \
                             corrected typo(s))",
                            paced.length, paced.keystrokes, paced.typos
                        ),
                    )
                }),
            );
        }
    }
    let outcome = blocking(move || ga.type_text(&text, None)).await;
    report(
        "desktop_type",
        args.json,
        &session,
        // The native verb echoes the text; this one reports only its
        // length (spec "Secrets are not echoed").
        input_outcome(
            outcome,
            |input| serde_json::json!({ "length": input.length }),
            |input| format!("typed {} character(s)", input.length.unwrap_or_default()),
        ),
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
        input_outcome(
            outcome,
            |_| serde_json::json!({ "key": args.key }),
            |input| format!("pressed {}", input.keys.as_deref().unwrap_or_default()),
        ),
    )
}

pub(crate) fn click_request(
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
    let motion = args.motion.as_deref().map(substrate_pacing::parse_motion).transpose()?;
    let ga = in_session(ga, args.session.as_deref());
    let session = ga.session().to_string();
    let request = click_request(args.x, args.y, &args.button, args.modifiers.as_deref());
    let outcome = match request {
        Ok(request) => {
            let paced = match &motion {
                Some(_) => {
                    substrate_pacing::delivery(&ga, "--motion", false)?
                        == substrate_pacing::Delivery::Composed
                }
                None => false,
            };
            blocking(move || click_paced(&ga, &request, motion.as_ref().filter(|_| paced))).await
        }
        Err(e) => Err(e),
    };
    report(
        "desktop_click",
        args.json,
        &session,
        input_outcome(
            outcome,
            |_| {
                with_native_fields(
                    native_point(args.x, args.y),
                    "button",
                    format!("{:?}", args.button).to_lowercase().into(),
                )
            },
            |input| {
                let at = input.at.unwrap_or_default();
                format!(
                    "clicked {} at ({}, {})",
                    input.button.as_deref().unwrap_or("left"),
                    at[0],
                    at[1]
                )
            },
        ),
    )
}

/// A click, with a curved approach when `motion` is given, remembering
/// where it left the pointer (the start of the session's next motion).
fn click_paced(
    ga: &GuiAssert,
    request: &ClickRequest,
    motion: Option<&ah_domain_types::desktop_cadence::MouseMotionOpts>,
) -> Result<InputReport, GuiAssertError> {
    match motion {
        Some(motion) => substrate_pacing::click_with_motion(ga, request, motion),
        None => {
            let input = ga.click(request)?;
            substrate_pacing::remember_pointer(ga.session(), request.at);
            Ok(input)
        }
    }
}

/// A drag, curved through `motion`'s path when it is given.
fn drag_paced(
    ga: &GuiAssert,
    request: &DragRequest,
    motion: Option<&ah_domain_types::desktop_cadence::MouseMotionOpts>,
) -> Result<InputReport, GuiAssertError> {
    match motion {
        Some(motion) => substrate_pacing::drag_with_motion(ga, request, motion),
        None => {
            let input = ga.drag(request)?;
            substrate_pacing::remember_pointer(ga.session(), request.to);
            Ok(input)
        }
    }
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
        input_outcome(
            outcome,
            |_| {
                let mut fields = native_point(args.x, args.y);
                fields["direction"] = format!("{:?}", args.direction).to_lowercase().into();
                fields["amount"] = args.amount.into();
                fields
            },
            |_| {
                format!(
                    "scrolled {:?} by {} at ({}, {})",
                    args.direction, args.amount, args.x, args.y
                )
            },
        ),
    )
}

/// `ah desktop drag`.
pub(crate) async fn run_drag(ga: &GuiAssert, args: &super::pointer::DragArgs) -> Result<()> {
    let motion = args.motion.as_deref().map(substrate_pacing::parse_motion).transpose()?;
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
            duration_ms: None,
        })
    });
    let outcome = match request {
        Ok(request) => {
            // A curved drag is one `drag --path`, so unlike typing and
            // clicking it is not composed of separate requests; it still
            // follows the CLI transport's best-effort rule, so every motion
            // option behaves alike on every transport.
            let paced = match &motion {
                Some(_) => {
                    substrate_pacing::delivery(&ga, "--motion", false)?
                        == substrate_pacing::Delivery::Composed
                }
                None => false,
            };
            blocking(move || drag_paced(&ga, &request, motion.as_ref().filter(|_| paced))).await
        }
        Err(e) => Err(e),
    };
    report(
        "desktop_drag",
        args.json,
        &session,
        input_outcome(
            outcome,
            |_| {
                serde_json::json!({
                    "from": native_point(from.0, from.1),
                    "to": native_point(to.0, to.1),
                })
            },
            |_| format!("dragged {from:?} -> {to:?}"),
        ),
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
        let data = launch_data(&args.command, &args.args, &launched);
        let summary = match &launched.window {
            Some(window) => format!(
                "launched {} (pid {}) with window \"{}\"",
                launched.app.name,
                launched.app.pid,
                window.title.as_deref().unwrap_or_default()
            ),
            None => format!("launched {} (pid {})", launched.app.name, launched.app.pid),
        };
        (data, summary)
    });
    report("desktop_launch", args.json, &session, outcome)
}

/// The `data` of `ah desktop launch --json` on this substrate: the fields
/// the native verb reports (`launched`, `args`, `pid`, `launch_method`,
/// `app_name`, `app_id`; specs/CLI/desktop.md § "JSON results"), with
/// `launch_method` `guiassert`, and GuiAssert's own `app` and `window`.
/// `app_id` is the window's application id, else the process's.
pub(crate) fn launch_data(
    command: &str,
    args: &[String],
    launched: &ah_desktop_guiassert::contract::AppLaunchData,
) -> serde_json::Value {
    let app_id = launched
        .window
        .as_ref()
        .and_then(|w| w.app_id.clone())
        .or_else(|| launched.app.app_id.clone());
    serde_json::json!({
        "launched": command,
        "args": args,
        "pid": launched.app.pid,
        "launch_method": "guiassert",
        "app_name": launched.app.name,
        "app_id": app_id,
        "app": launched.app,
        "window": launched.window,
    })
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
    print_recording_manifest(&session_id, &recording, args.json)
}

/// Print a finalized recording as Agent Harbor's capture manifest, with the
/// duration GuiAssert measured from the finalized file (C12).
pub(crate) fn print_recording_manifest(
    session_id: &str,
    recording: &ah_desktop_guiassert::contract::Recording,
    json: bool,
) -> Result<()> {
    let dims = [recording.width, recording.height].map(|d| u32::try_from(d).unwrap_or(u32::MAX));
    let mime = if recording.format == "mp4" {
        "video/mp4"
    } else {
        "image/png"
    };
    let measured = recording.duration_ms.unwrap_or_default() as f64 / 1000.0;
    let mut entry = super::capture::build_video_artifact_measured(
        std::path::Path::new(&recording.path),
        mime,
        dims,
        measured,
    )?;
    // GuiAssert counts the finalized file's frames too (C12), so the
    // manifest's frame count is measured, never estimated from a rate.
    entry.frame_count = recording.frames.and_then(|f| u32::try_from(f).ok());
    let manifest =
        super::capture::single_artifact_manifest_for_session(session_id.to_string(), entry);
    super::capture::print_capture_manifest(&manifest, json, "Recording");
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

/// Agent Harbor's stable feature keys (`specs/Computer-Use/Computer-Use.md`
/// § "Capability Discovery") that GuiAssert's features back, each with the
/// GuiAssert features (GuiAssert `Desktop-Substrate.md` §7.5, "Features") it
/// needs: `tree.write` is the element actions and both kinds of input,
/// `screenshot` every capture target `ah desktop screenshot` offers (the
/// display, `--app`'s window, `--region`), `ocr` the engine and the display
/// capture it reads.
const DERIVED_FEATURES: &[(&str, &[&str])] = &[
    ("tree.read", &["tree-read"]),
    (
        "tree.write",
        &["element-actions", "pointer-input", "keyboard-input"],
    ),
    (
        "screenshot",
        &["display-capture", "window-capture", "region-capture"],
    ),
    ("recording", &["recording"]),
    ("ocr", &["ocr", "display-capture"]),
];

/// A GuiAssert feature state as Agent Harbor's. GuiAssert's `supported` (its
/// probe confirmed the feature) and `available` (present, not probed) are both
/// Agent Harbor's `available`: Agent Harbor's schema requires a `reasonCode`
/// on every entry that is not `available` (Computer-Use.md, the
/// `reasonCode` row), and GuiAssert gives none for either.
fn ah_state(state: ah_desktop_guiassert::contract::FeatureState) -> super::doctor::CapabilityState {
    use super::doctor::CapabilityState;
    use ah_desktop_guiassert::contract::FeatureState;
    match state {
        FeatureState::Supported | FeatureState::Available => CapabilityState::Available,
        FeatureState::Degraded => CapabilityState::Degraded,
        FeatureState::Unavailable => CapabilityState::Unavailable,
    }
}

/// How bad a state is, for taking the worst of several.
fn severity(state: &super::doctor::CapabilityState) -> u8 {
    use super::doctor::CapabilityState;
    match state {
        CapabilityState::Supported | CapabilityState::Available => 0,
        CapabilityState::Degraded => 1,
        CapabilityState::Unavailable => 2,
    }
}

/// `ah desktop doctor`'s entries on the GuiAssert substrate (pure, for
/// testing): first Agent Harbor's stable feature keys, each derived from the
/// GuiAssert features it needs ([`DERIVED_FEATURES`]; the worst of their
/// states, with the worst one's reason as `reasonCode`, and a feature
/// GuiAssert did not report counted as `unavailable` / `not-reported`); then
/// the features Agent Harbor implements itself on every substrate
/// (`doctor::agent_harbor_policy_entries`, passed in as `policy`); then
/// GuiAssert's own features, for diagnosis, as `guiassert.<feature>` (two
/// of GuiAssert's names, `recording` and `ocr`, are also Agent Harbor keys
/// with a different derivation, and each key appears once). Every entry
/// that is not `available` carries a `reasonCode`.
pub(crate) fn doctor_entries_with(
    features: &[ah_desktop_guiassert::contract::FeatureReport],
    policy: Vec<super::doctor::CapabilityEntry>,
) -> Vec<super::doctor::CapabilityEntry> {
    use super::doctor::{CapabilityEntry, CapabilityState};

    let mut entries = Vec::new();
    for (key, sources) in DERIVED_FEATURES {
        let mut state = CapabilityState::Available;
        let mut reason = None;
        let mut requires = Vec::new();
        let mut problems = Vec::new();
        for source in *sources {
            let (this, why, detail) = match features.iter().find(|f| f.feature == *source) {
                Some(f) => {
                    requires.push(format!("guiassert:{}@{}", f.feature, f.backend));
                    (
                        ah_state(f.state),
                        f.reason.clone(),
                        f.remedy.clone().or_else(|| f.reason.clone()),
                    )
                }
                None => {
                    requires.push(format!("guiassert:{source}"));
                    (
                        CapabilityState::Unavailable,
                        Some("not-reported".to_string()),
                        Some("GuiAssert does not report this feature".to_string()),
                    )
                }
            };
            if severity(&this) > 0 {
                problems.push(format!("{source}: {}", detail.unwrap_or_default()));
            }
            if severity(&this) > severity(&state) {
                state = this;
                reason = why;
            }
        }
        if state != CapabilityState::Available && reason.is_none() {
            // GuiAssert always names a reason for these; never emit an entry
            // that breaks Agent Harbor's schema if one ever does not.
            reason = Some("unspecified".to_string());
        }
        entries.push(CapabilityEntry {
            feature: (*key).to_string(),
            state,
            requires,
            reason_code: reason,
            details: (!problems.is_empty()).then(|| problems.join("; ")),
        });
    }
    entries.extend(policy);
    for f in features {
        let state = ah_state(f.state);
        let reason_code = match state {
            CapabilityState::Available => None,
            _ => Some(f.reason.clone().unwrap_or_else(|| "unspecified".to_string())),
        };
        entries.push(CapabilityEntry {
            feature: format!("guiassert.{}", f.feature),
            state,
            requires: vec![format!("guiassert:{}", f.backend)],
            reason_code,
            details: f.remedy.clone(),
        });
    }
    entries
}

fn doctor_entries(
    features: &[ah_desktop_guiassert::contract::FeatureReport],
) -> Vec<super::doctor::CapabilityEntry> {
    doctor_entries_with(features, super::doctor::agent_harbor_policy_entries())
}

/// `ah desktop doctor`: `version` and `capabilities --probe`, with Agent
/// Harbor's features derived from `capabilities.features`.
pub(crate) async fn run_doctor(ga: &GuiAssert, args: &super::doctor::DoctorArgs) -> Result<()> {
    use super::doctor::CapabilityReport;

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
        substrate: DesktopSubstrate::Guiassert.as_str(),
        capabilities: doctor_entries(&capabilities.features),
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
                name_contains: name.clone(),
                ignore_case: name.is_some(),
                states: state.iter().cloned().collect(),
                ..ElementQuery::default()
            };
            let role = role.clone();
            let nodes = blocking(move || find_by_ah_role(&bound, query, role.as_deref())).await?;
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
            let text = text.clone();
            if let Some(cadence) = cadence.clone() {
                let delivery = substrate_pacing::delivery(
                    &bound,
                    "desktop_type cadence",
                    substrate_pacing::is_strict(&cadence),
                )?;
                if delivery == substrate_pacing::Delivery::Composed {
                    let paced = blocking(move || {
                        substrate_pacing::type_with_cadence(&bound, &text, &cadence)
                    })
                    .await?;
                    // The length, never the text (spec "Secrets are not echoed").
                    return Ok(serde_json::json!({
                        "ok": true, "action": "type", "length": paced.length, "cadence": paced
                    }));
                }
            }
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
            let button = match button.as_deref().unwrap_or("left") {
                "left" => super::pointer::MouseButton::Left,
                "right" => super::pointer::MouseButton::Right,
                "middle" => super::pointer::MouseButton::Middle,
                "double" => super::pointer::MouseButton::Double,
                other => anyhow::bail!("unknown mouse button `{other}`"),
            };
            let request = click_request(*x, *y, &button, modifiers.as_deref())?;
            let paced = match motion {
                Some(_) => {
                    substrate_pacing::delivery(&bound, "desktop_click motion", false)?
                        == substrate_pacing::Delivery::Composed
                }
                None => false,
            };
            let motion = motion.clone().filter(|_| paced);
            let input = blocking(move || click_paced(&bound, &request, motion.as_ref())).await?;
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
    #[serial_test::parallel(env)]
    fn the_default_is_per_platform_and_guiassert_on_linux() {
        // The platform default: GuiAssert on Linux (GA5a), native elsewhere
        // until GS12 (macOS) and GS14 (Windows).
        let expected = if cfg!(target_os = "linux") {
            DesktopSubstrate::Guiassert
        } else {
            DesktopSubstrate::Native
        };
        assert_eq!(PLATFORM_DEFAULT, expected);
        assert_eq!(resolve(None, None).unwrap(), expected);
        assert_eq!(resolve(None, Some("".into())).unwrap(), expected);
        // The default is only a default: either substrate can be selected
        // over it, by the variable and by the flag.
        for default in [DesktopSubstrate::Native, DesktopSubstrate::Guiassert] {
            assert_eq!(resolve_with_default(None, None, default).unwrap(), default);
            assert_eq!(
                resolve_with_default(None, Some("native".into()), default).unwrap(),
                DesktopSubstrate::Native
            );
            assert_eq!(
                resolve_with_default(None, Some("guiassert".into()), default).unwrap(),
                DesktopSubstrate::Guiassert
            );
            assert_eq!(
                resolve_with_default(
                    Some(DesktopSubstrate::Native),
                    Some("guiassert".into()),
                    default
                )
                .unwrap(),
                DesktopSubstrate::Native
            );
            assert_eq!(
                resolve_with_default(
                    Some(DesktopSubstrate::Guiassert),
                    Some("native".into()),
                    default
                )
                .unwrap(),
                DesktopSubstrate::Guiassert
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn an_unknown_environment_value_is_an_error_not_native() {
        let err = resolve(None, Some("gosti".into())).unwrap_err();
        assert!(err.to_string().contains(SUBSTRATE_ENV), "{err}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn launch_json_carries_the_native_fields() {
        let launched: ah_desktop_guiassert::contract::AppLaunchData =
            serde_json::from_value(serde_json::json!({
                "app": {"pid": 4711, "name": "ledger-app", "bundleId": null, "appId": null,
                        "frontmost": true, "hidden": false, "accessible": true},
                "window": {"id": "w1", "pid": 4711, "app": "ledger-app",
                           "appId": "org.invented.Ledger", "title": "Ledger", "document": null,
                           "bounds": [0, 0, 640, 480], "display": "HEADLESS-1", "layer": 0,
                           "onScreen": true, "focused": true, "minimized": false}
            }))
            .unwrap();
        let args = vec!["--profile=demo".to_string()];
        let data = launch_data("/opt/invented/ledger-app", &args, &launched);
        assert_eq!(data["launched"], "/opt/invented/ledger-app");
        assert_eq!(data["args"], serde_json::json!(["--profile=demo"]));
        assert_eq!(data["pid"], 4711);
        assert_eq!(data["launch_method"], "guiassert");
        assert_eq!(data["app_name"], "ledger-app");
        // The window's application id wins over the (absent) process one.
        assert_eq!(data["app_id"], "org.invented.Ledger");
        assert_eq!(data["app"]["pid"], 4711);
        assert_eq!(data["window"]["id"], "w1");

        let windowless = ah_desktop_guiassert::contract::AppLaunchData {
            window: None,
            ..launched
        };
        let data = launch_data("ledger-app", &[], &windowless);
        assert_eq!(data["app_id"], serde_json::Value::Null);
        assert_eq!(data["window"], serde_json::Value::Null);
        assert_eq!(data["args"], serde_json::json!([]));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn native_fields_sit_beside_the_guiassert_report() {
        let data = with_native_fields(
            serde_json::json!({"x": 1.0, "y": 2.0}),
            "input",
            serde_json::json!({"kind": "click"}),
        );
        assert_eq!(
            data,
            serde_json::json!({"x": 1.0, "y": 2.0, "input": {"kind": "click"}})
        );
        // Non-object fields degrade to the report alone, never a panic.
        assert_eq!(
            with_native_fields(serde_json::Value::Null, "element", 1.into()),
            serde_json::json!({"element": 1})
        );
    }

    #[test]
    #[serial_test::parallel(env)]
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

    fn feature(
        name: &str,
        state: ah_desktop_guiassert::contract::FeatureState,
        reason: Option<&str>,
    ) -> ah_desktop_guiassert::contract::FeatureReport {
        ah_desktop_guiassert::contract::FeatureReport {
            feature: name.to_string(),
            backend: "linux-test".to_string(),
            state,
            reason: reason.map(str::to_string),
            remedy: reason.map(|r| format!("fix {r}")),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn doctor_reports_agent_harbors_feature_keys_derived_from_guiassert() {
        use super::super::doctor::{CapabilityEntry, CapabilityState};
        use ah_desktop_guiassert::contract::FeatureState as G;
        // A sway-like report: window capture degraded (window-crop),
        // recording unavailable, `region-capture` not reported at all.
        let features = vec![
            feature("tree-read", G::Supported, None),
            feature("element-actions", G::Supported, None),
            feature("pointer-input", G::Available, None),
            feature("keyboard-input", G::Supported, None),
            feature("display-capture", G::Supported, None),
            feature("window-capture", G::Degraded, Some("window-crop")),
            feature("recording", G::Unavailable, Some("missing-tool")),
            feature("ocr", G::Supported, None),
        ];
        let policy = vec![CapabilityEntry {
            feature: "remote_view".to_string(),
            state: CapabilityState::Unavailable,
            requires: vec!["rustdesk".to_string()],
            reason_code: Some("missing_dependency".to_string()),
            details: None,
        }];
        let entries = doctor_entries_with(&features, policy);
        let get = |name: &str| {
            let found: Vec<_> = entries.iter().filter(|e| e.feature == name).collect();
            assert_eq!(found.len(), 1, "{name} exactly once: {entries:?}");
            found[0]
        };
        // `supported` is Agent Harbor's `available`, with no reasonCode.
        assert_eq!(get("tree.read").state, CapabilityState::Available);
        assert_eq!(get("tree.read").reason_code, None);
        assert_eq!(
            get("tree.read").requires,
            vec!["guiassert:tree-read@linux-test"]
        );
        assert_eq!(get("tree.write").state, CapabilityState::Available);
        assert_eq!(get("ocr").state, CapabilityState::Available);
        // The worst source wins, with its reason.
        let shot = get("screenshot");
        assert_eq!(shot.state, CapabilityState::Unavailable);
        assert_eq!(shot.reason_code.as_deref(), Some("not-reported"));
        assert!(shot.details.as_deref().unwrap().contains("window-capture: fix window-crop"));
        let rec = get("recording");
        assert_eq!(rec.state, CapabilityState::Unavailable);
        assert_eq!(rec.reason_code.as_deref(), Some("missing-tool"));
        // Agent Harbor's own features come from its own probes.
        assert_eq!(get("remote_view").requires, vec!["rustdesk"]);
        // GuiAssert's own names stay, for diagnosis.
        assert_eq!(
            get("guiassert.window-capture").state,
            CapabilityState::Degraded
        );
        assert_eq!(
            get("guiassert.window-capture").reason_code.as_deref(),
            Some("window-crop")
        );
        assert_eq!(get("guiassert.ocr").requires, vec!["guiassert:linux-test"]);
        // GuiAssert's `supported` is never passed on as Agent Harbor's, whose
        // schema would then want a reasonCode for it.
        assert_eq!(get("guiassert.tree-read").state, CapabilityState::Available);
        assert_eq!(get("guiassert.tree-read").reason_code, None);
        // Agent Harbor's schema rule holds for every entry.
        for e in &entries {
            assert_ne!(e.state, CapabilityState::Supported, "{e:?}");
            assert_eq!(
                e.state == CapabilityState::Available,
                e.reason_code.is_none(),
                "reasonCode exactly when not available: {e:?}"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_degraded_source_degrades_the_derived_feature() {
        use super::super::doctor::CapabilityState;
        use ah_desktop_guiassert::contract::FeatureState as G;
        let features = vec![
            feature("display-capture", G::Supported, None),
            feature("window-capture", G::Degraded, Some("window-crop")),
            feature("region-capture", G::Supported, None),
        ];
        let entries = doctor_entries_with(&features, Vec::new());
        let shot = entries.iter().find(|e| e.feature == "screenshot").unwrap();
        assert_eq!(shot.state, CapabilityState::Degraded);
        assert_eq!(shot.reason_code.as_deref(), Some("window-crop"));
    }

    /// The real, Nix-pinned `guiassert-fixture` (GuiAssert's sanctioned
    /// fixture backend, spec §9.2; the binding's contract tests use it the
    /// same way), or `None` with a recorded skip; under
    /// `AH_REQUIRE_GUIASSERT_FIXTURE=1` its absence fails.
    fn fixture_binding(test: &str) -> Option<(GuiAssert, tempfile::TempDir)> {
        let fixture = std::env::var_os("AH_GUIASSERT_FIXTURE_BIN")
            .map(PathBuf::from)
            .or_else(|| which::which("guiassert-fixture").ok());
        let Some(fixture) = fixture.filter(|p| p.is_file()) else {
            let reason = "GuiAssert `guiassert-fixture` not found (enter the Nix dev shell)";
            if std::env::var("AH_REQUIRE_GUIASSERT_FIXTURE").as_deref() == Ok("1") {
                panic!("AH_REQUIRE_GUIASSERT_FIXTURE=1 but {reason}");
            }
            ci_skip_tracker::record_skipped_test(test, reason);
            return None;
        };
        let state = tempfile::tempdir().expect("tempdir");
        let mut config = ah_desktop_guiassert::GuiAssertConfig::new(fixture, TransportKind::Cli);
        config.state_dir = Some(state.path().to_path_buf());
        config.timeout_ms = Some(20_000);
        let config = config.with_child_env("GUIASSERT_BACKEND", "fixture");
        Some((GuiAssert::new(config), state))
    }

    /// `desktop_find_elements` takes Agent Harbor's role names and answers in
    /// them, against GuiAssert's built-in fixture form (a `Name` text field,
    /// a protected `Password` field, a `Submit` button).
    #[test]
    #[serial_test::parallel(env)]
    fn mcp_find_matches_agent_harbors_role_names() {
        let Some((ga, _state)) = fixture_binding("mcp_find_matches_agent_harbors_role_names")
        else {
            return;
        };
        let names = |role: &str| -> Vec<(String, String)> {
            let mut found = find_by_ah_role(&ga, ElementQuery::default(), Some(role))
                .expect("find")
                .into_iter()
                .map(|n| (n.role, n.name))
                .collect::<Vec<_>>();
            found.sort();
            found
        };
        assert_eq!(
            names("push button"),
            vec![("push button".to_string(), "Submit".to_string())]
        );
        // `text` is the plain field only; the protected one is `password text`.
        assert_eq!(
            names("text"),
            vec![("text".to_string(), "Name".to_string())]
        );
        assert_eq!(
            names("password text"),
            vec![("password text".to_string(), "Password".to_string())]
        );
        assert_eq!(
            names("check box"),
            vec![("check box".to_string(), "Subscribe".to_string())]
        );
        // Negative controls: GuiAssert's own spellings are not Agent
        // Harbor's role names, so they match nothing (as `find --role` over
        // the mapped tree), and neither does an invented one.
        assert!(names("button").is_empty());
        assert!(names("text-field").is_empty());
        assert!(names("teleporter").is_empty());
        // No role: everything, translated.
        let all = find_by_ah_role(&ga, ElementQuery::default(), None).expect("find all");
        assert!(all.iter().any(|n| n.role == "frame" && n.name == "Fixture Form"));
    }
}
