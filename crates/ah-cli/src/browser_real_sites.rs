// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
#![allow(clippy::disallowed_methods)] // CLI command: prints its summary for the operator.

//! `ah browser real-sites`: the live real-site suite (BRW-AREQ1 in
//! `specs/Browser-Automation/Browser-Command.md`, § The real-site suite).
//!
//! The suite runs a read-only flow (start page, a GET search, N result
//! pages) against each site of an operator-written suite file, through
//! `ah browser run-script` on a persistent profile of its own per site, and
//! classifies each site as `pass`, `challenge` or `block` (or `error` when
//! the flow could not be judged). It writes a per-site report that holds no
//! page content: HTTP statuses, timings, fixed reason tokens and counts.
//!
//! Guard rails, each enforced here rather than left to the operator:
//!
//! - The suite file comes from the user's configuration only
//!   ([`suite_candidates`]); there is no repository default, and a file
//!   inside a git work tree is refused.
//! - It never runs in CI (`CI` set) or inside an agent session.
//! - Each site's profile gets a `siteModes` block whose default is
//!   `read-only` and whose own entry is the site's configured mode, so the
//!   Electron host refuses any unsafe request the pages send (defence in
//!   depth: the flow itself only ever navigates with GET).
//! - A blocked site is retried at most `retries` times (default 1), a
//!   challenged one never.

use std::collections::BTreeSet;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use agent_browser_profiles::{METADATA_FILE_NAME, ProfileMetadata, SITE_MODES_KEY, SitePolicy};
use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Utc};
use clap::Args;
use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;
use wait_timeout::ChildExt;

/// The suite file's name, in each directory of [`suite_candidates`].
pub const SUITE_FILE_NAME: &str = "browser-real-sites.toml";

/// Prefix of the per-site profile names (`real-sites-<id>`).
pub const PROFILE_PREFIX: &str = "real-sites-";

/// Exit status when a site's outcome is `error` (the report is still written).
pub const EXIT_SITE_ERROR: i32 = 3;

/// The flow script; [`flow_script`] appends the call with the site's config.
const FLOW_SCRIPT: &str = include_str!("browser_real_sites_flow.js");

const DEFAULT_RETRIES: u32 = 1;
const MAX_RETRIES: u32 = 3;
const DEFAULT_TIMEOUT_SECS: u64 = 300;
const MIN_TIMEOUT_SECS: u64 = 10;
const MAX_TIMEOUT_SECS: u64 = 1800;
const DEFAULT_RESULTS: u32 = 3;
const MAX_RESULTS: u32 = 10;
const DEFAULT_MIN_DELAY_MS: u64 = 4_000;
const DEFAULT_MAX_DELAY_MS: u64 = 12_000;
const DEFAULT_RETRY_DELAY_MS: u64 = 60_000;
const MAX_DELAY_MS: u64 = 600_000;
const DEFAULT_SETTLE_MS: u64 = 1_500;
const STEP_TIMEOUT_MS: u64 = 45_000;
/// Time past a site's own timeout before the run-script child is killed.
const CHILD_GRACE: Duration = Duration::from_secs(30);

// ---------------------------------------------------------------------------
// The suite file
// ---------------------------------------------------------------------------

/// The class of a site, as BRW-AREQ1 names them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SiteClass {
    DealerShop,
    Classifieds,
    ServerAuction,
}

/// The mode the site's profile entry gets. `operator-only` is not offered:
/// the suite would load a site agents may not use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FlowMode {
    Agent,
    ReadOnly,
}

impl FlowMode {
    fn as_site_mode(self) -> &'static str {
        match self {
            FlowMode::Agent => "agent",
            FlowMode::ReadOnly => "read-only",
        }
    }
}

/// `[defaults]` of the suite file: values a site may override.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SuiteDefaults {
    pub retries: Option<u32>,
    pub timeout_secs: Option<u64>,
    pub results: Option<u32>,
    pub query: Option<String>,
}

/// `[pacing]` of the suite file.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SuitePacing {
    /// Shortest pause between two page loads (and between sites).
    pub min_delay_ms: Option<u64>,
    /// Longest pause; each pause is uniform in `[min, max]`.
    pub max_delay_ms: Option<u64>,
    /// Pause before a retry of a blocked site; jittered up to +50%.
    pub retry_delay_ms: Option<u64>,
    /// Wait after a page's DOM is ready before it is read.
    pub settle_ms: Option<u64>,
}

/// One `[[sites]]` entry.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SiteEntry {
    /// The operator's label; names the profile and the report file.
    pub id: String,
    pub class: SiteClass,
    pub start_url: String,
    pub mode: FlowMode,
    /// The host the site-mode entry names (default: the start URL's host
    /// without a leading `www.`). Result links must be on it.
    pub site: Option<String>,
    pub query: Option<String>,
    /// A search URL with `{query}` where the URL-encoded query goes. Without
    /// it the start page's first GET search form is used.
    pub search_url: Option<String>,
    pub results: Option<u32>,
    /// A JavaScript regular expression the path and query of a result link
    /// must match.
    pub result_link_pattern: Option<String>,
    /// A CSS selector for result links (default `a[href]`).
    pub result_link_selector: Option<String>,
    pub retries: Option<u32>,
    pub timeout_secs: Option<u64>,
}

