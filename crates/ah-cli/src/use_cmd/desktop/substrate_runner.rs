// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `capture-pass` and `run-script` on the GuiAssert desktop substrate
//! (GuiAssert Desktop Substrate, GA5a step 2).
//!
//! Spec: `specs/Computer-Use/GuiAssert-Substrate.md`, the `capture-pass` row
//! of § "Verb mapping" and § "Transports". Both are Agent Harbor policy built
//! on routed primitives, and both use the serve transport by default (one
//! daemon for the whole pass or script, requests ordered per session):
//!
//! * **capture-pass**: the plan, the settling rule, screen identity, frame
//!   validation and the manifest stay in [`super::capture::run_capture_pass`];
//!   [`GuiAssertCaptureDriver`] gives it GuiAssert's primitives: the session
//!   state and capture features (preflight), `key` / `type` / `click` /
//!   `element-action` (the steps), `windows` (the probe: the focused window's
//!   title and bounds) and `screenshot` (the capture).
//! * **run-script**: the script runner stays Agent Harbor's (Node.js, the
//!   `desktop` API, the artifact manifest); the script's `desktop` calls go
//!   over a private Unix socket to this process, which runs each through the
//!   same routed MCP tool executor ([`super::substrate::execute_mcp`]) the
//!   desktop MCP server uses, so a script cannot reach a desktop mechanism the
//!   MCP surface does not route, and every primitive is a GuiAssert verb.

#![allow(clippy::disallowed_methods)] // CLI commands intentionally print to stdout
#![cfg_attr(not(unix), allow(unused_imports, dead_code))] // the run-script bridge is Unix-only

use std::path::{Path, PathBuf};

use ah_desktop_guiassert::contract::SessionState;
use ah_desktop_guiassert::mapping;
use ah_desktop_guiassert::requests::{CaptureTarget, WindowsQuery};
use ah_desktop_guiassert::{GuiAssert, GuiAssertError, HOST_SESSION};
use anyhow::{Context, Result};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

use super::capture::{CaptureDriver, CaptureStep, CaptureUnavailable, ScreenProbe, ScreenRect};
use super::substrate::{in_session, perform_action_blocking};

// ---------------------------------------------------------------------------
// capture-pass
// ---------------------------------------------------------------------------

/// The [`CaptureDriver`] of a capture pass on the GuiAssert substrate: every
/// call is one GuiAssert verb in the bound session.
pub(crate) struct GuiAssertCaptureDriver {
    ga: GuiAssert,
}

impl GuiAssertCaptureDriver {
    /// Drive the session `session` resolves to (see
    /// [`super::substrate::target_session`]). Like the native pass, it never
    /// creates a session: a new session has no application in it.
    pub(crate) fn open(ga: &GuiAssert, session: Option<&str>) -> Self {
        Self {
            ga: in_session(ga, session),
        }
    }
}

/// The GuiAssert features a capture pass needs: the display for a
/// full-screen pass and the region a window is cropped from.
const CAPTURE_FEATURES: &[&str] = &["display-capture", "region-capture"];

impl CaptureDriver for GuiAssertCaptureDriver {
    fn preflight(&mut self) -> Result<(), CaptureUnavailable> {
        let session = self.ga.session().to_string();
        if session != HOST_SESSION {
            match self.ga.session_info(&session) {
                Ok(info) if info.state == SessionState::Running => {}
                Ok(info) => {
                    return Err(CaptureUnavailable::DisplayGone {
                        display: format!(
                            "GuiAssert session {session} ({:?}{})",
                            info.state,
                            info.state_reason
                                .as_deref()
                                .map(|r| format!(": {r}"))
                                .unwrap_or_default()
                        ),
                    });
                }
                Err(GuiAssertError::NotFound { .. }) => {
                    return Err(CaptureUnavailable::DisplayGone {
                        display: format!("GuiAssert session {session}"),
                    });
                }
                Err(error) => {
                    return Err(CaptureUnavailable::NoDisplay {
                        detail: error.to_string(),
                    });
                }
            }
        }
        let capabilities =
            self.ga.capabilities(false).map_err(|error| CaptureUnavailable::NoDisplay {
                detail: error.to_string(),
            })?;
        for needed in CAPTURE_FEATURES {
            let report = capabilities.features.iter().find(|f| f.feature == *needed);
            let unavailable = report.is_none_or(|f| {
                f.state == ah_desktop_guiassert::contract::FeatureState::Unavailable
            });
            if unavailable {
                return Err(CaptureUnavailable::NoDisplay {
                    detail: format!(
                        "GuiAssert reports `{needed}` unavailable in session {session}{}",
                        report
                            .and_then(|f| f.remedy.clone().or_else(|| f.reason.clone()))
                            .map(|why| format!(": {why}"))
                            .unwrap_or_default()
                    ),
                });
            }
        }
        Ok(())
    }

