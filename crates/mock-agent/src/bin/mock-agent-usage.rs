// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The fixture agent's standard output is the agent's answer under test (what
// `claude -p /usage` prints), not logging.
#![allow(clippy::disallowed_methods)]

//! The fixture agent of the account-limits agent-screen collector
//! (`specs/Account-Limits-Dashboard.md` § "Rank 3, active: the agents' own
//! usage screens"; milestone AL19).
//!
//! It stands in for Claude Code, Codex and Gemini CLI when the collector
//! starts an agent to read its usage screen, because the real agents need
//! real logins and their screens change with each release. It behaves like
//! each agent's usage route, against whatever provider the capture proxy
//! routes it to (`ah-cred-test-server` in tests):
//!
//! * `--flavor claude -- -p /usage`: Claude Code's non-interactive `usage`
//!   command. It reads the projected login (`$CLAUDE_CONFIG_DIR` or
//!   `$HOME/.claude/.credentials.json`), calls `GET /api/oauth/usage` and
//!   prints the lines Claude Code 2.1.300 prints (`Current session: N% used ·
//!   resets Oct 24, 3pm (UTC)`). Without `-p` it is a TUI whose `/usage`
//!   draws the wide usage panel.
//! * `--flavor codex -- app-server`: the Codex app server's JSON-RPC over
//!   stdio. `account/rateLimits/read` calls `GET /backend-api/wham/usage` with
//!   the projected login (`$CODEX_HOME/auth.json`) and answers
//!   `GetAccountRateLimitsResponse`.
//! * `--flavor gemini`: Gemini CLI's TUI. Typing `/model` and Enter calls
//!   `loadCodeAssist` and `retrieveUserQuota` with the projected login
//!   (`$HOME/.gemini/oauth_creds.json`) and draws the "Select Model" dialog
//!   with its "Model usage" rows; Esc closes it.
//!
//! Every request goes out through `HTTPS_PROXY` and trusts the CA in
//! `SSL_CERT_FILE` (or `NODE_EXTRA_CA_CERTS`), as the capture proxy's
//! collection launch sets them, so the proxy sees and judges every call.
//!
//! A JSON script (`--script <path>`) makes it misbehave on purpose:
//!
//! * `"screen"`: `"usage"` (the default), `"login"` (a sign-in screen at
//!   start), `"login_after_command"` (a sign-in screen in place of the usage
//!   screen), `"unknown"` (a usage screen of a layout no parser knows),
//!   `"hang"` (nothing after the command, forever) or `"usage_as_prompt"`
//!   (`claude -p /usage` only: a version that no longer knows the command
//!   and sends `/usage` to the model as a prompt);
//! * `"prompt_at_startup"`: send one inference request at start, as an agent
//!   version that warms a cache or names a session might;
//! * `"refresh_at_startup"`: try to refresh its token at start;
//! * `"keylog"`: append every byte it reads from its terminal (the TUI
//!   flavors) or every JSON-RPC method it receives (the app server) there;
//! * `"launch_log"`: write where it was started (argv, `HOME`, `TZ`, its
//!   working directory and whether that is empty) there, never a credential;
//! * `"alone_lock"`: take an exclusive lock on this file for the agent's
//!   whole life (the kernel releases it when the process ends, killed or
//!   not) and record in the launch log whether it got it, so a test can see
//!   that no two fixture agents ran at once.
//! * `"helper_pid_file"`: start a long-lived helper process at start (as a
//!   real agent starts MCP or language servers) and write its pid there, so
//!   a test can see that a run leaves no process of the agent behind.
//! * `"call_log"`: append one line per usage or quota call there (not the
//!   startup prompt or token refresh, whose answers are ignored): the method,
//!   the URL, and either the status with the names of the answer's
//!   top-level members or the transport error chain. Never a value or a
//!   credential. A failed or unexpected usage answer otherwise only leaves
//!   the usage lines out, which the collector reads as drift, so this is how
//!   a test finds out why. A run that fails or panics before its usage
//!   call is noted there too (`run failed: …`, `run panicked: …`).
//!
//! Every value it shows comes from the provider's answer; nothing about a
//! real account is built in.

