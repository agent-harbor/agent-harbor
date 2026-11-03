// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Data-source access from the command line (Sensitive Data Sources, SDS6):
//!
//! - `ah audit data-sources`: the recent history reads, step-ups and step-up
//!   factor changes in the daemon's hash-chained audit log;
//! - `ah chat-history passphrase set|clear|status`: the history passphrase
//!   the daemon accepts as a step-up;
//! - the daemon's data-access policy (`[data-sources.<kind>]`, `[step-up]`),
//!   resolved from the configuration layers with untrusted layers only
//!   narrowing.
//!
//! The commands talk to the daemon over REST with a GUI token minted over its
//! control socket, like the Electron GUI (`ah webui --gui-token`), so they need
//! no other credential and the daemon applies the same rules as for any UI.
//! See `specs/Sensitive-Data-Sources.md` § "Step-up, budgets, masking and
//! audit as implemented (SDS6)".

use std::io::{BufRead as _, IsTerminal as _, Write as _};
use std::path::{Path, PathBuf};

use ah_config_types::data_sources::{
    DataAccessPolicy, HumanAccess, LLM_CHAT_HISTORY_SOURCE, SESSION_HISTORY_SOURCE,
};
use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use zeroize::Zeroizing;

use ah_core::control_plane_wire::UI_CREDENTIAL_CONNECTION_GUI_TOKEN;

/// The history sources the CLI's direct store reads serve.
pub const HISTORY_SOURCES: &[&str] = &[LLM_CHAT_HISTORY_SOURCE, SESSION_HISTORY_SOURCE];

/// The data-access policy from a resolved configuration, untrusted layers only
/// narrowing. A configuration that does not resolve gives the fail-closed
/// policy (`human-access = "step-up"`), with an error logged.
pub fn data_access_policy_from(config: &crate::config::ConfigResult) -> DataAccessPolicy {
    let layers = config.effective.layers();
    let resolved = DataAccessPolicy::from_layers(
        layers
            .iter()
            .map(|layer| (layer.scope.tag.as_str(), layer.scope.tier, &layer.document)),
    );
    match resolved {
        Ok(policy) => {
            for ignored in policy.ignored_relaxations() {
                tracing::warn!(target: "ah_audit", "{ignored}");
            }
            policy
        }
        Err(error) => {
            tracing::error!(
                error = %error,
                "the [data-sources] or [step-up] configuration is invalid; history reads need a \
                 step-up until it is fixed"
            );
            DataAccessPolicy::fail_closed()
        }
    }
}

/// The data-access policy of the current configuration (see
/// [`data_access_policy_from`]); fail-closed when the configuration cannot be
/// loaded at all.
pub fn configured_data_access_policy() -> DataAccessPolicy {
    match crate::config::load_config(None, None, None) {
        Ok(config) => data_access_policy_from(&config),
        Err(error) => {
            tracing::error!(
                error = %format!("{error:#}"),
                "could not load configuration; history reads need a step-up"
            );
            DataAccessPolicy::fail_closed()
        }
    }
}

/// Refuse a direct read of the history store (`ah chat-history list`,
/// `search`, `show`, `export`) when the history needs a step-up for every
/// read. Those commands open the store with its key and bypass the daemon, so
/// they cannot hold or check a step-up grant; the daemon-backed reads (the
/// WebUI, the GUI) can.
pub fn refuse_direct_read_under_step_up(policy: &DataAccessPolicy, command: &str) -> Result<()> {
    let access = policy.combined(HISTORY_SOURCES).human_access;
    if access != HumanAccess::Open {
        bail!(
            "`ah chat-history {command}` reads the history store directly, but your \
             configuration sets human-access = \"{}\", which needs a step-up for every read. Read \
             the history in the WebUI (`ah webui --open`) or the desktop app, which ask for the \
             step-up.",
            access.as_str()
        );
    }
    Ok(())
}