    fn perform(&mut self, step: &CaptureStep) -> Result<()> {
        match step {
            CaptureStep::Key(combo) => {
                self.ga.key(&mapping::key_combo(combo))?;
            }
            // On standard input, never in argv (spec "Secrets are not
            // echoed").
            CaptureStep::Type(text) => {
                self.ga.type_text(text, None)?;
            }
            CaptureStep::Click { x, y } => {
                let request = super::substrate::click_request(
                    *x,
                    *y,
                    &super::pointer::MouseButton::Left,
                    None,
                )?;
                self.ga.click(&request)?;
                super::substrate_pacing::remember_pointer(self.ga.session(), request.at);
            }
            CaptureStep::Action {
                path,
                action,
                value,
            } => {
                perform_action_blocking(&self.ga, path, action, value.as_deref())?;
            }
            // `run_capture_pass` sleeps for waits itself.
            CaptureStep::Wait(_) => {}
        }
        Ok(())
    }

    fn probe(&mut self) -> Result<ScreenProbe> {
        let windows = self.ga.windows(&WindowsQuery::default())?.windows;
        Ok(windows
            .into_iter()
            .find(|window| window.focused)
            .map(|window| {
                let [x, y, width, height] = window.bounds;
                ScreenProbe {
                    title: window.title.filter(|title| !title.trim().is_empty()),
                    rect: (width >= 1 && height >= 1).then_some(ScreenRect {
                        x,
                        y,
                        width,
                        height,
                    }),
                }
            })
            .unwrap_or_default())
    }

    fn capture(&mut self, output: &Path, region: Option<ScreenRect>) -> Result<()> {
        let output = super::substrate::absolute(output.to_path_buf())?;
        let target = match region {
            Some(rect) => match clip_to_desktop(&self.ga, rect)? {
                Some(clipped) => CaptureTarget::Region(clipped),
                None => CaptureTarget::PrimaryDisplay,
            },
            None => CaptureTarget::PrimaryDisplay,
        };
        self.ga.screenshot(&output.display().to_string(), &target)?;
        Ok(())
    }

    fn session_id(&self) -> Option<String> {
        Some(self.ga.session().to_string())
    }
}

/// `rect` cut to the session's displays (a window can hang off a screen
/// edge, and GuiAssert captures only what is on the desktop), or `None` when
/// nothing of it is on the desktop.
fn clip_to_desktop(ga: &GuiAssert, rect: ScreenRect) -> Result<Option<[i64; 4]>> {
    let displays = ga.displays()?;
    let (x0, y0) = (rect.x, rect.y);
    let (x1, y1) = (rect.x + rect.width, rect.y + rect.height);
    // The largest piece of the window on any one display.
    let best = displays
        .iter()
        .filter_map(|display| {
            let [dx, dy, dw, dh] = display.bounds;
            let left = x0.max(dx);
            let top = y0.max(dy);
            let right = x1.min(dx + dw);
            let bottom = y1.min(dy + dh);
            (right > left && bottom > top).then_some([left, top, right - left, bottom - top])
        })
        .max_by_key(|r| r[2] * r[3]);
    Ok(best)
}

/// `ah desktop capture-pass` on the GuiAssert substrate.
pub(crate) async fn run_capture_pass(
    ga: &GuiAssert,
    args: &super::capture::CapturePassArgs,
) -> Result<()> {
    let plan = super::capture::CapturePlan::load(&args.plan)?;
    let content_dir = std::path::absolute(&args.content_dir)
        .with_context(|| format!("resolve content directory {}", args.content_dir.display()))?;
    let options = super::capture::CapturePassOptions {
        full_screen: args.full_screen,
    };
    let mut driver = GuiAssertCaptureDriver::open(ga, args.session.as_deref());
    // The pass sleeps between probes and calls the blocking binding; it runs
    // off the async executor so it blocks nothing else.
    let result = tokio::task::spawn_blocking(move || {
        super::capture::run_capture_pass(&plan, &content_dir, &mut driver, &options)
    })
    .await
    .context("the capture pass task panicked")?;
    super::capture::report_capture_pass(result, args)
}

// ---------------------------------------------------------------------------
// run-script
// ---------------------------------------------------------------------------

