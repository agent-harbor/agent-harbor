// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah desktop run-script` — execute TypeScript/JavaScript desktop automation
//! scripts with a `desktop` API that talks to Appium.

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout/stderr

use ah_process_output::ReliableWaitWithOutput;
use std::path::{Path, PathBuf};

use ah_domain_types::desktop_artifacts::{ArtifactEntry, ArtifactManifest, ArtifactType};
use anyhow::{Context, Result};
use clap::Args;

// ---------------------------------------------------------------------------
// CLI args
// ---------------------------------------------------------------------------

#[derive(Args, Clone, Debug)]
pub struct RunScriptArgs {
    /// Path to script file (or read from stdin if omitted)
    pub script_path: Option<String>,

    /// Output directory for artifacts (screenshots, etc.)
    #[arg(long, default_value = "/tmp/ah-desktop-artifacts")]
    pub output_dir: String,

    /// Appium endpoint
    #[arg(long, default_value = "http://127.0.0.1:4723")]
    pub endpoint: String,

    /// Existing desktop session ID or friendly name
    #[arg(long)]
    pub session: Option<String>,

    /// Create a fresh desktop lifecycle session before running the command
    #[arg(long = "new")]
    pub new_session: bool,

    /// Output results as JSON
    #[arg(long)]
    pub json: bool,
}

// ---------------------------------------------------------------------------
// Script result
// ---------------------------------------------------------------------------

/// Result of a script execution, including stdout output and artifact manifest.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ScriptResult {
    /// Whether the script exited successfully (exit code 0)
    pub success: bool,
    /// Script stdout captured as the return value
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<serde_json::Value>,
    /// Script stderr (if any)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stderr: Option<String>,
    /// Exit code of the Node.js process
    pub exit_code: i32,
    /// Artifact manifest for files written to the output directory
    pub artifacts: ArtifactManifest,
}

// ---------------------------------------------------------------------------
// Script language detection
// ---------------------------------------------------------------------------

/// Detected script language.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScriptLang {
    JavaScript,
    TypeScript,
}

/// Detect the script language from the file extension.
/// Defaults to JavaScript for stdin or unknown extensions.
pub(crate) fn detect_lang(path: Option<&str>) -> ScriptLang {
    match path {
        Some(p) if p.ends_with(".ts") || p.ends_with(".mts") => ScriptLang::TypeScript,
        _ => ScriptLang::JavaScript,
    }
}

// ---------------------------------------------------------------------------
// Desktop API wrapper (injected into the script)
// ---------------------------------------------------------------------------