use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};

/// The script (module docs).
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Script {
    screen: Option<String>,
    prompt_at_startup: bool,
    refresh_at_startup: bool,
    keylog: Option<PathBuf>,
    launch_log: Option<PathBuf>,
    alone_lock: Option<PathBuf>,
    helper_pid_file: Option<PathBuf>,
    call_log: Option<PathBuf>,
}

impl Script {
    fn screen(&self) -> &str {
        self.screen.as_deref().unwrap_or("usage")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flavor {
    Claude,
    Codex,
    Gemini,
}

fn main() {
    if let Err(error) = run() {
        let _ = writeln!(std::io::stderr(), "mock-agent-usage: {error:#}");
        std::process::exit(2);
    }
}

fn run() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let mut flavor = None;
    let mut script_path = None;
    let mut rest = Vec::new();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--flavor" => {
                flavor = Some(match args.next().as_deref() {
                    Some("claude") => Flavor::Claude,
                    Some("codex") => Flavor::Codex,
                    Some("gemini") => Flavor::Gemini,
                    other => return Err(anyhow!("unknown flavor {other:?}")),
                })
            }
            "--script" => script_path = args.next().map(PathBuf::from),
            "--" => rest.extend(args.by_ref()),
            _ => rest.push(arg),
        }
    }
    let flavor = flavor.ok_or_else(|| anyhow!("--flavor is required"))?;
    let script: Script = match &script_path {
        Some(path) => serde_json::from_slice(&std::fs::read(path)?)?,
        None => Script::default(),
    };
    let Some(call_log) = script.call_log.clone() else {
        return run_script(flavor, &script, &rest);
    };
    // The first line says which build this is and which roots it will
    // trust, so a log with no usage line still tells a stale binary or
    // an unreadable CA bundle apart from a call that never ended.
    append_line(&call_log, &start_line());
    // A run that fails before its usage call prints its error only to
    // standard error, which the collector reads as an unknown screen: note
    // an error or a panic in the call log too, so the test can say what it
    // was.
    let previous = std::panic::take_hook();
    let panic_log = call_log.clone();
    std::panic::set_hook(Box::new(move |info| {
        append_line(&panic_log, &format!("run panicked: {info}"));
        previous(info);
    }));
    let result = run_script(flavor, &script, &rest);
    if let Err(error) = &result {
        append_line(&call_log, &format!("run failed: {error:#}"));
    }
    result
}

/// Append `line` to `path`. Best effort: the call log only explains a run,
/// so failing to write it changes nothing else.
fn append_line(path: &Path, line: &str) {
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{line}");
    }
}

/// The call log's first line: this build's call-log revision, and for each
/// CA variable the agent reads (`Agent::new`) its path and how many
/// certificates that file holds. Paths and counts only: a CA bundle holds
/// public certificates, but the log stays small.
fn start_line() -> String {
    let roots = ["SSL_CERT_FILE", "NODE_EXTRA_CA_CERTS"]
        .iter()
        .map(|variable| match std::env::var_os(variable) {
            None => format!("{variable}=unset"),
            Some(path) => match std::fs::read(&path) {
                Ok(pem) => {
                    let count = pem
                        .windows(b"-----BEGIN CERTIFICATE-----".len())
                        .filter(|window| *window == b"-----BEGIN CERTIFICATE-----")
                        .count();
                    format!(
                        "{variable}={} ({count} certificates)",
                        path.to_string_lossy()
                    )
                }
                Err(error) => {
                    format!(
                        "{variable}={} (unreadable: {error})",
                        path.to_string_lossy()
                    )
                }
            },
        })
        .collect::<Vec<_>>()
        .join("; ");
    format!("start (call log v5); {roots}")
}