/// The longest request line a script may send over the bridge (a typed text
/// is at most GuiAssert's 1 MiB `type --stdin` input).
const MAX_BRIDGE_LINE: usize = 2 * 1024 * 1024;

/// `ah desktop run-script` on the GuiAssert substrate. The script reaches
/// this process over a Unix socket, so it is Unix-only for now.
#[cfg(not(unix))]
pub(crate) async fn run_script(
    _ga: &GuiAssert,
    _args: &super::script_runner::RunScriptArgs,
) -> Result<()> {
    anyhow::bail!(
        "run-script on the GuiAssert desktop substrate needs a Unix socket bridge and is not \
         available on this platform yet"
    )
}

/// `ah desktop run-script` on the GuiAssert substrate.
#[cfg(unix)]
pub(crate) async fn run_script(
    ga: &GuiAssert,
    args: &super::script_runner::RunScriptArgs,
) -> Result<()> {
    use super::script_runner::{
        assemble_with_wrapper, detect_lang, execute_and_report, read_script, script_runtime,
    };
    // `--new` was refused up front (`substrate::prepare`).
    let bound = in_session(ga, args.session.as_deref());
    let user_code = read_script(args.script_path.as_deref())?;
    if user_code.trim().is_empty() {
        anyhow::bail!("empty script provided");
    }
    let lang = detect_lang(args.script_path.as_deref());
    let (program, script_content, script_ext) = script_runtime(lang, &user_code)?;
    let output_dir = super::substrate::absolute(PathBuf::from(&args.output_dir))?;
    std::fs::create_dir_all(&output_dir).with_context(|| {
        format!(
            "failed to create artifact output directory: {}",
            output_dir.display()
        )
    })?;

    // The bridge socket lives in a private (0700) directory, so only this
    // user can connect to it (and each connection's peer is checked too,
    // `peer_is_this_user`); it is removed with the directory.
    let bridge_dir = tempfile::Builder::new()
        .prefix("ah-desktop-script-")
        .tempdir()
        .context("create the script bridge directory")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(bridge_dir.path(), std::fs::Permissions::from_mode(0o700))
            .context("restrict the script bridge directory")?;
    }
    let socket = bridge_dir.path().join("desktop.sock");
    let listener = tokio::net::UnixListener::bind(&socket)
        .with_context(|| format!("listen on {}", socket.display()))?;
    let server = tokio::spawn(serve_bridge(listener, bound.clone(), output_dir.clone()));

    let wrapper = guiassert_desktop_wrapper(&socket, &output_dir);
    let full_script = assemble_with_wrapper(&wrapper, &script_content);
    let session_id = bound.session().to_string();
    let outcome = execute_and_report(
        &program,
        script_ext,
        &full_script,
        &output_dir,
        &session_id,
        args.json,
    )
    .await;
    // The bridge ends with the script: no later process can reach it, and
    // its socket goes with its private directory.
    server.abort();
    drop(bridge_dir);
    let exit_code = outcome?;
    if exit_code != 0 {
        std::process::exit(exit_code);
    }
    Ok(())
}

/// Whether a bridge connection comes from this user. The private directory
/// already keeps other users out; the peer check is the second, independent
/// guard (`SO_PEERCRED`, see unix(7)), so a socket that ends up reachable
/// (a directory whose mode was changed) still answers only this user.
#[cfg(unix)]
fn peer_is_this_user(stream: &tokio::net::UnixStream) -> bool {
    stream
        .peer_cred()
        .is_ok_and(|cred| cred.uid() == nix::unistd::geteuid().as_raw())
}

/// Accept the script's connections and answer each request line.
#[cfg(unix)]
async fn serve_bridge(listener: tokio::net::UnixListener, ga: GuiAssert, output_dir: PathBuf) {
    while let Ok((stream, _)) = listener.accept().await {
        if !peer_is_this_user(&stream) {
            continue;
        }
        let ga = ga.clone();
        let output_dir = output_dir.clone();
        tokio::spawn(async move {
            let _ = serve_connection(stream, &ga, &output_dir).await;
        });
    }
}