/// A REST client of the local daemon holding a connection-bound GUI token.
///
/// The token (`UI_CREDENTIAL_CONNECTION_GUI_TOKEN`) lives only while
/// `_control`, the control-socket connection that minted it, is open, so a
/// run leaves no live credential behind; a 12-hour GUI token per run would
/// let a script that calls these commands in a loop exhaust the daemon's UI
/// credentials. A step-up grant is bound to the token, so the step-up and the
/// change it authorizes go through the same client.
pub(crate) struct DaemonUiClient {
    base: String,
    token: Zeroizing<String>,
    http: reqwest::Client,
    _control: ah_ipc::BoxedIpcStream,
}

impl DaemonUiClient {
    pub(crate) async fn connect() -> Result<Self> {
        let (base, token, control) =
            crate::webui::cli_ui_credential(UI_CREDENTIAL_CONNECTION_GUI_TOKEN).await?;
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("building the HTTP client")?;
        Ok(Self {
            base,
            token: Zeroizing::new(token),
            http,
            _control: control,
        })
    }

    pub(crate) async fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<(reqwest::StatusCode, Value)> {
        let url = format!("{}{}", self.base, path.trim_start_matches('/'));
        let mut request = self.http.request(method, &url).header(
            "Authorization",
            format!("AhUiToken {}", self.token.as_str()),
        );
        if let Some(body) = body {
            request = request.json(body);
        }
        let response =
            request.send().await.with_context(|| format!("calling the daemon at {path}"))?;
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        let value = serde_json::from_str(&text).unwrap_or(Value::Null);
        Ok((status, value))
    }
}

/// The `detail` of a problem document, or a generic description.
fn problem_detail(body: &Value, status: reqwest::StatusCode) -> String {
    body.get("detail")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| format!("the daemon answered {status}"))
}

fn problem_type(body: &Value) -> &str {
    body.get("type").and_then(Value::as_str).unwrap_or_default()
}