/// The suite file as written.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SuiteFile {
    #[serde(default)]
    pub defaults: SuiteDefaults,
    #[serde(default)]
    pub pacing: SuitePacing,
    #[serde(default)]
    pub sites: Vec<SiteEntry>,
}

/// Pacing, resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Pacing {
    pub min_delay_ms: u64,
    pub max_delay_ms: u64,
    pub retry_delay_ms: u64,
    pub settle_ms: u64,
}

impl Pacing {
    fn delay(&self) -> Duration {
        let ms = rand::thread_rng().gen_range(self.min_delay_ms..=self.max_delay_ms);
        Duration::from_millis(ms)
    }

    fn retry_delay(&self) -> Duration {
        let jitter = rand::thread_rng().gen_range(0..=self.retry_delay_ms / 2);
        Duration::from_millis(self.retry_delay_ms + jitter)
    }
}

/// One site, validated and with its defaults applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SitePlan {
    pub id: String,
    pub class: SiteClass,
    pub start_url: Url,
    pub mode: FlowMode,
    /// The normalized site host.
    pub site: String,
    pub query: String,
    pub search_url: Option<String>,
    pub results: u32,
    pub result_link_pattern: Option<String>,
    pub result_link_selector: Option<String>,
    pub retries: u32,
    pub timeout_secs: u64,
}

impl SitePlan {
    /// The profile the site's flow drives.
    pub fn profile_name(&self) -> String {
        format!("{PROFILE_PREFIX}{}", self.id)
    }
}

/// A validated suite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suite {
    pub pacing: Pacing,
    pub sites: Vec<SitePlan>,
}

fn host_within(host: &str, site: &str) -> bool {
    host == site || host.strip_suffix(site).is_some_and(|rest| rest.ends_with('.'))
}

fn validate_id(id: &str) -> Result<()> {
    let ok = !id.is_empty()
        && id.len() <= 40
        && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !id.starts_with('-');
    if !ok {
        bail!("site id {id:?} must be 1-40 characters of a-z, 0-9 and '-', not starting with '-'");
    }
    Ok(())
}

fn http_url(raw: &str, what: &str) -> Result<Url> {
    let url = Url::parse(raw).with_context(|| format!("{what} {raw:?} is not a URL"))?;
    if !matches!(url.scheme(), "http" | "https") {
        bail!("{what} {raw:?} must be http or https");
    }
    if url.host_str().is_none() {
        bail!("{what} {raw:?} has no host");
    }
    Ok(url)
}

fn url_host(url: &Url) -> Result<String> {
    agent_browser_profiles::site_modes::normalize_site(url.host_str().unwrap_or_default())
        .map(|host| host.as_str().to_string())
        .map_err(|err| anyhow!("{url}: {err}"))
}

impl SuiteFile {
    /// Parse a suite file's text.
    pub fn parse(text: &str) -> Result<Self> {
        toml::from_str(text).context("the suite file is not valid")
    }

    /// Check every entry and apply the defaults.
    pub fn validate(self) -> Result<Suite> {
        let min_delay_ms = self.pacing.min_delay_ms.unwrap_or(DEFAULT_MIN_DELAY_MS);
        let max_delay_ms =
            self.pacing.max_delay_ms.unwrap_or(DEFAULT_MAX_DELAY_MS.max(min_delay_ms));
        if min_delay_ms > max_delay_ms || max_delay_ms > MAX_DELAY_MS {
            bail!(
                "pacing: min_delay_ms ({min_delay_ms}) must not exceed max_delay_ms \
                 ({max_delay_ms}), which must not exceed {MAX_DELAY_MS}"
            );
        }
        let retry_delay_ms = self.pacing.retry_delay_ms.unwrap_or(DEFAULT_RETRY_DELAY_MS);
        let settle_ms = self.pacing.settle_ms.unwrap_or(DEFAULT_SETTLE_MS);
        if retry_delay_ms > MAX_DELAY_MS || settle_ms > MAX_DELAY_MS {
            bail!("pacing: retry_delay_ms and settle_ms must not exceed {MAX_DELAY_MS}");
        }
        if self.sites.is_empty() {
            bail!("the suite file lists no [[sites]]");
        }
        let mut seen = BTreeSet::new();
        let mut sites = Vec::with_capacity(self.sites.len());
        for entry in self.sites {
            let id = entry.id.clone();
            let plan =
                Self::plan_site(&self.defaults, entry).with_context(|| format!("site {id:?}"))?;
            if !seen.insert(plan.id.clone()) {
                bail!("site id {:?} appears twice", plan.id);
            }
            sites.push(plan);
        }
        Ok(Suite {
            pacing: Pacing {
                min_delay_ms,
                max_delay_ms,
                retry_delay_ms,
                settle_ms,
            },
            sites,
        })
    }