/// One connection: NDJSON requests `{"id", "op", "args"}`, one reply line
/// `{"id", "ok", "result" | "error"}` each, in order.
#[cfg(unix)]
async fn serve_connection(
    stream: tokio::net::UnixStream,
    ga: &GuiAssert,
    output_dir: &Path,
) -> Result<()> {
    let (read, mut write) = stream.into_split();
    let mut reader = BufReader::new(read);
    loop {
        let mut line = String::new();
        let read = (&mut reader).take(MAX_BRIDGE_LINE as u64 + 1).read_line(&mut line).await?;
        if read == 0 {
            return Ok(());
        }
        if line.len() > MAX_BRIDGE_LINE {
            let reply = serde_json::json!({
                "id": null, "ok": false,
                "error": format!("request line longer than {MAX_BRIDGE_LINE} bytes"),
            });
            write.write_all(format!("{reply}\n").as_bytes()).await?;
            return Ok(());
        }
        let reply = match serde_json::from_str::<serde_json::Value>(line.trim()) {
            Ok(request) => {
                let id = request.get("id").cloned().unwrap_or(serde_json::Value::Null);
                let op = request.get("op").and_then(|v| v.as_str()).unwrap_or_default();
                let empty = serde_json::json!({});
                let args = request.get("args").unwrap_or(&empty);
                match bridge_call(ga, output_dir, op, args).await {
                    Ok(result) => serde_json::json!({ "id": id, "ok": true, "result": result }),
                    Err(error) => {
                        serde_json::json!({ "id": id, "ok": false, "error": format!("{error:#}") })
                    }
                }
            }
            Err(error) => serde_json::json!({
                "id": null, "ok": false, "error": format!("malformed request: {error}"),
            }),
        };
        write.write_all(format!("{reply}\n").as_bytes()).await?;
    }
}

/// One `desktop` API call of the script: `screenshot` into the artifact
/// directory, or an MCP desktop tool through the routed executor.
#[cfg(unix)]
async fn bridge_call(
    ga: &GuiAssert,
    output_dir: &Path,
    op: &str,
    args: &serde_json::Value,
) -> Result<serde_json::Value> {
    if op == "screenshot" {
        let name = match args.get("filename").and_then(|v| v.as_str()) {
            Some(name) => artifact_file_name(name)?,
            None => format!("screenshot-{}.png", chrono::Utc::now().timestamp_millis()),
        };
        let out = output_dir.join(name).display().to_string();
        let shooter = ga.clone();
        let image = super::substrate::blocking(move || {
            shooter.screenshot(&out, &CaptureTarget::PrimaryDisplay)
        })
        .await?;
        return Ok(serde_json::json!({ "success": true, "path": image.path }));
    }
    let request = super::mcp_tools::mcp_input_to_tool_request(op, args)
        .map_err(|e| anyhow::anyhow!("desktop.{op}: {e}"))?;
    super::substrate::execute_mcp(ga, &request, Some(ga.session())).await
}

/// A screenshot name the script chose, as a plain file name inside the
/// artifact directory: no directory parts, no hidden or parent names.
fn artifact_file_name(name: &str) -> Result<String> {
    let plain = !name.is_empty()
        && !name.starts_with('.')
        && !name.contains(['/', '\\', '\0'])
        && Path::new(name).file_name().is_some_and(|f| f == name);
    if !plain {
        anyhow::bail!(
            "screenshot file name `{name}` must be a plain file name inside the artifact directory"
        );
    }
    Ok(name.to_string())
}