fn step_up_methods(body: &Value) -> Vec<String> {
    body.get("errors")
        .and_then(|errors| errors.get("stepUpMethods"))
        .and_then(Value::as_array)
        .map(|methods| methods.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default()
}

// =============================================================================
// ah audit data-sources
// =============================================================================

/// `ah audit`.
#[derive(Args, Clone, Debug)]
pub struct AuditArgs {
    #[command(subcommand)]
    pub command: AuditCommands,
}

/// Subcommands under `ah audit`.
#[derive(Subcommand, Clone, Debug)]
pub enum AuditCommands {
    /// Show recent reads of history and other data sources, step-ups and
    /// step-up factor changes from the daemon's audit log.
    #[command(name = "data-sources")]
    DataSources(AuditDataSourcesArgs),
}

/// `ah audit data-sources`.
#[derive(Args, Clone, Debug)]
pub struct AuditDataSourcesArgs {
    /// Show at most this many records (1-1000).
    #[arg(long, default_value_t = 50, value_name = "N")]
    pub limit: i64,
    /// Only records at or after this RFC 3339 instant.
    #[arg(long, value_name = "INSTANT")]
    pub since: Option<String>,
    /// Also verify the audit log's hash chain.
    #[arg(long)]
    pub verify: bool,
    /// Output as JSON.
    #[arg(long)]
    pub json: bool,
}

impl AuditArgs {
    pub async fn run(self, global_json: bool) -> Result<()> {
        match self.command {
            AuditCommands::DataSources(mut args) => {
                args.json |= global_json;
                run_audit_data_sources(args, &mut std::io::stdout()).await
            }
        }
    }
}

/// `ah audit data-sources`, writing to `out`.
pub async fn run_audit_data_sources(
    args: AuditDataSourcesArgs,
    out: &mut impl std::io::Write,
) -> Result<()> {
    let mut query = vec![format!("limit={}", args.limit.clamp(1, 1000))];
    if let Some(since) = &args.since {
        chrono::DateTime::parse_from_rfc3339(since)
            .with_context(|| format!("--since {since:?} is not an RFC 3339 instant"))?;
        query.push(format!("since={}", urlencoding(since)));
    }
    if args.verify {
        query.push("verify=true".to_string());
    }
    let client = DaemonUiClient::connect().await?;
    let (status, body) = client
        .request(
            reqwest::Method::GET,
            &format!("api/v1/audit/data-sources?{}", query.join("&")),
            None,
        )
        .await?;
    if !status.is_success() {
        bail!("{}", problem_detail(&body, status));
    }
    if args.json {
        writeln!(out, "{}", serde_json::to_string_pretty(&body)?)?;
        return Ok(());
    }
    write!(out, "{}", render_audit(&body))?;
    Ok(())
}

/// Percent-encode the characters an RFC 3339 instant can carry that a query
/// value must not (`+`, `:`).
fn urlencoding(raw: &str) -> String {
    raw.chars()
        .map(|c| match c {
            '+' => "%2B".to_string(),
            ':' => "%3A".to_string(),
            other => other.to_string(),
        })
        .collect()
}

/// The audit listing as text: one line per record, newest first.
pub fn render_audit(body: &Value) -> String {
    let mut text = String::new();
    let records = body.get("records").and_then(Value::as_array).cloned().unwrap_or_default();
    if records.is_empty() {
        text.push_str("No data-source audit records.\n");
    }
    for record in &records {
        let detail = record.get("detail").cloned().unwrap_or(Value::Null);
        let principal = detail.get("principal").cloned().unwrap_or(Value::Null);
        let who = match (
            principal.get("kind").and_then(Value::as_str),
            principal.get("sessionId").and_then(Value::as_str),
            principal.get("credential").and_then(Value::as_str),
        ) {
            (Some(kind), Some(session), _) => format!("{kind}:{session}"),
            (Some(kind), None, Some(credential)) => format!("{kind}:{credential}"),
            (Some(kind), None, None) => kind.to_string(),
            _ => "-".to_string(),
        };
        let field =
            |name: &str| record.get(name).and_then(Value::as_str).unwrap_or("-").to_string();
        let mut line = format!(
            "{}  {:5}  {:28}  {:26}  {}",
            field("decidedAt"),
            field("decision"),
            field("verb"),
            who,
            field("reason")
        );
        if let Some(resource) = record.get("resource").and_then(Value::as_str) {
            line.push_str(&format!("  {resource}"));
        }
        if field("verb") == "data-source.read" && field("decision") == "allow" {
            let number = |name: &str| detail.get(name).and_then(Value::as_u64).unwrap_or(0);
            line.push_str(&format!(
                "  items={} bytes={} masked={}{}",
                detail.get("itemCount").and_then(Value::as_u64).unwrap_or(0),
                number("bytes"),
                number("masked"),
                if detail.get("maskingLifted").and_then(Value::as_bool).unwrap_or(false) {
                    " unmasked"
                } else {
                    ""
                }
            ));
        }
        if let Some(method) = detail.get("method").and_then(Value::as_str) {
            line.push_str(&format!("  method={method}"));
        }
        // SDS10: an endpoint record names its kind, the operation's shape
        // (literals masked), the approval and the rows and bytes returned.
        if field("verb") == "data-source.endpoint" {
            if let Some(kind) = detail.get("kind").and_then(Value::as_str) {
                line.push_str(&format!("  {kind}"));
            }
            if let Some(shape) = detail.get("shape").and_then(Value::as_str) {
                line.push_str(&format!("  {shape:?}"));
            }
            if let Some(approval) = detail.get("approval").and_then(Value::as_str) {
                line.push_str(&format!("  approval={approval}"));
            }
            for name in ["rows", "bytes"] {
                if let Some(count) = detail.get(name).and_then(Value::as_u64) {
                    line.push_str(&format!("  {name}={count}"));
                }
            }
        }
        // SDS9: a sync record names the account, its adapter and what it
        // wrote.
        if field("verb") == "data-source.sync" {
            for name in ["account", "platform", "status"] {
                if let Some(value) = detail.get(name).and_then(Value::as_str) {
                    line.push_str(&format!("  {name}={value}"));
                }
            }
            if let Some(written) = detail.get("written").and_then(Value::as_u64) {
                line.push_str(&format!("  written={written}"));
            }
        }
        text.push_str(&line);
        text.push('\n');
    }
    if let Some(chain) = body.get("chain") {
        if chain.get("verified").and_then(Value::as_bool) == Some(true) {
            text.push_str("Audit chain: verified.\n");
        } else {
            text.push_str(&format!(
                "Audit chain: BROKEN ({}).\n",
                chain.get("brokenAt").and_then(Value::as_str).unwrap_or("unknown link")
            ));
        }
    }
    text
}

// =============================================================================
// ah chat-history passphrase
// =============================================================================

/// `ah chat-history passphrase`.
#[derive(Args, Clone, Debug)]
pub struct PassphraseArgs {
    #[command(subcommand)]
    pub command: PassphraseCommands,
}

/// Subcommands under `ah chat-history passphrase`.
#[derive(Subcommand, Clone, Debug)]
pub enum PassphraseCommands {
    /// Set or replace the history passphrase, accepted as a step-up when the
    /// history asks for one.
    Set(PassphraseSetArgs),
    /// Remove the history passphrase.
    Clear(PassphraseClearArgs),
    /// Show the step-up methods, the current grant and the read budget.
    Status(PassphraseStatusArgs),
}

/// `ah chat-history passphrase set`.
#[derive(Args, Clone, Debug)]
pub struct PassphraseSetArgs {
    /// Read the new passphrase from this file (first line) instead of the
    /// terminal.
    #[arg(long, value_name = "PATH")]
    pub passphrase_file: Option<PathBuf>,
    /// Read the current passphrase, needed to replace it, from this file.
    #[arg(long, value_name = "PATH")]
    pub current_passphrase_file: Option<PathBuf>,
}

/// `ah chat-history passphrase clear`.
#[derive(Args, Clone, Debug)]
pub struct PassphraseClearArgs {
    /// Read the current passphrase from this file instead of the terminal.
    #[arg(long, value_name = "PATH")]
    pub current_passphrase_file: Option<PathBuf>,
}

/// `ah chat-history passphrase status`.
#[derive(Args, Clone, Debug)]
pub struct PassphraseStatusArgs {
    /// Output as JSON.
    #[arg(long)]
    pub json: bool,
}

impl PassphraseArgs {
    pub async fn run(self, global_json: bool) -> Result<()> {
        match self.command {
            PassphraseCommands::Set(args) => run_passphrase_set(args).await,
            PassphraseCommands::Clear(args) => run_passphrase_clear(args).await,
            PassphraseCommands::Status(mut args) => {
                args.json |= global_json;
                run_passphrase_status(args).await
            }
        }
    }
}

/// Read a passphrase from `file` (its first line) or, without one, from the
/// terminal with echo off (or from standard input when it is not a terminal).
#[allow(clippy::disallowed_methods)] // user-facing prompts and results (specs/Logging-Guidelines.md)
pub(crate) fn read_passphrase(file: Option<&Path>, prompt: &str) -> Result<Zeroizing<String>> {
    if let Some(path) = file {
        let text = Zeroizing::new(
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?,
        );
        let first = text.lines().next().unwrap_or_default();
        return Ok(Zeroizing::new(first.to_string()));
    }
    let stdin = std::io::stdin();
    let interactive = stdin.is_terminal();
    if interactive {
        eprint!("{prompt}: ");
        let _ = std::io::stderr().flush();
    }
    let _echo = interactive.then(EchoOff::new).flatten();
    let mut line = Zeroizing::new(String::new());
    stdin.lock().read_line(&mut line).context("reading the passphrase")?;
    if interactive {
        eprintln!();
    }
    Ok(Zeroizing::new(
        line.trim_end_matches(['\n', '\r']).to_string(),
    ))
}

/// Terminal echo turned off for as long as this lives (Unix).
struct EchoOff {
    #[cfg(unix)]
    saved: libc::termios,
}

impl EchoOff {
    #[cfg(unix)]
    fn new() -> Option<Self> {
        // SAFETY: tcgetattr/tcsetattr on standard input with a zeroed termios
        // the call fills in; failure leaves echo as it was.
        unsafe {
            let mut saved: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(libc::STDIN_FILENO, &mut saved) != 0 {
                return None;
            }
            let mut quiet = saved;
            quiet.c_lflag &= !libc::ECHO;
            if libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &quiet) != 0 {
                return None;
            }
            Some(Self { saved })
        }
    }

    #[cfg(not(unix))]
    fn new() -> Option<Self> {
        None
    }
}