/// Generate the JavaScript wrapper that provides the `desktop` API object.
///
/// The wrapper exposes async functions that make HTTP calls to the Appium
/// endpoint. The script's last expression (or explicit `JSON.stringify` to
/// stdout) becomes the return value.
fn generate_desktop_wrapper(endpoint: &str, output_dir: &str) -> String {
    format!(
        r#"
// --- ah desktop API wrapper (injected) ---
const __AH_ENDPOINT = {endpoint};
const __AH_OUTPUT_DIR = {output_dir};

const {{ execSync }} = require('child_process');
const fs = require('fs');
const path = require('path');

// Ensure output directory exists
fs.mkdirSync(__AH_OUTPUT_DIR, {{ recursive: true }});

// Lightweight HTTP helper using Node built-ins
async function __ah_fetch(urlPath, method = 'GET', body = undefined) {{
  const url = new URL(urlPath, __AH_ENDPOINT);
  const http = url.protocol === 'https:' ? require('https') : require('http');
  const payload = body !== undefined
    ? (typeof body === 'string' ? body : JSON.stringify(body))
    : undefined;
  const headers = {{ 'Content-Type': 'application/json' }};
  if (payload !== undefined) {{
    headers['Content-Length'] = Buffer.byteLength(payload);
  }}

  return new Promise((resolve, reject) => {{
    const opts = {{
      hostname: url.hostname,
      port: url.port,
      path: url.pathname + url.search,
      method,
      headers,
    }};
    const req = http.request(opts, (res) => {{
      let data = '';
      res.on('data', (chunk) => {{ data += chunk; }});
      res.on('end', () => {{
        try {{
          resolve({{ status: res.statusCode, body: JSON.parse(data) }});
        }} catch (_) {{
          resolve({{ status: res.statusCode, body: data }});
        }}
      }});
    }});
    req.on('error', reject);
    if (payload !== undefined) {{
      req.write(payload);
    }}
    req.end();
  }});
}}

function __ah_webdriver_message(resp) {{
  const status = resp && typeof resp.status === 'number' ? resp.status : 0;
  const body = resp && resp.body;
  const value = body && typeof body === 'object' ? body.value : undefined;
  if (value && typeof value === 'object' && value.error) {{
    return `${{value.error}}${{value.message ? `: ${{value.message}}` : ''}}`;
  }}
  if (status < 200 || status >= 300) {{
    const rendered = typeof body === 'string' ? body : JSON.stringify(body);
    return `HTTP ${{status}}${{rendered ? `: ${{rendered}}` : ''}}`;
  }}
  return null;
}}

function __ah_require_ok(resp, context) {{
  const status = resp && typeof resp.status === 'number' ? resp.status : 0;
  const body = resp && resp.body;
  const value = body && typeof body === 'object' ? body.value : undefined;
  const failed = status < 200 || status >= 300 ||
    (value && typeof value === 'object' && value.error);
  if (failed) {{
    throw new Error(`${{context}} failed: ${{__ah_webdriver_message(resp) || 'unexpected WebDriver response'}}`);
  }}
  return resp;
}}

function __ah_value(resp, context) {{
  return __ah_require_ok(resp, context).body.value;
}}

// Session management
let __ah_session_id = null;
let __ah_session_app = null;

async function __ah_create_session(target) {{
  const caps = {{
    capabilities: {{
      alwaysMatch: {{
        platformName: 'linux',
        'appium:automationName': 'linux',
        'appium:app': target,
      }},
    }},
  }};
  const resp = await __ah_fetch('/session', 'POST', caps);
  const value = __ah_value(resp, 'create desktop session') || {{}};
  const sessionId = value.sessionId || resp.body.sessionId;
  if (!sessionId) {{
    throw new Error('create desktop session failed: missing sessionId');
  }}
  return sessionId;
}}

function __ah_xpath_literal(value) {{
  if (!value.includes("'")) return `'${{value}}'`;
  if (!value.includes('"')) return `"${{value}}"`;
  const parts = value.split("'");
  const literals = [];
  for (let i = 0; i < parts.length; i++) {{
    if (parts[i]) literals.push(`'${{parts[i]}}'`);
    if (i + 1 < parts.length) literals.push(`"'"`);
  }}
  return `concat(${{literals.join(',')}})`;
}}

async function __ah_resolve_running_app(app) {{
  const rootSession = await __ah_create_session('Root');
  try {{
    const lower = app.toLowerCase();
    const translatedName = "translate(@name, 'ABCDEFGHIJKLMNOPQRSTUVWXYZ', 'abcdefghijklmnopqrstuvwxyz')";
    const literal = __ah_xpath_literal(lower);
    const find = async (xpath) => {{
      const found = __ah_value(
        await __ah_fetch(`/session/${{rootSession}}/elements`, 'POST', {{ using: 'xpath', value: xpath }}),
        `resolve running application ${{app}}`,
      );
      if (!Array.isArray(found)) {{
        throw new Error(`resolve running application ${{app}} failed: WebDriver returned an invalid element list`);
      }}
      return found;
    }};

    let matches = await find(`//application[${{translatedName}}=${{literal}}]`);
    if (matches.length === 0) {{
      matches = await find(`//application[contains(${{translatedName}},${{literal}})]`);
    }}
    if (matches.length === 0) {{
      throw new Error(`no running accessibility application matches ${{JSON.stringify(app)}}`);
    }}
    if (matches.length > 1) {{
      throw new Error(`running accessibility application name ${{JSON.stringify(app)}} is ambiguous (${{matches.length}} matches)`);
    }}

    const element = matches[0];
    const elementId = element && (
      element['element-6066-11e4-a52e-4f735466cecf'] || element.ELEMENT
    );
    if (!elementId) {{
      throw new Error(`resolve running application ${{app}} failed: missing element id`);
    }}
    const rect = __ah_value(
      await __ah_fetch(`/session/${{rootSession}}/element/${{elementId}}/rect`),
      `resolve process for running application ${{app}}`,
    ) || {{}};
    if (!Number.isInteger(rect['ah:processId']) || rect['ah:processId'] <= 0) {{
      throw new Error(`resolve running application ${{app}} failed: WebDriver did not report a process ID`);
    }}
    return String(rect['ah:processId']);
  }} finally {{
    try {{ await __ah_fetch(`/session/${{rootSession}}`, 'DELETE'); }} catch (_) {{}}
  }}
}}

async function __ah_ensure_session(app) {{
  const requestedApp = app === undefined || app === null ? null : String(app).trim();
  if (app !== undefined && app !== null && !requestedApp) {{
    throw new Error('target application name must not be empty');
  }}
  if (__ah_session_id && __ah_session_app === requestedApp) return __ah_session_id;
  if (__ah_session_id) await __ah_cleanup_session();

  const target = requestedApp ? await __ah_resolve_running_app(requestedApp) : 'Root';
  __ah_session_id = await __ah_create_session(target);
  __ah_session_app = requestedApp;
  return __ah_session_id;
}}

async function __ah_cleanup_session() {{
  if (__ah_session_id) {{
    try {{ await __ah_fetch(`/session/${{__ah_session_id}}`, 'DELETE'); }} catch (_) {{}}
    __ah_session_id = null;
    __ah_session_app = null;
  }}
}}

// The desktop API object
const desktop = {{
  getTree: async function(opts) {{
    const sid = await __ah_ensure_session(opts && opts.app);
    const resp = await __ah_fetch(`/session/${{sid}}/source`);
    return __ah_value(resp, 'read desktop tree');
  }},

  findElements: async function(filter) {{
    const sid = await __ah_ensure_session(filter && filter.app);
    const using = filter.xpath ? 'xpath' : 'xpath';
    const value = filter.xpath || `//*[@name="${{filter.name || ''}}"]`;
    const resp = await __ah_fetch(`/session/${{sid}}/elements`, 'POST', {{ using, value }});
    return __ah_value(resp, 'find desktop elements') || [];
  }},

  doAction: async function(elementPath, action, opts) {{
    const sid = await __ah_ensure_session(opts && opts.app);
    // Find element by xpath, then perform action
    const xpath = elementPath;
    const found = await __ah_fetch(`/session/${{sid}}/element`, 'POST', {{ using: 'xpath', value: xpath }});
    const elemId = Object.values(__ah_value(found, 'find desktop element') || {{}})[0];
    if (!elemId) {{
      throw new Error('find desktop element failed: missing element id');
    }}
    if (action === 'click') {{
      __ah_require_ok(
        await __ah_fetch(`/session/${{sid}}/element/${{elemId}}/click`, 'POST', {{}}),
        'click desktop element',
      );
    }} else if (action === 'set_value') {{
      __ah_require_ok(
        await __ah_fetch(`/session/${{sid}}/element/${{elemId}}/value`, 'POST', {{ text: opts && opts.value || '' }}),
        'set desktop element value',
      );
    }}
    return {{ success: true, action }};
  }},

  type: async function(text) {{
    const sid = await __ah_ensure_session();
    // Use W3C Actions API for typing
    const actions = [];
    for (const c of text) {{
      actions.push({{ type: 'keyDown', value: c }});
      actions.push({{ type: 'keyUp', value: c }});
    }}
    __ah_require_ok(
      await __ah_fetch(`/session/${{sid}}/actions`, 'POST', {{
        actions: [{{ type: 'key', id: 'keyboard', actions }}],
      }}),
      'type desktop text',
    );
    return {{ success: true, typed: text.length }};
  }},

  key: async function(combo) {{
    const sid = await __ah_ensure_session();
    // Parse key combo like "ctrl+s"
    const parts = combo.split('+');
    const actions = [];
    // Press modifiers
    for (const p of parts) {{
      const k = p.trim().toLowerCase();
      let val = k;
      if (k === 'ctrl' || k === 'control') val = '\uE009';
      else if (k === 'shift') val = '\uE008';
      else if (k === 'alt') val = '\uE00A';
      else if (k === 'meta' || k === 'command' || k === 'super') val = '\uE03D';
      else if (k === 'return' || k === 'enter') val = '\uE006';
      else if (k === 'tab') val = '\uE004';
      else if (k === 'escape' || k === 'esc') val = '\uE00C';
      else if (k === 'backspace') val = '\uE003';
      else if (k === 'delete') val = '\uE017';
      actions.push({{ type: 'keyDown', value: val }});
    }}
    // Release in reverse
    for (const p of parts.reverse()) {{
      const k = p.trim().toLowerCase();
      let val = k;
      if (k === 'ctrl' || k === 'control') val = '\uE009';
      else if (k === 'shift') val = '\uE008';
      else if (k === 'alt') val = '\uE00A';
      else if (k === 'meta' || k === 'command' || k === 'super') val = '\uE03D';
      else if (k === 'return' || k === 'enter') val = '\uE006';
      else if (k === 'tab') val = '\uE004';
      else if (k === 'escape' || k === 'esc') val = '\uE00C';
      else if (k === 'backspace') val = '\uE003';
      else if (k === 'delete') val = '\uE017';
      actions.push({{ type: 'keyUp', value: val }});
    }}
    __ah_require_ok(
      await __ah_fetch(`/session/${{sid}}/actions`, 'POST', {{
        actions: [{{ type: 'key', id: 'keyboard', actions }}],
      }}),
      'send desktop key combo',
    );
    return {{ success: true, combo }};
  }},

  click: async function(x, y, opts) {{
    const sid = await __ah_ensure_session(opts && opts.app);
    const actions = {{
      actions: [{{
        type: 'pointer',
        id: 'mouse',
        parameters: {{ pointerType: 'mouse' }},
        actions: [
          {{ type: 'pointerMove', duration: 0, x: Math.round(x), y: Math.round(y), origin: 'viewport' }},
          {{ type: 'pointerDown', button: (opts && opts.button) || 0 }},
          {{ type: 'pointerUp', button: (opts && opts.button) || 0 }},
        ],
      }}],
    }};
    __ah_require_ok(
      await __ah_fetch(`/session/${{sid}}/actions`, 'POST', actions),
      'click desktop coordinates',
    );
    return {{ success: true, x, y }};
  }},

  screenshot: async function(filename) {{
    const sid = await __ah_ensure_session();
    const resp = await __ah_fetch(`/session/${{sid}}/screenshot`);
    const base64Data = __ah_value(resp, 'capture desktop screenshot');
    if (typeof base64Data !== 'string') {{
      throw new Error('capture desktop screenshot failed: screenshot payload is not base64 text');
    }}
    const outPath = path.join(__AH_OUTPUT_DIR, filename || `screenshot-${{Date.now()}}.png`);
    fs.writeFileSync(outPath, Buffer.from(base64Data, 'base64'));
    return {{ success: true, path: outPath }};
  }},

  sleep: function(ms) {{
    return new Promise(resolve => setTimeout(resolve, ms));
  }},
}};

// --- end wrapper ---
"#,
        endpoint = serde_json::to_string(endpoint).unwrap_or_else(|_| format!("\"{}\"", endpoint)),
        output_dir =
            serde_json::to_string(output_dir).unwrap_or_else(|_| format!("\"{}\"", output_dir)),
    )
}