/// The `desktop` API injected into a script on the GuiAssert substrate. It
/// keeps the native API's names and return shapes; element paths are
/// GuiAssert's (as `ah desktop find` reports them) rather than XPath, and
/// `findElements` takes Agent Harbor's `role` / `name` / `state` / `app`
/// filters.
fn guiassert_desktop_wrapper(socket: &Path, output_dir: &Path) -> String {
    let socket = serde_json::to_string(&socket.display().to_string()).unwrap_or_default();
    let output_dir = serde_json::to_string(&output_dir.display().to_string()).unwrap_or_default();
    format!(
        r#"
// --- ah desktop API (GuiAssert substrate; injected) ---
const __AH_SOCKET = {socket};
const __AH_OUTPUT_DIR = {output_dir};

const fs = require('fs');
const net = require('net');
const path = require('path');

fs.mkdirSync(__AH_OUTPUT_DIR, {{ recursive: true }});

let __ah_conn = null;
let __ah_next_id = 1;
let __ah_buffer = '';
const __ah_pending = new Map();

function __ah_fail_all(err) {{
  for (const [, p] of __ah_pending) p.reject(err);
  __ah_pending.clear();
}}

function __ah_connect() {{
  if (__ah_conn) return __ah_conn;
  __ah_conn = new Promise((resolve, reject) => {{
    const sock = net.createConnection(__AH_SOCKET);
    sock.setEncoding('utf8');
    sock.on('connect', () => resolve(sock));
    sock.on('error', (err) => {{ reject(err); __ah_fail_all(err); }});
    sock.on('close', () => __ah_fail_all(new Error('the ah desktop bridge closed')));
    sock.on('data', (chunk) => {{
      __ah_buffer += chunk;
      let nl;
      while ((nl = __ah_buffer.indexOf('\n')) >= 0) {{
        const line = __ah_buffer.slice(0, nl);
        __ah_buffer = __ah_buffer.slice(nl + 1);
        let msg;
        try {{ msg = JSON.parse(line); }} catch (_) {{ continue; }}
        const p = __ah_pending.get(msg.id);
        if (!p) continue;
        __ah_pending.delete(msg.id);
        if (msg.ok) p.resolve(msg.result); else p.reject(new Error(msg.error));
      }}
    }});
  }});
  return __ah_conn;
}}

async function __ah_call(op, args) {{
  const sock = await __ah_connect();
  const id = __ah_next_id++;
  return new Promise((resolve, reject) => {{
    __ah_pending.set(id, {{ resolve, reject }});
    sock.write(JSON.stringify({{ id, op, args: args || {{}} }}) + '\n');
  }});
}}

async function __ah_cleanup_session() {{
  if (__ah_conn) {{
    try {{ (await __ah_conn).end(); }} catch (_) {{}}
    __ah_conn = null;
  }}
}}

function __ah_button(button) {{
  if (button === undefined || button === null) return undefined;
  if (typeof button === 'number') return ['left', 'middle', 'right'][button] || 'left';
  return String(button);
}}

const desktop = {{
  getTree: (opts) => __ah_call('desktop_get_tree', {{
    app: opts && opts.app, max_depth: opts && opts.maxDepth,
  }}),
  findElements: async (filter) => {{
    if (filter && filter.xpath) {{
      throw new Error('findElements: XPath is not supported on the GuiAssert desktop substrate; use role, name, state and app');
    }}
    return __ah_call('desktop_find_elements', {{
      role: filter && filter.role, name: filter && filter.name,
      state: filter && filter.state, app: filter && filter.app,
    }});
  }},
  getElement: (elementPath) => __ah_call('desktop_get_element', {{ path: elementPath }}),
  getText: (elementPath) => __ah_call('desktop_get_text', {{ path: elementPath }}),
  doAction: async (elementPath, action, opts) => {{
    await __ah_call('desktop_do_action', {{ path: elementPath, action, value: opts && opts.value }});
    return {{ success: true, action }};
  }},
  focus: async (elementPath) => {{
    await __ah_call('desktop_focus', {{ path: elementPath }});
    return {{ success: true }};
  }},
  type: async (text, opts) => {{
    const r = await __ah_call('desktop_type', {{ text, cadence: opts && opts.cadence }});
    return {{ success: true, typed: r.length }};
  }},
  key: async (combo) => {{
    await __ah_call('desktop_key', {{ key: combo }});
    return {{ success: true, combo }};
  }},
  click: async (x, y, opts) => {{
    await __ah_call('desktop_click', {{
      x, y, button: __ah_button(opts && opts.button),
      modifiers: opts && opts.modifiers, motion: opts && opts.motion,
    }});
    return {{ success: true, x, y }};
  }},
  screenshot: async (filename) => {{
    const r = await __ah_call('screenshot', {{ filename }});
    return {{ success: true, path: r.path }};
  }},
  sleep: (ms) => new Promise((resolve) => setTimeout(resolve, ms)),
}};

// --- end wrapper ---
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn script_screenshots_stay_inside_the_artifact_directory() {
        assert_eq!(artifact_file_name("shot.png").unwrap(), "shot.png");
        for bad in [
            "",
            ".hidden.png",
            "../escape.png",
            "a/b.png",
            "/abs.png",
            "..",
            "nul\0.png",
        ] {
            assert!(artifact_file_name(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_wrapper_quotes_its_paths_as_json() {
        let wrapper = guiassert_desktop_wrapper(
            Path::new("/tmp/ah-desktop-script-x/desktop.sock"),
            Path::new("/tmp/out \"dir\""),
        );
        assert!(
            wrapper.contains(r#"const __AH_SOCKET = "/tmp/ah-desktop-script-x/desktop.sock";"#)
        );
        assert!(wrapper.contains(r#"const __AH_OUTPUT_DIR = "/tmp/out \"dir\"";"#));
        assert!(wrapper.contains("async function __ah_cleanup_session()"));
    }
}