impl Drop for EchoOff {
    fn drop(&mut self) {
        #[cfg(unix)]
        // SAFETY: restores the attributes saved by `new`.
        unsafe {
            libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &self.saved);
        }
    }
}

/// Step up with the current passphrase (or, failing that, the OS prompt) when
/// the daemon asks for one before a factor change.
#[allow(clippy::disallowed_methods)] // user-facing prompts and results (specs/Logging-Guidelines.md)
async fn step_up_for_change(
    client: &DaemonUiClient,
    refusal: &Value,
    current_file: Option<&Path>,
) -> Result<()> {
    let methods = step_up_methods(refusal);
    let body = if methods.iter().any(|m| m == "history-passphrase") {
        let current = read_passphrase(current_file, "Current history passphrase")?;
        json!({ "method": "history-passphrase", "passphrase": current.as_str() })
    } else if methods.iter().any(|m| m == "os-user-presence") {
        eprintln!("Confirm with Touch ID, your login password or Windows Hello on this computer.");
        json!({ "method": "os-user-presence" })
    } else {
        bail!(
            "changing the history passphrase needs a step-up, and the only methods set up \
             ({}) are not available on the command line; step up in the WebUI first",
            if methods.is_empty() {
                "none".to_string()
            } else {
                methods.join(", ")
            }
        );
    };
    let (status, response) = client
        .request(reqwest::Method::POST, "api/v1/auth/step-up", Some(&body))
        .await?;
    if !status.is_success() {
        bail!("step-up refused: {}", problem_detail(&response, status));
    }
    Ok(())
}