// ---------------------------------------------------------------------------
// Script reading
// ---------------------------------------------------------------------------

/// Read the script source from either a file path or stdin.
pub(crate) fn read_script(path: Option<&str>) -> Result<String> {
    match path {
        Some(p) => {
            std::fs::read_to_string(p).with_context(|| format!("failed to read script file: {}", p))
        }
        None => {
            use std::io::Read;
            let mut buf = String::new();
            std::io::stdin()
                .read_to_string(&mut buf)
                .context("failed to read script from stdin")?;
            Ok(buf)
        }
    }
}

// ---------------------------------------------------------------------------
// Artifact manifest scanning
// ---------------------------------------------------------------------------

/// Get the system hostname, falling back to "unknown".
fn gethostname() -> String {
    std::fs::read_to_string("/etc/hostname")
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "unknown".to_string())
}

/// Scan the output directory for artifacts and build an `ArtifactManifest`.
pub(crate) fn scan_artifacts(output_dir: &Path, session_id: &str) -> Result<ArtifactManifest> {
    let host_id = gethostname();

    let mut entries = Vec::new();

    if output_dir.is_dir() {
        let mut dir_entries: Vec<_> = std::fs::read_dir(output_dir)
            .with_context(|| {
                format!(
                    "failed to read artifact directory: {}",
                    output_dir.display()
                )
            })?
            .filter_map(|e| e.ok())
            .collect();

        // Sort by filename for deterministic ordering
        dir_entries.sort_by_key(|e| e.file_name());

        for entry in dir_entries {
            let file_path = entry.path();
            if !file_path.is_file() {
                continue;
            }

            let metadata = std::fs::metadata(&file_path)
                .with_context(|| format!("failed to stat {}", file_path.display()))?;

            let file_name =
                file_path.file_name().unwrap_or_default().to_string_lossy().into_owned();

            let (artifact_type, mime_type) = classify_artifact(&file_name);

            // Relative path from the artifacts directory
            let rel_path = file_path
                .strip_prefix(output_dir)
                .unwrap_or(&file_path)
                .to_string_lossy()
                .into_owned();

            let created_at = metadata
                .modified()
                .ok()
                .and_then(|t| {
                    let duration = t.duration_since(std::time::UNIX_EPOCH).ok()?;
                    Some(
                        chrono::DateTime::from_timestamp(
                            duration.as_secs() as i64,
                            duration.subsec_nanos(),
                        )?
                        .to_rfc3339(),
                    )
                })
                .unwrap_or_else(|| chrono::Utc::now().to_rfc3339());

            entries.push(ArtifactEntry {
                artifact_type,
                path: rel_path,
                mime_type,
                created_at,
                dimensions: None, // Could be populated by reading image headers
                duration_secs: None,
                frame_count: None,
                size_bytes: metadata.len(),
            });
        }
    }

    Ok(ArtifactManifest {
        session_id: session_id.to_string(),
        host_id,
        artifacts_dir: output_dir.to_string_lossy().into_owned(),
        artifacts: entries,
    })
}

/// Classify an artifact file by its extension into type and MIME type.
fn classify_artifact(filename: &str) -> (ArtifactType, String) {
    let lower = filename.to_lowercase();
    if lower.ends_with(".png") {
        (ArtifactType::Screenshot, "image/png".to_string())
    } else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        (ArtifactType::Screenshot, "image/jpeg".to_string())
    } else if lower.ends_with(".bmp") {
        (ArtifactType::Screenshot, "image/bmp".to_string())
    } else if lower.ends_with(".mp4") {
        (ArtifactType::Video, "video/mp4".to_string())
    } else if lower.ends_with(".webm") {
        (ArtifactType::Video, "video/webm".to_string())
    } else if lower.ends_with(".json") {
        (ArtifactType::Ocr, "application/json".to_string())
    } else {
        (ArtifactType::Ocr, "application/octet-stream".to_string())
    }
}

// ---------------------------------------------------------------------------
// Script assembly and execution
// ---------------------------------------------------------------------------

/// Assemble the full script by wrapping user code with the desktop API and epilogue.
pub(crate) fn assemble_script(user_code: &str, endpoint: &str, output_dir: &str) -> String {
    assemble_with_wrapper(&generate_desktop_wrapper(endpoint, output_dir), user_code)
}

/// Wrap `user_code` with a `desktop` API `wrapper` (which defines `desktop`
/// and `__ah_cleanup_session`) and the epilogue that prints the script's
/// return value.
pub(crate) fn assemble_with_wrapper(wrapper: &str, user_code: &str) -> String {
    // We wrap the user script inside an async IIFE that captures its result.
    // The user code can use `await` directly and can return a value.
    let assembled = format!(
        r#"{wrapper}

// --- user script ---
(async () => {{
  try {{
    const __ah_user_result = await (async () => {{
{user_code}
    }})();
    if (__ah_user_result !== undefined) {{
      process.stdout.write(JSON.stringify(__ah_user_result));
    }}
  }} catch (err) {{
    process.stderr.write(`Script error: ${{err.message || err}}\n`);
    process.exitCode = 1;
  }} finally {{
    await __ah_cleanup_session();
  }}
}})();
"#,
        wrapper = wrapper,
        user_code = indent_user_code(user_code),
    )
    .trim_start()
    .to_string();

    assembled
}