    fn plan_site(defaults: &SuiteDefaults, entry: SiteEntry) -> Result<SitePlan> {
        validate_id(&entry.id)?;
        let start_url = http_url(&entry.start_url, "start_url")?;
        let start_host = url_host(&start_url)?;
        let site = match &entry.site {
            Some(raw) => agent_browser_profiles::site_modes::normalize_site(raw)
                .map(|host| host.as_str().to_string())
                .map_err(|err| anyhow!("site: {err}"))?,
            None => start_host.strip_prefix("www.").unwrap_or(&start_host).to_string(),
        };
        if !host_within(&start_host, &site) {
            bail!("start_url's host {start_host} is not on site {site}");
        }
        let query = entry
            .query
            .or_else(|| defaults.query.clone())
            .map(|q| q.trim().to_string())
            .filter(|q| !q.is_empty())
            .ok_or_else(|| anyhow!("no query (set `query` on the site or in [defaults])"))?;
        if let Some(template) = &entry.search_url {
            if template.matches("{query}").count() != 1 {
                bail!("search_url must contain {{query}} exactly once");
            }
            let sample = http_url(&template.replace("{query}", "q"), "search_url")?;
            let host = url_host(&sample)?;
            if !host_within(&host, &site) {
                bail!("search_url's host {host} is not on site {site}");
            }
        }
        if let Some(pattern) = &entry.result_link_pattern {
            regex::Regex::new(pattern)
                .with_context(|| format!("result_link_pattern {pattern:?} is not a regex"))?;
        }
        let results = entry.results.or(defaults.results).unwrap_or(DEFAULT_RESULTS);
        if results == 0 || results > MAX_RESULTS {
            bail!("results must be between 1 and {MAX_RESULTS}");
        }
        let retries = entry.retries.or(defaults.retries).unwrap_or(DEFAULT_RETRIES);
        if retries > MAX_RETRIES {
            bail!("retries must be at most {MAX_RETRIES}: a blocked site is not retried harder");
        }
        let timeout_secs =
            entry.timeout_secs.or(defaults.timeout_secs).unwrap_or(DEFAULT_TIMEOUT_SECS);
        if !(MIN_TIMEOUT_SECS..=MAX_TIMEOUT_SECS).contains(&timeout_secs) {
            bail!("timeout_secs must be between {MIN_TIMEOUT_SECS} and {MAX_TIMEOUT_SECS}");
        }
        Ok(SitePlan {
            id: entry.id,
            class: entry.class,
            start_url,
            mode: entry.mode,
            site,
            query,
            search_url: entry.search_url,
            results,
            result_link_pattern: entry.result_link_pattern,
            result_link_selector: entry.result_link_selector,
            retries,
            timeout_secs,
        })
    }
}

// ---------------------------------------------------------------------------
// Where the suite file and the reports live
// ---------------------------------------------------------------------------