/// The run after the arguments and the script are read.
fn run_script(flavor: Flavor, script: &Script, rest: &[String]) -> Result<()> {
    // Held until the process ends.
    let lock = script.alone_lock.as_deref().map(|path| {
        let file = std::fs::OpenOptions::new().create(true).append(true).open(path);
        let alone = file.as_ref().is_ok_and(|file| file.try_lock().is_ok());
        (file, alone)
    });
    if let Some(path) = &script.launch_log {
        write_launch_log(path, rest, lock.as_ref().map(|(_, alone)| *alone))?;
    }
    if let Some(path) = &script.helper_pid_file {
        start_helper(path)?;
    }
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let agent = Agent::new(flavor, script.call_log.clone())?;
    runtime.block_on(async {
        if script.refresh_at_startup {
            agent.refresh_token().await;
        }
        if script.prompt_at_startup {
            agent.send_prompt().await;
        }
    });
    match flavor {
        Flavor::Claude if rest.iter().any(|arg| arg == "-p") => {
            runtime.block_on(claude_print(&agent, script, rest))
        }
        Flavor::Codex if rest.first().map(String::as_str) == Some("app-server") => {
            runtime.block_on(codex_app_server(&agent, script))
        }
        Flavor::Codex => Err(anyhow!("the codex fixture scripts only the app server")),
        Flavor::Claude | Flavor::Gemini => tui(&runtime, &agent, script),
    }
}

/// Start a long-lived helper process (`sleep`) and write its pid, as a real
/// agent starts helpers (MCP servers, language servers) of its own (module
/// docs). It is never waited for: it must die with the run, not with this
/// process.
#[allow(clippy::zombie_processes)] // Deliberately not waited for (above).
fn start_helper(path: &Path) -> Result<()> {
    let helper = std::process::Command::new("sleep")
        .arg("3600")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .context("start the helper")?;
    let partial = path.with_extension("partial");
    std::fs::write(&partial, helper.id().to_string())?;
    std::fs::rename(&partial, path)?;
    Ok(())
}

/// Where it was started, for the test (module docs).
fn write_launch_log(path: &Path, args: &[String], alone: Option<bool>) -> Result<()> {
    let cwd = std::env::current_dir()?;
    let cwd_empty = std::fs::read_dir(&cwd)?.next().is_none();
    let record = json!({
        "argv": args,
        "home": std::env::var("HOME").ok(),
        "tz": std::env::var("TZ").ok(),
        "cwd": cwd,
        "cwd_empty_at_start": cwd_empty,
        "https_proxy_set": std::env::var_os("HTTPS_PROXY").is_some(),
        "alone": alone,
        "pid": std::process::id(),
    });
    std::fs::write(path, serde_json::to_vec_pretty(&record)?)?;
    Ok(())
}

/// The provider hosts and credential of one flavor.
struct Agent {
    flavor: Flavor,
    client: reqwest::Client,
    home: PathBuf,
    /// The script's `call_log`.
    call_log: Option<PathBuf>,
}