/// Run a factor change, stepping up once if the daemon requires it.
async fn change_with_step_up(
    client: &DaemonUiClient,
    method: reqwest::Method,
    path: &str,
    body: Option<&Value>,
    current_file: Option<&Path>,
) -> Result<()> {
    let (status, response) = client.request(method.clone(), path, body).await?;
    if status.is_success() {
        return Ok(());
    }
    if !problem_type(&response).ends_with("/step-up-required") {
        bail!("{}", problem_detail(&response, status));
    }
    step_up_for_change(client, &response, current_file).await?;
    let (status, response) = client.request(method, path, body).await?;
    if !status.is_success() {
        bail!("{}", problem_detail(&response, status));
    }
    Ok(())
}

#[allow(clippy::disallowed_methods)] // user-facing prompts and results (specs/Logging-Guidelines.md)
async fn run_passphrase_set(args: PassphraseSetArgs) -> Result<()> {
    let passphrase = read_passphrase(args.passphrase_file.as_deref(), "New history passphrase")?;
    if args.passphrase_file.is_none() && std::io::stdin().is_terminal() {
        let again = read_passphrase(None, "Repeat the new history passphrase")?;
        if again.as_str() != passphrase.as_str() {
            bail!("the passphrases do not match");
        }
    }
    ah_rest_server::data_access::step_up::validate_passphrase(&passphrase)
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    let client = DaemonUiClient::connect().await?;
    let body = json!({ "passphrase": passphrase.as_str() });
    change_with_step_up(
        &client,
        reqwest::Method::PUT,
        "api/v1/auth/step-up/passphrase",
        Some(&body),
        args.current_passphrase_file.as_deref(),
    )
    .await?;
    eprintln!("History passphrase set.");
    Ok(())
}