/// The paths the suite file is looked up at, in order; the first that exists
/// is used. All are user configuration, never the repository:
///
/// 1. `$AH_HOME/browser-real-sites.toml` when `AH_HOME` is set (and then
///    only that, as `AH_HOME` relocates the whole user configuration);
/// 2. beside the user configuration file (`config-core`'s
///    `resolve_user_config_path`: `AH_USER_CONFIG_LOCATION`, the system
///    file's `user-config-location`, else the platform default, which on
///    macOS is `~/Library/Application Support/agent-harbor/`);
/// 3. `$XDG_CONFIG_HOME/agent-harbor/` (or `~/.config/agent-harbor/`), for a
///    macOS user whose configuration lives in the XDG location.
pub fn suite_candidates(
    ah_home: Option<&Path>,
    user_config: &Path,
    xdg_config: &Path,
) -> Vec<PathBuf> {
    if let Some(home) = ah_home {
        return vec![home.join(SUITE_FILE_NAME)];
    }
    let mut out: Vec<PathBuf> = Vec::new();
    for config in [user_config, xdg_config] {
        if let Some(dir) = config.parent() {
            let candidate = dir.join(SUITE_FILE_NAME);
            if !out.contains(&candidate) {
                out.push(candidate);
            }
        }
    }
    out
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// [`suite_candidates`] for this process's environment.
pub fn suite_candidates_from_env() -> Vec<PathBuf> {
    let user_config =
        config_core::paths::resolve_user_config_path(&config_core::paths::system_config_path());
    suite_candidates(
        env_path("AH_HOME").as_deref(),
        &user_config,
        &config_core::paths::xdg_user_config_path(),
    )
}

/// The git work tree `path` is inside, if any (an ancestor holding `.git`).
///
/// `path` need not exist (a report directory is created after this check).
/// It is made absolute against the current directory first, so a relative
/// `--output-dir` given from a subdirectory of a repository is seen as inside
/// it, and its deepest existing ancestor is resolved through symbolic links,
/// so a link that points into a repository is seen too.
pub fn enclosing_git_work_tree(path: &Path) -> Option<PathBuf> {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let resolved = absolute
        .ancestors()
        .find_map(|existing| {
            let real = existing.canonicalize().ok()?;
            let rest = absolute.strip_prefix(existing).ok()?;
            Some(real.join(rest))
        })
        .unwrap_or(absolute);
    resolved
        .ancestors()
        .find(|dir| dir.join(".git").exists())
        .map(Path::to_path_buf)
}

/// Find the suite file, or say where it was looked for.
pub fn find_suite_file(candidates: &[PathBuf]) -> Result<PathBuf> {
    let Some(found) = candidates.iter().find(|p| p.is_file()) else {
        let list = candidates
            .iter()
            .map(|p| format!("  {}", p.display()))
            .collect::<Vec<_>>()
            .join("\n");
        bail!(
            "no real-site suite file found. The suite reads its site list from the user's \
             configuration only, never from the repository; write one at the first of:\n{list}\n\
             (format: specs/Browser-Automation/Browser-Command.md § The real-site suite)"
        );
    };
    if let Some(tree) = enclosing_git_work_tree(found) {
        bail!(
            "refusing the suite file {}: it is inside the git work tree {}; the site list \
             belongs in the user's configuration, not in a repository",
            found.display(),
            tree.display()
        );
    }
    Ok(found.clone())
}

/// Why the suite must not run in this environment, if it must not.
pub fn refusal_reason(env: impl Fn(&str) -> Option<String>) -> Option<String> {
    for name in ["CI", "GITHUB_ACTIONS"] {
        if env(name).is_some_and(|v| !v.is_empty()) {
            return Some(format!(
                "refusing to run: {name} is set. The real-site suite loads live third-party \
                 sites and never runs in CI; run it by hand or from the operator's own schedule"
            ));
        }
    }
    None
}

/// The default report directory of a run started at `started`.
pub fn default_report_dir(started: DateTime<Utc>) -> Result<PathBuf> {
    let base = match env_path("AH_HOME") {
        Some(home) => home,
        None => ah_core::user_home::resolve_effective_local_data_dir()
            .ok_or_else(|| anyhow!("no home directory to put the report in; pass --output-dir"))?
            .join("agent-harbor"),
    };
    Ok(base
        .join("browser-real-sites")
        .join("reports")
        .join(started.format("%Y%m%dT%H%M%SZ").to_string()))
}

// ---------------------------------------------------------------------------
// Profiles
// ---------------------------------------------------------------------------

/// The `siteModes` block of a site's profile: `read-only` everywhere but the
/// site itself, which gets the configured mode.
pub fn profile_site_modes(plan: &SitePlan) -> Value {
    json!({
        "default": "read-only",
        "sites": [{
            "site": plan.site,
            "mode": plan.mode.as_site_mode(),
            "note": "ah browser real-sites",
        }],
    })
}

/// Create (or update the site modes of) the site's persistent profile under
/// `base_dir`. Other metadata, and the profile's cookies, are kept.
pub fn prepare_profile(base_dir: &Path, plan: &SitePlan) -> Result<String> {
    let name = plan.profile_name();
    agent_browser_profiles::validate_profile_name(&name)?;
    let dir = base_dir.join(&name);
    fs::create_dir_all(dir.join("browsers").join("chromium"))
        .with_context(|| format!("creating the profile {}", dir.display()))?;
    let metadata_path = dir.join(METADATA_FILE_NAME);
    let mut metadata = if metadata_path.exists() {
        ProfileMetadata::read_from(&metadata_path)?
    } else {
        ProfileMetadata {
            profile_name: name.clone(),
            description: Some("Profile of one site of the ah browser real-sites suite".into()),
            created_by: vec!["ah-cli".into(), "browser real-sites".into()],
            ..ProfileMetadata::default()
        }
    };
    let modes = profile_site_modes(plan);
    SitePolicy::from_config(Some(&modes)).map_err(|err| anyhow!("siteModes: {err}"))?;
    metadata.extra.insert(SITE_MODES_KEY.to_string(), modes);
    metadata.updated_at = Utc::now();
    metadata.write_to(&metadata_path)?;
    Ok(name)
}

// ---------------------------------------------------------------------------
// Running and classifying
// ---------------------------------------------------------------------------

/// A site's outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    Pass,
    Challenge,
    Block,
    /// The flow could not be judged (a timeout, no search form, a script
    /// failure); see `reason`.
    Error,
}

impl Outcome {
    fn parse(raw: &str) -> Self {
        match raw {
            "pass" => Outcome::Pass,
            "challenge" => Outcome::Challenge,
            "block" => Outcome::Block,
            _ => Outcome::Error,
        }
    }

    /// Whether another attempt may be made after this outcome. A challenge
    /// is reported, never pushed through again.
    pub fn retryable(self) -> bool {
        matches!(self, Outcome::Block | Outcome::Error)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Pass => "pass",
            Outcome::Challenge => "challenge",
            Outcome::Block => "block",
            Outcome::Error => "error",
        }
    }
}

/// One attempt at a site's flow.
#[derive(Debug, Clone, Serialize)]
pub struct AttemptReport {
    pub attempt: u32,
    pub started_at: DateTime<Utc>,
    pub wall_ms: u64,
    pub outcome: Outcome,
    pub reason: Option<String>,
    /// The `ah browser run-script` exit status.
    pub exit_code: Option<i32>,
    /// The envelope's or the flow's error code (`TIMEOUT`, ...), never a message.
    pub error_code: Option<String>,
    /// Each page load: `kind` (start, search, result), `status`, `ms` and
    /// counts only.
    pub steps: Vec<Value>,
    pub results_found: u64,
    pub results_opened: u64,
}

/// A site's report.
#[derive(Debug, Clone, Serialize)]
pub struct SiteReport {
    pub id: String,
    pub class: SiteClass,
    pub mode: FlowMode,
    pub site: String,
    pub profile: String,
    pub outcome: Outcome,
    pub reason: Option<String>,
    pub retries_allowed: u32,
    pub attempts: Vec<AttemptReport>,
    pub started_at: DateTime<Utc>,
    pub wall_ms: u64,
}