impl Agent {
    fn new(flavor: Flavor, call_log: Option<PathBuf>) -> Result<Self> {
        let mut builder =
            reqwest::Client::builder().use_rustls_tls().timeout(Duration::from_secs(20));
        for variable in ["SSL_CERT_FILE", "NODE_EXTRA_CA_CERTS"] {
            if let Some(path) = std::env::var_os(variable) {
                let pem = std::fs::read(&path).with_context(|| format!("read {variable}"))?;
                builder = builder.add_root_certificate(reqwest::Certificate::from_pem(&pem)?);
            }
        }
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| anyhow!("HOME is not set"))?;
        Ok(Self {
            flavor,
            client: builder.build()?,
            home,
            call_log,
        })
    }

    fn read_json(&self, path: &Path) -> Option<Value> {
        serde_json::from_slice(&std::fs::read(path).ok()?).ok()
    }

    /// The access token of the projected login, and Codex's account id.
    fn credential(&self) -> (Option<String>, Option<String>) {
        match self.flavor {
            Flavor::Claude => {
                let dir = std::env::var_os("CLAUDE_CONFIG_DIR")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| self.home.join(".claude"));
                let file = self.read_json(&dir.join(".credentials.json"));
                let token = file
                    .as_ref()
                    .and_then(|file| file.pointer("/claudeAiOauth/accessToken"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                (token, None)
            }
            Flavor::Codex => {
                let dir = std::env::var_os("CODEX_HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| self.home.join(".codex"));
                let file = self.read_json(&dir.join("auth.json"));
                let text = |pointer: &str| {
                    file.as_ref()
                        .and_then(|file| file.pointer(pointer))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                };
                (text("/tokens/access_token"), text("/tokens/account_id"))
            }
            Flavor::Gemini => {
                let file = self.read_json(&self.home.join(".gemini").join("oauth_creds.json"));
                let token = file
                    .as_ref()
                    .and_then(|file| file.get("access_token"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                (token, None)
            }
        }
    }

    fn request(&self, method: reqwest::Method, url: &str) -> reqwest::RequestBuilder {
        let (token, account_id) = self.credential();
        let mut request = self.client.request(method, url);
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        if let Some(account_id) = account_id {
            request = request.header("chatgpt-account-id", account_id);
        }
        request
    }

    /// One inference request (an agent warming up): its answer is ignored.
    async fn send_prompt(&self) {
        let (url, body) = match self.flavor {
            Flavor::Claude => (
                "https://api.anthropic.com/v1/messages",
                json!({"model": "claude-fixture", "max_tokens": 1,
                       "messages": [{"role": "user", "content": "warm up"}]}),
            ),
            Flavor::Codex => (
                "https://chatgpt.com/backend-api/codex/responses",
                json!({"model": "gpt-fixture", "input": "warm up", "stream": false}),
            ),
            Flavor::Gemini => (
                "https://cloudcode-pa.googleapis.com/v1internal:generateContent",
                json!({"model": "gemini-fixture", "request": {"contents": [
                    {"role": "user", "parts": [{"text": "warm up"}]}]}}),
            ),
        };
        let _ = self.request(reqwest::Method::POST, url).json(&body).send().await;
    }

    /// One token refresh (an agent rotating its credential): ignored.
    async fn refresh_token(&self) {
        let url = match self.flavor {
            Flavor::Claude => "https://console.anthropic.com/v1/oauth/token",
            Flavor::Codex => "https://auth.openai.com/oauth/token",
            Flavor::Gemini => "https://oauth2.googleapis.com/token",
        };
        let _ = self
            .client
            .post(url)
            .json(&json!({"grant_type": "refresh_token", "refresh_token": "fixture"}))
            .send()
            .await;
    }

    async fn get_json(&self, url: &str) -> Option<Value> {
        self.answer_json("GET", url, self.request(reqwest::Method::GET, url)).await
    }

    async fn post_json(&self, url: &str, body: Value) -> Option<Value> {
        self.answer_json(
            "POST",
            url,
            self.request(reqwest::Method::POST, url).json(&body),
        )
        .await
    }

    /// The JSON answer of `request`, or `None`; either way the call is noted
    /// in the call log.
    async fn answer_json(
        &self,
        method: &str,
        url: &str,
        request: reqwest::RequestBuilder,
    ) -> Option<Value> {
        // Noted before sending: a run killed while the call is still open
        // (its deadline passed) leaves this line without an outcome.
        self.note_call(method, url, "sending");
        let response = match request.send().await {
            Ok(response) => response,
            Err(error) => {
                self.note_call(method, url, &format!("{:#}", anyhow::Error::from(error)));
                return None;
            }
        };
        let status = response.status();
        if !status.is_success() {
            self.note_call(method, url, &format!("HTTP {status}"));
            return None;
        }
        match response.json::<Value>().await {
            Ok(value) => {
                // Member names only: the values are the provider's answer.
                let members = value
                    .as_object()
                    .map(|object| object.keys().cloned().collect::<Vec<_>>().join(","))
                    .unwrap_or_else(|| "(not an object)".to_string());
                self.note_call(method, url, &format!("HTTP {status}; members: {members}"));
                Some(value)
            }
            Err(error) => {
                self.note_call(method, url, &format!("{:#}", anyhow::Error::from(error)));
                None
            }
        }
    }

    /// Append `method url: outcome` to the call log, if the script names
    /// one.
    fn note_call(&self, method: &str, url: &str, outcome: &str) {
        if let Some(path) = &self.call_log {
            append_line(path, &format!("{method} {url}: {outcome}"));
        }
    }
}

// ---------------------------------------------------------------------------
// Claude Code
// ---------------------------------------------------------------------------

/// `wUt(resets_at, tz, hour, alwaysShowDate)`: `Oct 24, 3pm (UTC)`, or the
/// bare time when `with_date` is false.
fn claude_reset(at: DateTime<Utc>, with_date: bool) -> String {
    let clock = if at.format("%M").to_string() == "00" {
        at.format("%-I%P").to_string()
    } else {
        at.format("%-I:%M%P").to_string()
    };
    if with_date {
        format!("{}, {clock} (UTC)", at.format("%b %-d"))
    } else {
        format!("{clock} (UTC)")
    }
}

/// The windows of a `/api/oauth/usage` body as Claude Code titles them.
fn claude_windows(body: &Value) -> Vec<(&'static str, f64, Option<DateTime<Utc>>)> {
    let window = |member: &str, title: &'static str| {
        let window = body.get(member).filter(|value| !value.is_null())?;
        let utilization = window.get("utilization")?.as_f64()?;
        let reset = window
            .get("resets_at")
            .and_then(Value::as_str)
            .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
            .map(|at| at.with_timezone(&Utc));
        Some((title, utilization, reset))
    };
    [
        window("five_hour", "Current session"),
        window("seven_day", "Current week (all models)"),
        window("seven_day_sonnet", "Current week (Sonnet only)"),
    ]
    .into_iter()
    .flatten()
    .collect()
}

async fn claude_print(agent: &Agent, script: &Script, args: &[String]) -> Result<()> {
    match script.screen() {
        // A Claude Code version that no longer knows `/usage`: `-p` sends its
        // argument to the model as a prompt, and prints the API error the
        // way Claude Code prints one.
        "usage_as_prompt" => {
            let prompt = args
                .iter()
                .skip_while(|arg| arg.as_str() != "-p")
                .nth(1)
                .cloned()
                .unwrap_or_default();
            let body = json!({"model": "claude-fixture", "max_tokens": 32000,
                "messages": [{"role": "user", "content": prompt}]});
            match agent
                .request(
                    reqwest::Method::POST,
                    "https://api.anthropic.com/v1/messages?beta=true",
                )
                .json(&body)
                .send()
                .await
            {
                Ok(response) if response.status().is_success() => {
                    println!("Usage is shown in the /usage command of the interactive mode.");
                    return Ok(());
                }
                Ok(response) => {
                    let status = response.status().as_u16();
                    let text = response.text().await.unwrap_or_default();
                    println!("API Error: {status} {text}");
                }
                Err(error) => println!("API Error: {error}"),
            }
            std::process::exit(1);
        }
        "login" | "login_after_command" => {
            println!("Not logged in · Please run /login");
            std::process::exit(1);
        }
        "hang" => loop {
            tokio::time::sleep(Duration::from_secs(3600)).await;
        },
        "unknown" => {
            println!("Plan usage\n  Session   37 percent   resets at 15:00");
            return Ok(());
        }
        _ => {}
    }
    println!("You are currently using your subscription to power your Claude Code usage");
    if let Some(body) = agent.get_json("https://api.anthropic.com/api/oauth/usage?at_wall=1").await
    {
        println!();
        for (title, utilization, reset) in claude_windows(&body) {
            let reset = reset
                .map(|at| format!(" · resets {}", claude_reset(at, true)))
                .unwrap_or_default();
            println!("{title}: {}% used{reset}", utilization.floor());
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Codex app server
// ---------------------------------------------------------------------------

/// A `wham/usage` window as an app-server `RateLimitWindow`.
fn codex_window(window: &Value) -> Option<Value> {
    if window.is_null() {
        return None;
    }
    Some(json!({
        "usedPercent": window.get("used_percent")?.as_f64()?.round() as i64,
        "windowDurationMins": window.get("limit_window_seconds").and_then(Value::as_i64).map(|s| s / 60),
        "resetsAt": window.get("reset_at").and_then(Value::as_i64),
    }))
}

fn codex_snapshot(limit_id: &str, rate_limit: &Value, plan: &Value) -> Value {
    json!({
        "limitId": limit_id,
        "limitName": null,
        "normalModelSlug": null,
        "primary": rate_limit.get("primary_window").and_then(codex_window),
        "secondary": rate_limit.get("secondary_window").and_then(codex_window),
        "credits": null,
        "individualLimit": null,
        "spendControlReached": null,
        "planType": plan,
        "rateLimitReachedType": null,
    })
}

/// `GetAccountRateLimitsResponse` from a `wham/usage` body
/// (`get_account_rate_limits_response` in the Codex app server).
fn codex_rate_limits(body: &Value) -> Value {
    let plan = body.get("plan_type").cloned().unwrap_or(Value::Null);
    let default = codex_snapshot(
        "codex",
        body.get("rate_limit").unwrap_or(&Value::Null),
        &plan,
    );
    let mut by_id = serde_json::Map::new();
    by_id.insert("codex".into(), default.clone());
    for additional in body
        .get("additional_rate_limits")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let (Some(id), Some(rate_limit)) = (
            additional.get("metered_feature").and_then(Value::as_str),
            additional.get("rate_limit"),
        ) {
            by_id.insert(id.to_string(), codex_snapshot(id, rate_limit, &plan));
        }
    }
    json!({
        "ordinaryUsageAllowed": null,
        "rateLimits": default,
        "rateLimitsByLimitId": by_id,
        "rateLimitResetCredits": null,
        "accountId": null,
        "rateLimitUpsell": null,
    })
}

fn append(path: Option<&Path>, bytes: &[u8]) {
    if let Some(path) = path {
        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = file.write_all(bytes);
        }
    }
}

async fn codex_app_server(agent: &Agent, script: &Script) -> Result<()> {
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut stdout = tokio::io::stdout();
    while let Some(line) = lines.next_line().await? {
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        append(script.keylog.as_deref(), format!("{method}\n").as_bytes());
        let Some(id) = message.get("id").cloned() else {
            continue; // a notification
        };
        let answer = match method {
            "initialize" => json!({"id": id, "result": {"userAgent": "codex-fixture/0.0.0"}}),
            "account/rateLimits/read" => match script.screen() {
                "login" | "login_after_command" => json!({"id": id, "error": {"code": -32600,
                    "message": "codex account authentication required to read rate limits"}}),
                "unknown" => json!({"id": id, "result": {"usage": {"buckets": []}}}),
                "hang" => loop {
                    tokio::time::sleep(Duration::from_secs(3600)).await;
                },
                _ => match agent.get_json("https://chatgpt.com/backend-api/wham/usage").await {
                    Some(body) => json!({"id": id, "result": codex_rate_limits(&body)}),
                    None => json!({"id": id, "error": {"code": -32603,
                        "message": "failed to fetch codex rate limits"}}),
                },
            },
            _ => json!({"id": id, "error": {"code": -32601, "message": "method not found"}}),
        };
        stdout.write_all(format!("{answer}\n").as_bytes()).await?;
        stdout.flush().await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// The TUIs (Claude Code and Gemini CLI)
// ---------------------------------------------------------------------------

const WIDTH: usize = 118;

fn frame(lines: &[String]) -> String {
    let mut text = String::from("\x1b[2J\x1b[H");
    text.push_str(&format!("╭{}╮\r\n", "─".repeat(WIDTH)));
    for line in lines {
        let padding = WIDTH.saturating_sub(line.chars().count() + 1);
        text.push_str(&format!("│ {line}{}│\r\n", " ".repeat(padding)));
    }
    text.push_str(&format!("╰{}╯\r\n", "─".repeat(WIDTH)));
    text
}

fn draw(text: &str) {
    let mut stdout = std::io::stdout();
    let _ = stdout.write_all(text.as_bytes());
    let _ = stdout.flush();
}

fn prompt_screen(flavor: Flavor) -> String {
    match flavor {
        Flavor::Claude => frame(&[
            "> Try \"refactor <filepath>\"".into(),
            "? for shortcuts".into(),
        ]),
        _ => frame(&["> Type your message or @path/to/file".into()]),
    }
}

fn login_screen(flavor: Flavor) -> String {
    match flavor {
        Flavor::Claude => frame(&[
            "Select login method:".into(),
            String::new(),
            "❯ 1. Claude account with subscription · Pro, Max, Team, or Enterprise".into(),
            "  2. Anthropic Console account · API usage billing".into(),
        ]),
        _ => frame(&[
            "Get started".into(),
            String::new(),
            "How would you like to authenticate for this project?".into(),
            String::new(),
            "● 1. Sign in with Google".into(),
            "  2. Use Gemini API Key".into(),
        ]),
    }
}

fn unknown_screen() -> String {
    frame(&[
        "Choose a model".into(),
        String::new(),
        "Quota".into(),
        "  Pro          25% used · resets in 3h 30m".into(),
    ])
}

/// Gemini CLI's tier names (`ModelQuotaDisplay`'s `tierDisplayNames`).
fn gemini_tier(model: &str) -> &'static str {
    if model.contains("flash-lite") {
        "Flash Lite"
    } else if model.contains("flash") {
        "Flash"
    } else if model.contains("pro") {
        "Pro"
    } else {
        "Other"
    }
}

fn gemini_reset(at: DateTime<Utc>, now: DateTime<Utc>) -> Option<String> {
    let minutes = ((at - now).num_seconds().max(0) + 59) / 60;
    if minutes == 0 {
        return None;
    }
    let (hours, minutes) = (minutes / 60, minutes % 60);
    let duration = match (hours, minutes) {
        (0, m) => format!("{m}m"),
        (h, 0) => format!("{h}h"),
        (h, m) => format!("{h}h {m}m"),
    };
    Some(format!("{} ({duration})", at.format("%-I:%M %p")))
}

async fn gemini_usage_dialog(agent: &Agent) -> String {
    let base = "https://cloudcode-pa.googleapis.com/v1internal";
    let load = agent
        .post_json(
            &format!("{base}:loadCodeAssist"),
            json!({"metadata": {"pluginType": "GEMINI"}}),
        )
        .await;
    let project = load
        .as_ref()
        .and_then(|load| load.get("cloudaicompanionProject"))
        .cloned()
        .unwrap_or(Value::Null);
    let quota = agent
        .post_json(
            &format!("{base}:retrieveUserQuota"),
            json!({"project": project}),
        )
        .await;
    let now = Utc::now();
    let mut rows: Vec<(&'static str, f64, Option<DateTime<Utc>>)> = Vec::new();
    for bucket in quota
        .as_ref()
        .and_then(|quota| quota.get("buckets"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let (Some(model), Some(remaining)) = (
            bucket.get("modelId").and_then(Value::as_str),
            bucket.get("remainingFraction").and_then(Value::as_f64),
        ) else {
            continue;
        };
        let reset = bucket
            .get("resetTime")
            .and_then(Value::as_str)
            .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
            .map(|at| at.with_timezone(&Utc));
        let tier = gemini_tier(model);
        // One row per tier, the least remaining.
        match rows.iter_mut().find(|row| row.0 == tier) {
            Some(row) if 1.0 - remaining > row.1 => *row = (tier, 1.0 - remaining, reset),
            Some(_) => {}
            None => rows.push((tier, 1.0 - remaining, reset)),
        }
    }
    let mut lines = vec![
        "Select Model".to_string(),
        String::new(),
        "● 1. Auto (recommended)".into(),
        "  2. Manual".into(),
        String::new(),
    ];
    if !rows.is_empty() {
        lines.push("─".repeat(100));
        lines.push("Model usage".into());
        lines.push(String::new());
        for (tier, used, reset) in rows {
            let percent = format!("{:.0}%", used * 100.0);
            let reset = reset
                .and_then(|at| gemini_reset(at, now))
                .map(|text| format!("Resets: {text}"))
                .unwrap_or_default();
            lines.push(format!(
                "{tier:<12}{}  {percent:<4} {reset}",
                "▬".repeat(60)
            ));
        }
    }
    lines.push(String::new());
    lines.push("(Press Esc to close)".into());
    frame(&lines)
}

async fn claude_usage_panel(agent: &Agent) -> String {
    let mut lines = vec!["Status   Config   Usage".to_string(), String::new()];
    if let Some(body) = agent.get_json("https://api.anthropic.com/api/oauth/usage?at_wall=1").await
    {
        for (title, utilization, reset) in claude_windows(&body) {
            lines.push(title.to_string());
            let filled = ((utilization / 2.0) as usize).min(50);
            lines.push(format!(
                "{}{} {}% used",
                "█".repeat(filled),
                " ".repeat(50 - filled),
                utilization.floor()
            ));
            if let Some(at) = reset {
                lines.push(format!(
                    "Resets {}",
                    claude_reset(at, title != "Current session")
                ));
            }
            lines.push(String::new());
        }
    }
    lines.push("Esc to cancel".into());
    frame(&lines)
}

/// The TUI: draws the prompt, logs every byte it reads, and opens the usage
/// screen when it receives the command (`/usage` for Claude Code, `/model`
/// for Gemini CLI) and Enter.
fn tui(runtime: &tokio::runtime::Runtime, agent: &Agent, script: &Script) -> Result<()> {
    crossterm::terminal::enable_raw_mode().context("raw mode")?;
    let command = match agent.flavor {
        Flavor::Claude => "/usage",
        _ => "/model",
    };
    if script.screen() == "login" {
        draw(&login_screen(agent.flavor));
    } else {
        draw(&prompt_screen(agent.flavor));
    }
    let mut stdin = std::io::stdin();
    let mut line = String::new();
    let mut byte = [0u8; 1];
    loop {
        if stdin.read(&mut byte)? == 0 {
            break;
        }
        append(script.keylog.as_deref(), &byte);
        match byte[0] {
            0x03 | 0x04 => break,
            0x1b => draw(&prompt_screen(agent.flavor)),
            b'\r' | b'\n' => {
                let typed = std::mem::take(&mut line);
                if typed != command || script.screen() == "login" {
                    continue;
                }
                match script.screen() {
                    "login_after_command" => draw(&login_screen(agent.flavor)),
                    "unknown" => draw(&unknown_screen()),
                    "hang" => loop {
                        std::thread::sleep(Duration::from_secs(3600));
                    },
                    _ => {
                        let screen = runtime.block_on(async {
                            match agent.flavor {
                                Flavor::Claude => claude_usage_panel(agent).await,
                                _ => gemini_usage_dialog(agent).await,
                            }
                        });
                        draw(&screen);
                    }
                }
            }
            other => line.push(char::from(other)),
        }
    }
    let _ = crossterm::terminal::disable_raw_mode();
    Ok(())
}