#[allow(clippy::disallowed_methods)] // user-facing prompts and results (specs/Logging-Guidelines.md)
async fn run_passphrase_clear(args: PassphraseClearArgs) -> Result<()> {
    let client = DaemonUiClient::connect().await?;
    change_with_step_up(
        &client,
        reqwest::Method::DELETE,
        "api/v1/auth/step-up/passphrase",
        None,
        args.current_passphrase_file.as_deref(),
    )
    .await?;
    eprintln!("History passphrase removed.");
    Ok(())
}

async fn run_passphrase_status(args: PassphraseStatusArgs) -> Result<()> {
    let client = DaemonUiClient::connect().await?;
    let (status, body) = client.request(reqwest::Method::GET, "api/v1/auth/step-up", None).await?;
    if !status.is_success() {
        bail!("{}", problem_detail(&body, status));
    }
    let mut out = std::io::stdout();
    if args.json {
        writeln!(out, "{}", serde_json::to_string_pretty(&body)?)?;
        return Ok(());
    }
    write!(out, "{}", render_step_up_status(&body))?;
    Ok(())
}

/// The step-up status as text.
pub fn render_step_up_status(body: &Value) -> String {
    let mut text = String::new();
    text.push_str(&format!(
        "History human-access: {}\n",
        body.get("humanAccess").and_then(Value::as_str).unwrap_or("-")
    ));
    text.push_str("Step-up methods:\n");
    for method in body.get("methods").and_then(Value::as_array).cloned().unwrap_or_default() {
        let name = method.get("method").and_then(Value::as_str).unwrap_or("-");
        let configured = method.get("configured").and_then(Value::as_bool).unwrap_or(false);
        let usable = method.get("usable").and_then(Value::as_bool).unwrap_or(false);
        let state = match (configured, usable) {
            (false, _) => "not allowed by [step-up] methods",
            (true, true) => "ready",
            (true, false) => "not set up",
        };
        text.push_str(&format!("  {name}: {state}\n"));
    }
    let number = |section: &str, field: &str| {
        body.get(section)
            .and_then(|s| s.get(field))
            .and_then(Value::as_u64)
            .unwrap_or(0)
    };
    text.push_str(&format!(
        "Reads in the last hour (all UIs): {} transcripts, {} snippets, {} bytes\n",
        number("usage", "sessions"),
        number("usage", "snippets"),
        number("usage", "bytes")
    ));
    text.push_str(&format!(
        "Budget per hour: {} transcripts, {} snippets, {} bytes ({} / {} / {} after a step-up)\n",
        number("budget", "sessions"),
        number("budget", "snippets"),
        number("budget", "bytes"),
        number("stepUpBudget", "sessions"),
        number("stepUpBudget", "snippets"),
        number("stepUpBudget", "bytes")
    ));
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_config_types::policy_floor::ConfigScopeTier;

    #[test]
    #[serial_test::parallel(env)]
    fn a_step_up_policy_refuses_direct_store_reads() {
        let open = DataAccessPolicy::default();
        assert!(refuse_direct_read_under_step_up(&open, "show").is_ok());
        let step_up = DataAccessPolicy::from_resolved(&json!({
            "data-sources": {"session-history": {"human-access": "step-up"}}
        }))
        .unwrap();
        let refusal = refuse_direct_read_under_step_up(&step_up, "show").unwrap_err();
        assert!(refusal.to_string().contains("ah webui --open"), "{refusal}");
        assert!(
            refuse_direct_read_under_step_up(&DataAccessPolicy::fail_closed(), "list").is_err()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_policy_is_resolved_from_layers_with_the_repository_only_narrowing() {
        let user = json!({"data-sources": {"llm-chat-history": {"human-access": "step-up"}}});
        let repo = json!({"data-sources": {"llm-chat-history": {"human-access": "open"}}});
        let policy = DataAccessPolicy::from_layers([
            ("user", ConfigScopeTier::Configured, &user),
            ("repo", ConfigScopeTier::Untrusted, &repo),
        ])
        .unwrap();
        assert!(refuse_direct_read_under_step_up(&policy, "list").is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_audit_listing_renders_reads_step_ups_and_the_chain() {
        let body = json!({
            "records": [
                {
                    "seq": 3, "decidedAt": "2026-10-21T10:00:02+00:00", "verb": "data-source.read",
                    "decision": "allow", "reason": "step-up-grant",
                    "resource": "chat-history/sessions/s-1",
                    "detail": {"principal": {"kind": "human-ui", "credential": "0a1b2c3d4e5f6071"},
                               "itemCount": 1, "bytes": 512, "masked": 0, "maskingLifted": true}
                },
                {
                    "seq": 2, "decidedAt": "2026-10-21T10:00:01+00:00", "verb": "data-source.step-up",
                    "decision": "allow", "reason": "granted",
                    "detail": {"principal": {"kind": "human-ui", "credential": "0a1b2c3d4e5f6071"},
                               "method": "history-passphrase"}
                }
            ],
            "chain": {"verified": true}
        });
        let text = render_audit(&body);
        assert!(text.contains("data-source.read"));
        assert!(text.contains("human-ui:0a1b2c3d4e5f6071"));
        assert!(text.contains("items=1 bytes=512 masked=0 unmasked"));
        assert!(text.contains("method=history-passphrase"));
        assert!(text.ends_with("Audit chain: verified.\n"));
        assert_eq!(
            render_audit(&json!({"records": []})),
            "No data-source audit records.\n"
        );
    }

    /// SDS10: an endpoint record shows its kind, the operation's shape, the
    /// approval and the counts.
    #[test]
    #[serial_test::parallel(env)]
    fn the_audit_listing_renders_endpoint_records() {
        let body = json!({
            "records": [{
                "seq": 9, "decidedAt": "2026-10-24T10:00:00+00:00", "verb": "data-source.endpoint",
                "decision": "deny", "reason": "approval-timed-out",
                "resource": "endpoint:analytics-db",
                "detail": {"principal": {"kind": "agent-session", "sessionId": "s-9"},
                           "kind": "operation", "shape": "SELECT * FROM t WHERE id = ?",
                           "approval": "timed-out", "rows": 3, "bytes": 120}
            }],
            "chain": {"verified": true}
        });
        let text = render_audit(&body);
        assert!(text.contains("agent-session:s-9"), "{text}");
        assert!(
            text.contains("endpoint:analytics-db  operation  \"SELECT * FROM t WHERE id = ?\""),
            "{text}"
        );
        assert!(
            text.contains("approval=timed-out  rows=3  bytes=120"),
            "{text}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_step_up_status_names_each_method_state() {
        let body = json!({
            "humanAccess": "step-up",
            "methods": [
                {"method": "os-user-presence", "configured": true, "usable": false},
                {"method": "passkey", "configured": false, "usable": false},
                {"method": "history-passphrase", "configured": true, "usable": true}
            ],
            "usage": {"sessions": 1, "snippets": 2, "bytes": 3},
            "budget": {"sessions": 30, "snippets": 1000, "bytes": 4194304},
            "stepUpBudget": {"sessions": 300, "snippets": 10000, "bytes": 41943040}
        });
        let text = render_step_up_status(&body);
        assert!(text.contains("os-user-presence: not set up"));
        assert!(text.contains("passkey: not allowed by [step-up] methods"));
        assert!(text.contains("history-passphrase: ready"));
        assert!(text.contains("1 transcripts, 2 snippets, 3 bytes"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn passphrase_files_yield_their_first_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p");
        std::fs::write(&path, "correct horse battery\nsecond line\n").unwrap();
        assert_eq!(
            read_passphrase(Some(&path), "x").unwrap().as_str(),
            "correct horse battery"
        );
    }
}