/// Run `attempt` until it is not retryable or `retries` retries are used.
/// `pause` runs before each retry. The last attempt's outcome is the site's.
pub fn run_with_retries(
    retries: u32,
    mut attempt: impl FnMut(u32) -> AttemptReport,
    mut pause: impl FnMut(),
) -> Vec<AttemptReport> {
    let mut attempts = Vec::new();
    for number in 1..=retries + 1 {
        if number > 1 {
            pause();
        }
        let report = attempt(number);
        let retry = report.outcome.retryable();
        attempts.push(report);
        if !retry {
            break;
        }
    }
    attempts
}

/// Keep only the fields of a flow step that the report may hold.
fn sanitize_step(step: &Value) -> Value {
    let mut out = serde_json::Map::new();
    for key in [
        "kind",
        "via",
        "index",
        "status",
        "ms",
        "title_chars",
        "consent_overlay",
        "error_code",
        "net_error",
    ] {
        if let Some(value) = step.get(key) {
            let allowed = match value {
                Value::String(s) => {
                    s.len() <= 64
                        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
                }
                Value::Number(_) | Value::Bool(_) | Value::Null => true,
                _ => false,
            };
            if allowed {
                out.insert(key.to_string(), value.clone());
            }
        }
    }
    Value::Object(out)
}

fn token(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|s| {
            s.len() <= 64 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        })
        .map(str::to_string)
}

/// Turn a run-script result into an attempt report.
pub fn attempt_from_envelope(
    attempt: u32,
    started_at: DateTime<Utc>,
    wall: Duration,
    exit_code: Option<i32>,
    envelope: Option<&Value>,
) -> AttemptReport {
    let mut report = AttemptReport {
        attempt,
        started_at,
        wall_ms: u64::try_from(wall.as_millis()).unwrap_or(u64::MAX),
        outcome: Outcome::Error,
        reason: None,
        exit_code,
        error_code: None,
        steps: Vec::new(),
        results_found: 0,
        results_opened: 0,
    };
    let payload = envelope.map(|e| &e["result"]["payload"]).filter(|p| p.is_object());
    match (exit_code, payload) {
        (Some(0), Some(payload)) => {
            report.outcome = Outcome::parse(payload["outcome"].as_str().unwrap_or_default());
            report.reason = token(&payload["reason"]);
            report.error_code = token(&payload["error_code"]);
            report.steps = payload["steps"]
                .as_array()
                .map(|steps| steps.iter().map(sanitize_step).collect())
                .unwrap_or_default();
            report.results_found = payload["results_found"].as_u64().unwrap_or(0);
            report.results_opened = payload["results_opened"].as_u64().unwrap_or(0);
        }
        (Some(124), _) => report.reason = Some("timeout".into()),
        _ => {
            report.error_code = envelope.and_then(|e| token(&e["error"]["code"]));
            report.reason = Some(match report.error_code.as_deref() {
                Some("SITE_MODE_REFUSED") => "site_mode_refused".into(),
                Some(_) => "run_failed".into(),
                None if exit_code.is_none() => "killed".into(),
                None => "no_envelope".into(),
            });
        }
    }
    report
}

/// The flow script for one site.
pub fn flow_script(plan: &SitePlan, pacing: &Pacing) -> Result<String> {
    let cfg = json!({
        "start_url": plan.start_url.as_str(),
        "site": plan.site,
        "query": plan.query,
        "search_url": plan.search_url,
        "results": plan.results,
        "result_link_pattern": plan.result_link_pattern,
        "result_link_selector": plan.result_link_selector,
        "min_delay_ms": pacing.min_delay_ms,
        "max_delay_ms": pacing.max_delay_ms,
        "settle_ms": pacing.settle_ms,
        "step_timeout_ms": STEP_TIMEOUT_MS.min(plan.timeout_secs * 1000),
    });
    Ok(format!(
        "{FLOW_SCRIPT}\nreturn await globalThis.ahRealSiteFlow(Object.freeze({}));\n",
        serde_json::to_string(&cfg)?
    ))
}

/// Runs one attempt as an `ah browser run-script` child of `ah_exe`.
struct ChildRunner {
    ah_exe: PathBuf,
}

impl ChildRunner {
    fn base_command(&self) -> Command {
        let mut cmd = Command::new(&self.ah_exe);
        cmd.env_remove("AH_BROWSER_INSTANCE");
        cmd
    }