/// Indent user code by 6 spaces to fit inside the async wrapper.
fn indent_user_code(code: &str) -> String {
    code.lines()
        .map(|line| {
            if line.trim().is_empty() {
                String::new()
            } else {
                format!("      {}", line)
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Find the Node.js binary on the system.
fn find_node() -> Result<PathBuf> {
    which::which("node").context(
        "Node.js (node) not found on PATH. \
         Install Node.js 18+ to use the desktop script execution.",
    )
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

impl RunScriptArgs {
    pub async fn run(self) -> Result<()> {
        // GuiAssert substrate (GA5a): the script's `desktop` API reaches the
        // routed verbs through Agent Harbor (super::substrate_runner).
        if let Some(ga) = super::substrate::binding()? {
            return super::substrate_runner::run_script(&ga, &self).await;
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = &self;
            anyhow::bail!("desktop run-script is only implemented for Linux in this milestone");
        }

        #[cfg(target_os = "linux")]
        {
            self.run_linux().await
        }
    }

    #[cfg(target_os = "linux")]
    async fn run_linux(&self) -> Result<()> {
        let target = super::session::resolve_or_create_target_session(
            self.session.as_deref(),
            self.new_session,
            &self.endpoint,
        )
        .await?;

        // 1. Read the script
        let user_code = read_script(self.script_path.as_deref())?;

        if user_code.trim().is_empty() {
            anyhow::bail!("empty script provided");
        }

        // 2. Detect language
        let lang = detect_lang(self.script_path.as_deref());

        // 3. The program that runs it (a TypeScript runtime, or Node.js with
        //    the script transpiled by esbuild).
        let (program, script_content, script_ext) = script_runtime(lang, &user_code)?;

        // 4. Ensure output directory exists
        let output_dir = PathBuf::from(&self.output_dir);
        std::fs::create_dir_all(&output_dir).with_context(|| {
            format!(
                "failed to create artifact output directory: {}",
                output_dir.display()
            )
        })?;

        // 5. Assemble the full script, then run it and report.
        let full_script = assemble_script(&script_content, target.endpoint(), &self.output_dir);
        let exit_code = execute_and_report(
            &program,
            script_ext,
            &full_script,
            &output_dir,
            &target.entity.id,
            self.json,
        )
        .await?;
        if exit_code != 0 {
            std::process::exit(exit_code);
        }
        Ok(())
    }
}

/// The program that runs a `lang` script, the code it runs, and the file
/// extension that program expects. TypeScript runs under `tsx` or `ts-node`
/// when one is on `PATH`, else it is transpiled with `esbuild` and run by
/// Node.js.
pub(crate) fn script_runtime(
    lang: ScriptLang,
    user_code: &str,
) -> Result<(PathBuf, String, &'static str)> {
    if lang != ScriptLang::TypeScript {
        return Ok((find_node()?, user_code.to_string(), "js"));
    }
    if let Ok(tsx) = which::which("tsx") {
        return Ok((tsx, user_code.to_string(), "ts"));
    }
    if let Ok(ts_node) = which::which("ts-node") {
        return Ok((ts_node, user_code.to_string(), "ts"));
    }
    match which::which("esbuild") {
        Ok(esbuild_bin) => Ok((
            find_node()?,
            transpile_with_esbuild(&esbuild_bin, user_code)?,
            "js",
        )),
        Err(_) => anyhow::bail!(
            "TypeScript execution requires tsx, ts-node, or esbuild on PATH. \
             Install one of these, or pre-compile your script to JavaScript."
        ),
    }
}

/// Run an assembled script with `program`, scan the artifacts it wrote to
/// `output_dir`, and report the [`ScriptResult`] (JSON or text). Returns the
/// script's exit code; the caller exits with it when it is not 0, once it
/// has released what it set up for the script.
pub(crate) async fn execute_and_report(
    program: &Path,
    script_ext: &str,
    full_script: &str,
    output_dir: &Path,
    session_id: &str,
    json: bool,
) -> Result<i32> {
    let temp_dir = tempfile::tempdir().context("failed to create temp directory")?;
    let script_file = temp_dir.path().join(format!("ah-script.{script_ext}"));
    std::fs::write(&script_file, full_script).context("failed to write temp script")?;

    let output = tokio::process::Command::new(program)
        .arg(&script_file)
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .with_context(|| format!("failed to execute script via {}", program.display()))?;

    let exit_code = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();

    let artifacts = scan_artifacts(output_dir, session_id)?;

    // The script's stdout is its return value: JSON when it parses.
    let output_value = if stdout.trim().is_empty() {
        None
    } else {
        match serde_json::from_str::<serde_json::Value>(stdout.trim()) {
            Ok(v) => Some(v),
            Err(_) => Some(serde_json::Value::String(stdout.clone())),
        }
    };

    let result = ScriptResult {
        success: exit_code == 0,
        output: output_value,
        stderr: if stderr.is_empty() {
            None
        } else {
            Some(stderr.clone())
        },
        exit_code,
        artifacts,
    };

    if json {
        println!("{}", serde_json::to_string_pretty(&result)?);
    } else {
        if result.success {
            if let Some(ref output) = result.output {
                match output {
                    serde_json::Value::String(s) => print!("{}", s),
                    other => println!("{}", serde_json::to_string_pretty(other)?),
                }
            }
        } else {
            eprintln!("Script failed (exit code {})", exit_code);
            if !stderr.is_empty() {
                eprintln!("{}", stderr);
            }
        }

        if !result.artifacts.artifacts.is_empty() {
            eprintln!(
                "\n{} artifact(s) in {}",
                result.artifacts.artifacts.len(),
                result.artifacts.artifacts_dir
            );
            for entry in &result.artifacts.artifacts {
                eprintln!(
                    "  {} ({}, {} bytes)",
                    entry.path, entry.mime_type, entry.size_bytes
                );
            }
        }
    }

    Ok(exit_code)
}

// ---------------------------------------------------------------------------
// TypeScript transpilation
// ---------------------------------------------------------------------------

/// Transpile TypeScript to JavaScript using esbuild.
fn transpile_with_esbuild(esbuild_bin: &Path, ts_code: &str) -> Result<String> {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let mut child = Command::new(esbuild_bin)
        .args(["--loader=ts", "--format=cjs"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("failed to spawn esbuild")?;

    child
        .stdin
        .as_mut()
        .expect("stdin")
        .write_all(ts_code.as_bytes())
        .context("failed to write to esbuild stdin")?;

    let output = child.reliable_wait_with_output().context("esbuild failed")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("esbuild transpilation failed: {}", stderr);
    }

    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use ah_process_output::ReliableOutput;

    struct TestLog {
        path: PathBuf,
        file: std::fs::File,
    }

    impl TestLog {
        fn new(name: &str) -> Self {
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time")
                .as_nanos();
            let dir = PathBuf::from("target/test-logs/ah-cli/desktop-script-runner");
            std::fs::create_dir_all(&dir).expect("create test log dir");
            let path = dir.join(format!("{name}-{stamp}.log"));
            let file = std::fs::File::create(&path).expect("create test log");
            Self { path, file }
        }

        fn record(&mut self, msg: impl AsRef<str>) {
            use std::io::Write;

            writeln!(self.file, "{}", msg.as_ref()).expect("write test log");
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                use std::io::Write;

                let _ = self.file.flush();
                let msg = if let Ok(meta) = std::fs::metadata(&self.path) {
                    format!(
                        "test log available at {} ({} bytes)",
                        self.path.display(),
                        meta.len()
                    )
                } else {
                    format!("test log available at {}", self.path.display())
                };
                let _ = writeln!(std::io::stderr(), "{msg}");
            }
        }
    }

    #[derive(Debug)]
    struct HttpRequest {
        method: String,
        path: String,
        body: String,
    }

    fn find_header_end(buf: &[u8]) -> Option<usize> {
        buf.windows(4).position(|window| window == b"\r\n\r\n")
    }

    fn read_http_request(stream: &mut std::net::TcpStream) -> Result<HttpRequest, String> {
        use std::io::Read;

        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .map_err(|err| format!("set read timeout: {err}"))?;

        let mut buf = Vec::new();
        let mut chunk = [0_u8; 4096];
        loop {
            let read = stream.read(&mut chunk).map_err(|err| format!("read request: {err}"))?;
            if read == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..read]);
            if let Some(header_end) = find_header_end(&buf) {
                let headers = String::from_utf8_lossy(&buf[..header_end]);
                let content_len = headers
                    .lines()
                    .find_map(|line| line.strip_prefix("Content-Length:"))
                    .or_else(|| {
                        headers.lines().find_map(|line| line.strip_prefix("content-length:"))
                    })
                    .and_then(|value| value.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                if buf.len() >= header_end + 4 + content_len {
                    break;
                }
            }
        }

        let header_end = find_header_end(&buf).ok_or("missing HTTP header terminator")?;
        let headers = String::from_utf8_lossy(&buf[..header_end]);
        let request_line = headers.lines().next().ok_or("missing request line")?;
        let mut request_parts = request_line.split_whitespace();
        let method = request_parts.next().ok_or("missing request method")?.to_string();
        let path = request_parts.next().ok_or("missing request path")?.to_string();
        let content_len = headers
            .lines()
            .find_map(|line| line.strip_prefix("Content-Length:"))
            .or_else(|| headers.lines().find_map(|line| line.strip_prefix("content-length:")))
            .and_then(|value| value.trim().parse::<usize>().ok())
            .unwrap_or(0);
        let body_start = header_end + 4;
        let body_end = body_start + content_len;
        let body =
            String::from_utf8_lossy(buf.get(body_start..body_end).unwrap_or_default()).into_owned();

        Ok(HttpRequest { method, path, body })
    }

    fn write_http_response(
        stream: &mut std::net::TcpStream,
        status: &str,
        body: &str,
    ) -> Result<(), String> {
        use std::io::{Read, Write};

        write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .map_err(|err| format!("write response: {err}"))?;
        stream.flush().map_err(|err| format!("flush response: {err}"))?;
        // Close only the write half so the peer sees FIN (graceful) rather
        // than RST (which Windows delivers when the socket is dropped with
        // data still queued or an unread inbound half). Node's `http` module
        // treats RST as `ECONNRESET` and fails the response even though the
        // full body was delivered. After the shutdown, drain any leftover
        // request bytes so the closing sequence completes cleanly.
        let _ = stream.shutdown(std::net::Shutdown::Write);
        let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(250)));
        let mut sink = [0_u8; 512];
        loop {
            match stream.read(&mut sink) {
                Ok(0) => break,
                Ok(_) => continue,
                Err(_) => break,
            }
        }
        Ok(())
    }

    fn accept_request(
        listener: &std::net::TcpListener,
        timeout: std::time::Duration,
    ) -> Result<(std::net::TcpStream, HttpRequest), String> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            match listener.accept() {
                Ok((mut stream, _addr)) => {
                    // The listener is non-blocking so this loop can poll for a
                    // deadline. On Windows the ACCEPTED socket inherits that
                    // mode, which makes `read_http_request`'s `set_read_timeout`
                    // a no-op: its first `read` returns `WouldBlock` the instant
                    // the client has not yet written, and that maps to a hard
                    // `read request:` error. The client then sees the socket
                    // die mid-request and reports `ECONNRESET`.
                    //
                    // That is the whole flake: whether the request bytes had
                    // already arrived by the time we called `read` depended on
                    // scheduling, so it passed on an idle machine and failed on
                    // a busy one. Put the accepted socket back into blocking
                    // mode, which is what the read timeout below assumes.
                    stream
                        .set_nonblocking(false)
                        .map_err(|err| format!("set accepted socket blocking: {err}"))?;
                    let request = read_http_request(&mut stream)?;
                    return Ok((stream, request));
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    if std::time::Instant::now() >= deadline {
                        return Err("timed out waiting for WebDriver request".to_string());
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(err) => return Err(format!("accept request: {err}")),
            }
        }
    }

    fn spawn_root_tree_server() -> (
        String,
        std::thread::JoinHandle<Result<Vec<HttpRequest>, String>>,
    ) {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind mock server");
        listener.set_nonblocking(true).expect("set nonblocking");
        let endpoint = format!("http://{}", listener.local_addr().expect("local addr"));
        let handle = std::thread::spawn(move || {
            let mut requests = Vec::new();
            let timeout = std::time::Duration::from_secs(5);

            let (mut stream, request) = accept_request(&listener, timeout)?;
            write_http_response(
                &mut stream,
                "200 OK",
                r#"{"value":{"sessionId":"session-1"}}"#,
            )?;
            requests.push(request);

            let (mut stream, request) = accept_request(&listener, timeout)?;
            write_http_response(&mut stream, "200 OK", r#"{"value":"<desktop/>"}"#)?;
            requests.push(request);

            let (mut stream, request) = accept_request(&listener, timeout)?;
            write_http_response(&mut stream, "200 OK", r#"{"value":null}"#)?;
            requests.push(request);

            Ok(requests)
        });
        (endpoint, handle)
    }

    fn spawn_script_webdriver_server(
        responses: Vec<&'static str>,
    ) -> (
        String,
        std::thread::JoinHandle<Result<Vec<HttpRequest>, String>>,
    ) {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind mock server");
        listener.set_nonblocking(true).expect("set nonblocking");
        let endpoint = format!("http://{}", listener.local_addr().expect("local addr"));
        let handle = std::thread::spawn(move || {
            let timeout = std::time::Duration::from_secs(5);
            let mut requests = Vec::new();
            for response in responses {
                let (mut stream, request) = accept_request(&listener, timeout)?;
                write_http_response(&mut stream, "200 OK", response)?;
                requests.push(request);
            }
            Ok(requests)
        });
        (endpoint, handle)
    }

    fn spawn_running_app_tree_server() -> (
        String,
        std::thread::JoinHandle<Result<Vec<HttpRequest>, String>>,
    ) {
        spawn_script_webdriver_server(vec![
            r#"{"value":{"sessionId":"root-1"}}"#,
            r#"{"value":[{"element-6066-11e4-a52e-4f735466cecf":"running-app"}]}"#,
            r#"{"value":{"x":0,"y":0,"width":0,"height":0,"ah:processId":4242}}"#,
            r#"{"value":null}"#,
            r#"{"value":{"sessionId":"scoped-1"}}"#,
            r#"{"value":"<application name=\"Chromium\"/>"}"#,
            r#"{"value":null}"#,
        ])
    }

    fn spawn_error_server() -> (
        String,
        std::thread::JoinHandle<Result<Vec<HttpRequest>, String>>,
    ) {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind mock server");
        listener.set_nonblocking(true).expect("set nonblocking");
        let endpoint = format!("http://{}", listener.local_addr().expect("local addr"));
        let handle = std::thread::spawn(move || {
            let (mut stream, request) =
                accept_request(&listener, std::time::Duration::from_secs(5))?;
            write_http_response(
                &mut stream,
                "500 Internal Server Error",
                r#"{"value":{"error":"session not created","message":"Root app unavailable"}}"#,
            )?;
            Ok(vec![request])
        });
        (endpoint, handle)
    }

    fn run_node_script(script: &str, test_name: &str) -> std::process::Output {
        let dir = tempfile::tempdir().expect("create script dir");
        let script_path = dir.path().join(format!("{test_name}.js"));
        std::fs::write(&script_path, script).expect("write script");
        std::process::Command::new(find_node().expect("find node"))
            .arg(script_path)
            .reliable_output()
            .expect("run node script")
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_detect_lang_js_default() {
        assert_eq!(detect_lang(None), ScriptLang::JavaScript);
        assert_eq!(detect_lang(Some("script.js")), ScriptLang::JavaScript);
        assert_eq!(detect_lang(Some("script.mjs")), ScriptLang::JavaScript);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_detect_lang_ts() {
        assert_eq!(detect_lang(Some("script.ts")), ScriptLang::TypeScript);
        assert_eq!(detect_lang(Some("script.mts")), ScriptLang::TypeScript);
        assert_eq!(
            detect_lang(Some("/path/to/my-script.ts")),
            ScriptLang::TypeScript
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_read_script_from_file() {
        let dir = tempfile::tempdir().unwrap();
        let script_path = dir.path().join("test.js");
        std::fs::write(&script_path, "console.log('hello');").unwrap();

        let result = read_script(Some(script_path.to_str().unwrap())).unwrap();
        assert_eq!(result, "console.log('hello');");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_read_script_missing_file() {
        let result = read_script(Some("/nonexistent/path/script.js"));
        assert!(result.is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_assemble_script_contains_wrapper() {
        let script = assemble_script(
            "return await desktop.getTree();",
            "http://localhost:4723",
            "/tmp/test-artifacts",
        );

        // Should contain the desktop API
        assert!(script.contains("const desktop"));
        assert!(script.contains("getTree"));
        assert!(script.contains("__AH_ENDPOINT"));
        assert!(script.contains("http://localhost:4723"));

        // Should contain the user code
        assert!(script.contains("desktop.getTree()"));

        // Should contain session cleanup
        assert!(script.contains("__ah_cleanup_session"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_assemble_script_wraps_user_code_in_async() {
        let script = assemble_script("const x = 42;", "http://localhost:4723", "/tmp/art");
        // User code should be inside an async IIFE
        assert!(script.contains("const x = 42;"));
        assert!(script.contains("async"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn desktop_script_defaults_to_root_app_for_tree_sessions() {
        let mut log = TestLog::new("desktop_script_defaults_to_root_app_for_tree_sessions");
        let output_dir = tempfile::tempdir().expect("create output dir");
        let (endpoint, server) = spawn_root_tree_server();
        let script = assemble_script(
            "const tree = await desktop.getTree({});\nreturn { tree };",
            &endpoint,
            output_dir.path().to_str().expect("utf8 path"),
        );

        let output = run_node_script(
            &script,
            "desktop_script_defaults_to_root_app_for_tree_sessions",
        );
        log.record(format!(
            "stdout: {}",
            String::from_utf8_lossy(&output.stdout)
        ));
        log.record(format!(
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
        assert!(
            output.status.success(),
            "script failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        let requests = server.join().expect("join server").expect("server ok");
        for request in &requests {
            log.record(format!("request: {request:?}"));
        }
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[0].method, "POST");
        assert_eq!(requests[0].path, "/session");
        let create_body: serde_json::Value =
            serde_json::from_str(&requests[0].body).expect("create body JSON");
        assert_eq!(
            create_body
                .pointer("/capabilities/alwaysMatch/appium:app")
                .and_then(serde_json::Value::as_str),
            Some("Root")
        );
        assert_eq!(requests[1].method, "GET");
        assert_eq!(requests[1].path, "/session/session-1/source");
        assert_eq!(requests[2].method, "DELETE");
        assert_eq!(requests[2].path, "/session/session-1");

        let stdout: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("stdout JSON");
        assert_eq!(stdout, serde_json::json!({"tree": "<desktop/>"}));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn desktop_script_attaches_to_friendly_running_app_by_pid() {
        let mut log = TestLog::new("desktop_script_attaches_to_friendly_running_app_by_pid");
        let output_dir = tempfile::tempdir().expect("create output dir");
        let (endpoint, server) = spawn_running_app_tree_server();
        let script = assemble_script(
            "const tree = await desktop.getTree({ app: 'Chromium' });\nreturn { tree };",
            &endpoint,
            output_dir.path().to_str().expect("utf8 path"),
        );

        let output = run_node_script(
            &script,
            "desktop_script_attaches_to_friendly_running_app_by_pid",
        );
        log.record(format!(
            "stdout: {}",
            String::from_utf8_lossy(&output.stdout)
        ));
        log.record(format!(
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
        assert!(
            output.status.success(),
            "script failed; log={} size={} bytes",
            log.path.display(),
            std::fs::metadata(&log.path).map(|metadata| metadata.len()).unwrap_or(0)
        );

        let requests = server.join().expect("join server").expect("server ok");
        for request in &requests {
            log.record(format!("request: {request:?}"));
        }
        assert_eq!(requests.len(), 7);
        let root_create: serde_json::Value =
            serde_json::from_str(&requests[0].body).expect("root create body JSON");
        assert_eq!(
            root_create
                .pointer("/capabilities/alwaysMatch/appium:app")
                .and_then(serde_json::Value::as_str),
            Some("Root")
        );
        assert_eq!(requests[1].path, "/session/root-1/elements");
        assert_eq!(requests[2].path, "/session/root-1/element/running-app/rect");
        assert_eq!(requests[3].path, "/session/root-1");

        let scoped_create: serde_json::Value =
            serde_json::from_str(&requests[4].body).expect("scoped create body JSON");
        assert_eq!(
            scoped_create
                .pointer("/capabilities/alwaysMatch/appium:app")
                .and_then(serde_json::Value::as_str),
            Some("4242")
        );
        assert_ne!(
            scoped_create
                .pointer("/capabilities/alwaysMatch/appium:app")
                .and_then(serde_json::Value::as_str),
            Some("Chromium")
        );
        assert_eq!(requests[5].path, "/session/scoped-1/source");
        assert_eq!(requests[6].path, "/session/scoped-1");

        let stdout: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("stdout JSON");
        assert_eq!(
            stdout,
            serde_json::json!({"tree": "<application name=\"Chromium\"/>"})
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn desktop_script_quotes_running_app_names_without_xpath_injection() {
        let mut log =
            TestLog::new("desktop_script_quotes_running_app_names_without_xpath_injection");
        let output_dir = tempfile::tempdir().expect("create output dir");
        let (endpoint, server) = spawn_script_webdriver_server(vec![
            r#"{"value":{"sessionId":"root-1"}}"#,
            r#"{"value":[{"element-6066-11e4-a52e-4f735466cecf":"quoted-app"}]}"#,
            r#"{"value":{"x":0,"y":0,"width":0,"height":0,"ah:processId":4343}}"#,
            r#"{"value":null}"#,
            r#"{"value":{"sessionId":"scoped-1"}}"#,
            r#"{"value":"<application/>"}"#,
            r#"{"value":null}"#,
        ]);
        let script = assemble_script(
            r#"const tree = await desktop.getTree({ app: `Bob's "Browser"` });
return { tree };"#,
            &endpoint,
            output_dir.path().to_str().expect("utf8 path"),
        );

        let output = run_node_script(
            &script,
            "desktop_script_quotes_running_app_names_without_xpath_injection",
        );
        log.record(format!(
            "stdout: {}",
            String::from_utf8_lossy(&output.stdout)
        ));
        log.record(format!(
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
        assert!(
            output.status.success(),
            "script failed; log={} size={} bytes",
            log.path.display(),
            std::fs::metadata(&log.path).map(|metadata| metadata.len()).unwrap_or(0)
        );

        let requests = server.join().expect("join server").expect("server ok");
        for request in &requests {
            log.record(format!("request: {request:?}"));
        }
        let find_body: serde_json::Value =
            serde_json::from_str(&requests[1].body).expect("find body JSON");
        assert_eq!(requests[1].path, "/session/root-1/elements");
        assert_eq!(
            find_body["value"],
            r#"//application[translate(@name, 'ABCDEFGHIJKLMNOPQRSTUVWXYZ', 'abcdefghijklmnopqrstuvwxyz')=concat('bob',"'",'s "browser"')]"#,
            "both quote kinds must remain data inside one XPath literal"
        );
        assert_eq!(requests[2].path, "/session/root-1/element/quoted-app/rect");
        assert_eq!(requests[3].path, "/session/root-1");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&requests[4].body)
                .expect("scoped create JSON")
                .pointer("/capabilities/alwaysMatch/appium:app")
                .and_then(serde_json::Value::as_str),
            Some("4343")
        );
        assert_eq!(requests[6].path, "/session/scoped-1");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn desktop_script_rejects_ambiguous_running_app_names_and_cleans_root_session() {
        let mut log = TestLog::new(
            "desktop_script_rejects_ambiguous_running_app_names_and_cleans_root_session",
        );
        let output_dir = tempfile::tempdir().expect("create output dir");
        let (endpoint, server) = spawn_script_webdriver_server(vec![
            r#"{"value":{"sessionId":"root-1"}}"#,
            r#"{"value":[]}"#,
            r#"{"value":[{"element-6066-11e4-a52e-4f735466cecf":"chrome-stable"},{"element-6066-11e4-a52e-4f735466cecf":"chrome-beta"}]}"#,
            r#"{"value":null}"#,
        ]);
        let script = assemble_script(
            "return desktop.getTree({ app: 'Chrome' });",
            &endpoint,
            output_dir.path().to_str().expect("utf8 path"),
        );

        let output = run_node_script(
            &script,
            "desktop_script_rejects_ambiguous_running_app_names_and_cleans_root_session",
        );
        log.record(format!(
            "stdout: {}",
            String::from_utf8_lossy(&output.stdout)
        ));
        log.record(format!(
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
        assert!(
            !output.status.success(),
            "ambiguous app name unexpectedly succeeded"
        );
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("is ambiguous (2 matches)"),
            "unexpected error; log={} size={} bytes",
            log.path.display(),
            std::fs::metadata(&log.path).map(|metadata| metadata.len()).unwrap_or(0)
        );

        let requests = server.join().expect("join server").expect("server ok");
        for request in &requests {
            log.record(format!("request: {request:?}"));
        }
        assert_eq!(requests.len(), 4);
        assert_eq!(requests[1].path, "/session/root-1/elements");
        assert_eq!(requests[2].path, "/session/root-1/elements");
        assert_eq!(
            (requests[3].method.as_str(), requests[3].path.as_str()),
            ("DELETE", "/session/root-1"),
            "the temporary root session must be cleaned after resolution fails"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn desktop_script_rejects_missing_and_empty_running_app_names() {
        let mut log = TestLog::new("desktop_script_rejects_missing_and_empty_running_app_names");
        let output_dir = tempfile::tempdir().expect("create output dir");
        let (endpoint, server) = spawn_script_webdriver_server(vec![
            r#"{"value":{"sessionId":"root-1"}}"#,
            r#"{"value":[]}"#,
            r#"{"value":[]}"#,
            r#"{"value":null}"#,
        ]);
        let missing_script = assemble_script(
            "return desktop.getTree({ app: 'Missing' });",
            &endpoint,
            output_dir.path().to_str().expect("utf8 path"),
        );

        let missing = run_node_script(
            &missing_script,
            "desktop_script_rejects_missing_running_app_name",
        );
        log.record(format!(
            "missing stdout: {}",
            String::from_utf8_lossy(&missing.stdout)
        ));
        log.record(format!(
            "missing stderr: {}",
            String::from_utf8_lossy(&missing.stderr)
        ));
        assert!(
            !missing.status.success(),
            "missing app unexpectedly succeeded"
        );
        assert!(
            String::from_utf8_lossy(&missing.stderr)
                .contains("no running accessibility application matches \"Missing\""),
            "unexpected missing-app error; log={} size={} bytes",
            log.path.display(),
            std::fs::metadata(&log.path).map(|metadata| metadata.len()).unwrap_or(0)
        );
        let requests = server.join().expect("join server").expect("server ok");
        for request in &requests {
            log.record(format!("missing request: {request:?}"));
        }
        assert_eq!(requests.len(), 4);
        assert_eq!(requests[3].method, "DELETE");

        let empty_script = assemble_script(
            "return desktop.getTree({ app: '   ' });",
            "http://127.0.0.1:9",
            output_dir.path().to_str().expect("utf8 path"),
        );
        let empty = run_node_script(
            &empty_script,
            "desktop_script_rejects_empty_running_app_name",
        );
        log.record(format!(
            "empty stdout: {}",
            String::from_utf8_lossy(&empty.stdout)
        ));
        log.record(format!(
            "empty stderr: {}",
            String::from_utf8_lossy(&empty.stderr)
        ));
        assert!(!empty.status.success(), "empty app unexpectedly succeeded");
        assert!(
            String::from_utf8_lossy(&empty.stderr)
                .contains("target application name must not be empty"),
            "unexpected empty-app error; log={} size={} bytes",
            log.path.display(),
            std::fs::metadata(&log.path).map(|metadata| metadata.len()).unwrap_or(0)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn desktop_script_fails_on_webdriver_error_payloads() {
        let mut log = TestLog::new("desktop_script_fails_on_webdriver_error_payloads");

        fn run_case(
            attempt: usize,
            log: &mut TestLog,
        ) -> (std::process::Output, Result<Vec<HttpRequest>, String>) {
            let output_dir = tempfile::tempdir().expect("create output dir");
            let (endpoint, server) = spawn_error_server();
            let script = assemble_script(
                "return await desktop.getTree({});",
                &endpoint,
                output_dir.path().to_str().expect("utf8 path"),
            );

            let output = run_node_script(
                &script,
                &format!("desktop_script_fails_on_webdriver_error_payloads_attempt_{attempt}"),
            );
            log.record(format!(
                "attempt {attempt} stdout: {}",
                String::from_utf8_lossy(&output.stdout)
            ));
            log.record(format!(
                "attempt {attempt} stderr: {}",
                String::from_utf8_lossy(&output.stderr)
            ));
            let server_result = server.join().expect("join server");
            log.record(format!(
                "attempt {attempt} server_result: {:?}",
                server_result
            ));
            (output, server_result)
        }

        let (mut output, mut server_result) = run_case(1, &mut log);
        let mut stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        if !output.status.success() && !stderr.contains("create desktop session failed") {
            log.record(
                "attempt 1 did not surface the WebDriver error payload; retrying once under load",
            );
            (output, server_result) = run_case(2, &mut log);
            stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        }

        assert!(!output.status.success());
        assert!(
            stderr.contains("create desktop session failed"),
            "stderr did not contain wrapper context: {stderr}"
        );
        assert!(
            stderr.contains("session not created"),
            "stderr did not contain WebDriver error code: {stderr}"
        );
        assert!(
            stderr.contains("Root app unavailable"),
            "stderr did not contain WebDriver error message: {stderr}"
        );

        let requests = server_result.expect("server ok");
        for request in &requests {
            log.record(format!("request: {request:?}"));
        }
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, "POST");
        assert_eq!(requests[0].path, "/session");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_scan_artifacts_empty_dir() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = scan_artifacts(dir.path(), "test-session").unwrap();
        assert_eq!(manifest.session_id, "test-session");
        assert!(manifest.artifacts.is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_scan_artifacts_with_files() {
        let dir = tempfile::tempdir().unwrap();

        // Create some artifact files
        std::fs::write(dir.path().join("screenshot.png"), b"fake png data").unwrap();
        std::fs::write(dir.path().join("result.json"), b"{}").unwrap();

        let manifest = scan_artifacts(dir.path(), "sess-001").unwrap();
        assert_eq!(manifest.session_id, "sess-001");
        assert_eq!(manifest.artifacts.len(), 2);

        // Should be sorted by filename
        assert_eq!(manifest.artifacts[0].path, "result.json");
        assert_eq!(manifest.artifacts[0].mime_type, "application/json");

        assert_eq!(manifest.artifacts[1].path, "screenshot.png");
        assert_eq!(manifest.artifacts[1].mime_type, "image/png");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_scan_artifacts_nonexistent_dir() {
        let manifest = scan_artifacts(Path::new("/nonexistent/dir"), "test").unwrap();
        assert!(manifest.artifacts.is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_classify_artifact() {
        assert_eq!(
            classify_artifact("test.png"),
            (ArtifactType::Screenshot, "image/png".to_string())
        );
        assert_eq!(
            classify_artifact("test.jpg"),
            (ArtifactType::Screenshot, "image/jpeg".to_string())
        );
        assert_eq!(
            classify_artifact("test.mp4"),
            (ArtifactType::Video, "video/mp4".to_string())
        );
        assert_eq!(
            classify_artifact("test.json"),
            (ArtifactType::Ocr, "application/json".to_string())
        );
        assert_eq!(
            classify_artifact("test.txt"),
            (ArtifactType::Ocr, "application/octet-stream".to_string())
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_artifact_manifest_deterministic_ordering() {
        let dir = tempfile::tempdir().unwrap();

        // Create files in reverse alphabetical order
        std::fs::write(dir.path().join("z-last.png"), b"data").unwrap();
        std::fs::write(dir.path().join("a-first.png"), b"data").unwrap();
        std::fs::write(dir.path().join("m-middle.json"), b"{}").unwrap();

        let manifest = scan_artifacts(dir.path(), "test").unwrap();
        let paths: Vec<&str> = manifest.artifacts.iter().map(|a| a.path.as_str()).collect();
        assert_eq!(paths, vec!["a-first.png", "m-middle.json", "z-last.png"]);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_script_result_serialization() {
        let result = ScriptResult {
            success: true,
            output: Some(serde_json::json!({"tree": "data"})),
            stderr: None,
            exit_code: 0,
            artifacts: ArtifactManifest {
                session_id: "test".into(),
                host_id: "localhost".into(),
                artifacts_dir: "/tmp/test".into(),
                artifacts: vec![],
            },
        };

        let json = serde_json::to_string(&result).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();

        assert_eq!(parsed["success"], true);
        assert_eq!(parsed["exitCode"], 0);
        assert!(parsed.get("stderr").is_none()); // skip_serializing_if
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_indent_user_code() {
        let code = "const x = 1;\nconst y = 2;";
        let indented = indent_user_code(code);
        assert!(indented.starts_with("      const x = 1;"));
        assert!(indented.contains("\n      const y = 2;"));
    }
}