    fn run_attempt(
        &self,
        plan: &SitePlan,
        profile: &str,
        script: &str,
        attempt: u32,
    ) -> AttemptReport {
        let started_at = Utc::now();
        let started = Instant::now();
        let artifacts = tempfile::tempdir().ok();
        let mut cmd = self.base_command();
        cmd.args([
            "browser",
            "run-script",
            "--profile",
            profile,
            "--new",
            "--json",
            "--timeout",
        ])
        .arg(plan.timeout_secs.to_string());
        if let Some(dir) = &artifacts {
            cmd.arg("--output-dir").arg(dir.path());
        }
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let outcome = (|| -> Result<(Option<i32>, Vec<u8>)> {
            let mut child = cmd.spawn().context("starting ah browser run-script")?;
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(script.as_bytes())?;
            }
            // Drain both pipes so a chatty child never blocks on a full pipe.
            // stderr is discarded: it can quote page URLs.
            let mut stdout = child.stdout.take().ok_or_else(|| anyhow!("no stdout"))?;
            let mut stderr = child.stderr.take().ok_or_else(|| anyhow!("no stderr"))?;
            let out_reader = std::thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = stdout.read_to_end(&mut buf);
                buf
            });
            let err_reader = std::thread::spawn(move || {
                let _ = std::io::copy(&mut stderr, &mut std::io::sink());
            });
            let limit = Duration::from_secs(plan.timeout_secs) + CHILD_GRACE;
            let status = match child.wait_timeout(limit)? {
                Some(status) => status.code(),
                None => {
                    // Our own child, by handle: never a kill by name.
                    let _ = child.kill();
                    let _ = child.wait();
                    None
                }
            };
            let stdout = out_reader.join().unwrap_or_default();
            let _ = err_reader.join();
            Ok((status, stdout))
        })();
        let wall = started.elapsed();
        let report = match outcome {
            Ok((code, stdout)) => {
                let envelope: Option<Value> = serde_json::from_slice(&stdout).ok();
                attempt_from_envelope(attempt, started_at, wall, code, envelope.as_ref())
            }
            Err(_) => {
                let mut report = attempt_from_envelope(attempt, started_at, wall, None, None);
                report.reason = Some("spawn_failed".into());
                report
            }
        };
        self.kill_profile_instances(profile);
        report
    }

    /// Stop the instances of the suite's own profile that the attempt left.
    fn kill_profile_instances(&self, profile: &str) {
        let Ok(registry) =
            ah_automation_sessions::Registry::open(ah_automation_sessions::EntityKind::Browser)
        else {
            return;
        };
        let Ok(entities) = registry.list() else {
            return;
        };
        for entity in entities.into_iter().filter(|e| e.profile == profile) {
            let _ = self
                .base_command()
                .args(["browser", "instance", "kill", &entity.id])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

// ---------------------------------------------------------------------------
// The report
// ---------------------------------------------------------------------------

/// The whole run.
#[derive(Debug, Clone, Serialize)]
pub struct SuiteReport {
    pub started_at: DateTime<Utc>,
    pub finished_at: DateTime<Utc>,
    pub suite_file: PathBuf,
    pub pacing: Pacing,
    pub sites: Vec<SiteReport>,
}

impl SuiteReport {
    /// One line per site.
    pub fn summary(&self) -> String {
        let mut text = format!(
            "ah browser real-sites: {} site(s), started {}\n",
            self.sites.len(),
            self.started_at.to_rfc3339()
        );
        for site in &self.sites {
            let statuses: Vec<String> = site
                .attempts
                .last()
                .map(|a| {
                    a.steps
                        .iter()
                        .map(|s| {
                            format!(
                                "{}={}",
                                s["kind"].as_str().unwrap_or("?"),
                                s["status"]
                                    .as_u64()
                                    .map(|v| v.to_string())
                                    .unwrap_or_else(|| "-".into())
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            text.push_str(&format!(
                "{:<20} {:<14} {:<9} {:<20} attempts {} ({:.1}s)  {}\n",
                site.id,
                serde_json::to_value(site.class)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_string))
                    .unwrap_or_default(),
                site.outcome.as_str(),
                site.reason.as_deref().unwrap_or("-"),
                site.attempts.len(),
                site.wall_ms as f64 / 1000.0,
                statuses.join(" "),
            ));
        }
        text
    }

    /// Write `report.json`, `summary.txt` and `sites/<id>.json` into `dir`.
    pub fn write(&self, dir: &Path) -> Result<()> {
        fs::create_dir_all(dir.join("sites"))
            .with_context(|| format!("creating {}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        }
        for site in &self.sites {
            let path = dir.join("sites").join(format!("{}.json", site.id));
            fs::write(&path, serde_json::to_string_pretty(site)? + "\n")
                .with_context(|| format!("writing {}", path.display()))?;
        }
        fs::write(
            dir.join("report.json"),
            serde_json::to_string_pretty(self)? + "\n",
        )?;
        fs::write(dir.join("summary.txt"), self.summary())?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// The command
// ---------------------------------------------------------------------------

/// `ah browser real-sites`.
#[derive(Debug, Clone, Args)]
pub struct RealSitesArgs {
    /// Directory for the report (default: under the user's data directory,
    /// or `$AH_HOME/browser-real-sites/reports/<time>`)
    #[arg(long, value_name = "DIR")]
    pub output_dir: Option<PathBuf>,

    /// Only the site with this id (repeatable)
    #[arg(long = "site", value_name = "ID")]
    pub sites: Vec<String>,

    /// Print the report as JSON instead of the summary
    #[arg(long)]
    pub json: bool,
}

impl RealSitesArgs {
    pub async fn run(self, global_json: bool) -> Result<()> {
        let json = self.json || global_json;
        let report = tokio::task::spawn_blocking(move || self.run_blocking())
            .await
            .context("the real-site suite stopped")??;
        let (report, dir) = report;
        if json {
            println!("{}", serde_json::to_string_pretty(&report)?);
        } else {
            print!("{}", report.summary());
        }
        eprintln!("report: {}", dir.display());
        if report.sites.iter().any(|s| s.outcome == Outcome::Error) {
            std::process::exit(EXIT_SITE_ERROR);
        }
        Ok(())
    }

    fn run_blocking(self) -> Result<(SuiteReport, PathBuf)> {
        if let Some(reason) = refusal_reason(|name| std::env::var(name).ok()) {
            bail!(reason);
        }
        if crate::history_cmd::client::session_credentials_from_env()?.is_some() {
            bail!(
                "refusing to run inside an agent session: the real-site suite is the operator's, \
                 run from a terminal"
            );
        }
        let suite_file = find_suite_file(&suite_candidates_from_env())?;
        let text = fs::read_to_string(&suite_file)
            .with_context(|| format!("reading {}", suite_file.display()))?;
        let mut suite = SuiteFile::parse(&text)
            .and_then(SuiteFile::validate)
            .with_context(|| format!("in {}", suite_file.display()))?;
        if !self.sites.is_empty() {
            for wanted in &self.sites {
                if !suite.sites.iter().any(|s| &s.id == wanted) {
                    bail!("--site {wanted}: no such site in {}", suite_file.display());
                }
            }
            suite.sites.retain(|s| self.sites.contains(&s.id));
        }
        let started_at = Utc::now();
        let dir = match self.output_dir {
            Some(dir) => dir,
            None => default_report_dir(started_at)?,
        };
        if let Some(tree) = enclosing_git_work_tree(&dir) {
            bail!(
                "refusing the report directory {}: it is inside the git work tree {}",
                dir.display(),
                tree.display()
            );
        }
        let base_dir = agent_browser_profiles::resolve_base_dir()?;
        let runner = ChildRunner {
            ah_exe: std::env::current_exe().context("locating the ah binary")?,
        };
        let mut sites = Vec::with_capacity(suite.sites.len());
        for (index, plan) in suite.sites.iter().enumerate() {
            if index > 0 {
                std::thread::sleep(suite.pacing.delay());
            }
            sites.push(run_site(&runner, &base_dir, plan, &suite.pacing)?);
        }
        let report = SuiteReport {
            started_at,
            finished_at: Utc::now(),
            suite_file,
            pacing: suite.pacing,
            sites,
        };
        report.write(&dir)?;
        Ok((report, dir))
    }
}

fn run_site(
    runner: &ChildRunner,
    base_dir: &Path,
    plan: &SitePlan,
    pacing: &Pacing,
) -> Result<SiteReport> {
    let started_at = Utc::now();
    let started = Instant::now();
    let profile = prepare_profile(base_dir, plan)?;
    let script = flow_script(plan, pacing)?;
    let attempts = run_with_retries(
        plan.retries,
        |number| runner.run_attempt(plan, &profile, &script, number),
        || std::thread::sleep(pacing.retry_delay()),
    );
    let last = attempts.last().ok_or_else(|| anyhow!("no attempt ran"))?;
    Ok(SiteReport {
        id: plan.id.clone(),
        class: plan.class,
        mode: plan.mode,
        site: plan.site.clone(),
        profile,
        outcome: last.outcome,
        reason: last.reason.clone(),
        retries_allowed: plan.retries,
        started_at,
        wall_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        attempts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
[defaults]
query = "disk"

[pacing]
min_delay_ms = 10
max_delay_ms = 20

[[sites]]
id = "shop-a"
class = "dealer-shop"
start_url = "https://www.shop.example/"
mode = "agent"

[[sites]]
id = "auction"
class = "server-auction"
start_url = "https://auction.example.net/list"
mode = "read-only"
search_url = "https://auction.example.net/list?q={query}"
retries = 0
"#;

    #[test]
    fn a_suite_file_gets_its_defaults() {
        let suite = SuiteFile::parse(SAMPLE).unwrap().validate().unwrap();
        let shop = &suite.sites[0];
        assert_eq!(shop.site, "shop.example");
        assert_eq!(shop.retries, DEFAULT_RETRIES);
        assert_eq!(shop.results, DEFAULT_RESULTS);
        assert_eq!(shop.query, "disk");
        assert_eq!(shop.profile_name(), "real-sites-shop-a");
        assert_eq!(suite.sites[1].retries, 0);
        assert_eq!(suite.pacing.min_delay_ms, 10);
    }

    #[test]
    fn a_suite_file_with_a_mistake_is_refused() {
        let cases = [
            (
                "operator-only mode",
                SAMPLE.replace("mode = \"agent\"", "mode = \"operator-only\""),
            ),
            (
                "unknown key",
                SAMPLE.replace("mode = \"agent\"", "mode = \"agent\"\nsubmit = true"),
            ),
            (
                "retries past the cap",
                SAMPLE.replace("retries = 0", "retries = 9"),
            ),
            (
                "search on another site",
                SAMPLE.replace("auction.example.net/list?q", "other.example/list?q"),
            ),
            ("no {query}", SAMPLE.replace("q={query}", "q=x")),
            (
                "bad id",
                SAMPLE.replace("id = \"shop-a\"", "id = \"Shop A\""),
            ),
            (
                "duplicate id",
                SAMPLE.replace("id = \"auction\"", "id = \"shop-a\""),
            ),
            (
                "not http",
                SAMPLE.replace("https://www.shop.example/", "file:///etc/passwd"),
            ),
            ("unknown class", SAMPLE.replace("dealer-shop", "bank")),
        ];
        for (what, text) in cases {
            let result = SuiteFile::parse(&text).and_then(SuiteFile::validate);
            assert!(result.is_err(), "{what} should be refused");
        }
        assert!(
            SuiteFile::parse("").unwrap().validate().is_err(),
            "no sites"
        );
    }

    #[test]
    fn the_suite_file_is_looked_up_in_user_configuration_only() {
        let home = Path::new("/home/u/.ah");
        assert_eq!(
            suite_candidates(
                Some(home),
                Path::new("/c/config.toml"),
                Path::new("/x/config.toml")
            ),
            vec![home.join(SUITE_FILE_NAME)]
        );
        assert_eq!(
            suite_candidates(
                None,
                Path::new("/c/config.toml"),
                Path::new("/x/config.toml")
            ),
            vec![
                PathBuf::from("/c").join(SUITE_FILE_NAME),
                PathBuf::from("/x").join(SUITE_FILE_NAME)
            ]
        );
        assert_eq!(
            suite_candidates(
                None,
                Path::new("/c/config.toml"),
                Path::new("/c/config.toml")
            )
            .len(),
            1
        );
    }

    #[test]
    fn a_path_below_or_linked_into_a_work_tree_is_inside_it() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let repo = root.join("repo");
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(repo.join("sub")).unwrap();
        fs::create_dir_all(root.join("outside")).unwrap();
        // A directory that does not exist yet, below the work tree.
        assert_eq!(
            enclosing_git_work_tree(&repo.join("sub/not/yet")),
            Some(repo.clone())
        );
        assert_eq!(enclosing_git_work_tree(&root.join("outside/not/yet")), None);
        // A symbolic link into the work tree, followed by a missing tail.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(repo.join("sub"), root.join("outside/link")).unwrap();
            assert_eq!(
                enclosing_git_work_tree(&root.join("outside/link/reports/x")),
                Some(repo.clone())
            );
        }
    }

    #[test]
    fn ci_refuses_the_suite() {
        assert!(refusal_reason(|n| (n == "CI").then(|| "true".to_string())).is_some());
        assert!(refusal_reason(|n| (n == "GITHUB_ACTIONS").then(|| "1".to_string())).is_some());
        assert!(refusal_reason(|n| (n == "CI").then(String::new)).is_none());
        assert!(refusal_reason(|_| None).is_none());
    }

    fn attempt(outcome: Outcome) -> AttemptReport {
        let mut report = attempt_from_envelope(1, Utc::now(), Duration::ZERO, None, None);
        report.outcome = outcome;
        report
    }

    #[test]
    fn a_block_is_retried_only_as_configured_and_a_challenge_never() {
        for retries in 0..=MAX_RETRIES {
            let mut pauses = 0;
            let attempts = run_with_retries(retries, |_| attempt(Outcome::Block), || pauses += 1);
            assert_eq!(attempts.len() as u32, retries + 1);
            assert_eq!(pauses, retries);
        }
        let attempts = run_with_retries(3, |_| attempt(Outcome::Challenge), || {});
        assert_eq!(attempts.len(), 1);
        let attempts = run_with_retries(
            3,
            |n| {
                attempt(if n == 1 {
                    Outcome::Block
                } else {
                    Outcome::Pass
                })
            },
            || {},
        );
        assert_eq!(attempts.len(), 2);
    }

    #[test]
    fn only_tokens_and_numbers_of_a_step_reach_the_report() {
        let envelope = json!({
            "result": { "payload": {
                "outcome": "pass",
                "reason": "a listing title with spaces",
                "steps": [{ "kind": "result", "status": 200, "ms": 5, "title": "Listing", "url": "https://x/1", "net_error": "has space" }],
                "results_found": 4,
                "results_opened": 1
            }}
        });
        let report = attempt_from_envelope(1, Utc::now(), Duration::ZERO, Some(0), Some(&envelope));
        assert_eq!(report.outcome, Outcome::Pass);
        assert_eq!(report.reason, None);
        assert_eq!(
            report.steps,
            vec![json!({ "kind": "result", "status": 200, "ms": 5 })]
        );
        assert_eq!(report.results_found, 4);
    }

    #[test]
    fn a_failed_run_is_an_error_with_its_code() {
        let timeout = attempt_from_envelope(1, Utc::now(), Duration::ZERO, Some(124), None);
        assert_eq!(
            (timeout.outcome, timeout.reason.as_deref()),
            (Outcome::Error, Some("timeout"))
        );
        let refused = json!({ "error": { "code": "SITE_MODE_REFUSED", "message": "refused GET https://x/listing" } });
        let refused = attempt_from_envelope(1, Utc::now(), Duration::ZERO, Some(1), Some(&refused));
        assert_eq!(refused.reason.as_deref(), Some("site_mode_refused"));
    }

    #[test]
    fn the_profile_is_read_only_around_the_site() {
        let suite = SuiteFile::parse(SAMPLE).unwrap().validate().unwrap();
        let policy = SitePolicy::from_config(Some(&profile_site_modes(&suite.sites[0]))).unwrap();
        let on_site = Url::parse("https://www.shop.example/basket").unwrap();
        let elsewhere = Url::parse("https://tracker.example/collect").unwrap();
        assert!(
            policy.permits(&on_site, "POST"),
            "the site's own mode is agent"
        );
        assert!(!policy.permits(&elsewhere, "POST"));
        assert!(policy.permits(&elsewhere, "GET"));
        let policy = SitePolicy::from_config(Some(&profile_site_modes(&suite.sites[1]))).unwrap();
        let auction = Url::parse("https://auction.example.net/bid").unwrap();
        assert!(!policy.permits(&auction, "POST"));
    }
}
