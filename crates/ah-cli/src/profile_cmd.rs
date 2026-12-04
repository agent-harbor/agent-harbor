// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah profile badge` — configure the signed-in user's public telemetry
//! badge, print its README embed snippet and export a static copy
//! (`specs/Public-Telemetry-Badges.md` § "CLI Surface", § "Embed Snippet";
//! `specs/CLI/profile.md`).
//!
//! The command is a thin client of the badge settings endpoint
//! (`GET` / `PUT /api/v1/user/telemetry-badge-config`) and the public SVG
//! route, through the typed calls of `ah-rest-client`. The server owns every
//! rule that matters: handle validity and uniqueness, which organizations
//! feed the badge, what a category hides. This side does three things only:
//!
//! 1. **Read, change, replace.** `PUT` replaces the whole configuration
//!    (§3), so a flag that changes one setting is applied to the
//!    configuration just read and the whole of it is sent back. Nothing is
//!    sent when no flag changes anything.
//! 2. **Refuse locally what the spec forbids before asking.** An
//!    organization that opted out of badges cannot be shown by the user
//!    (§ "Badge Scope Across Organizations"); `--show-org` of one is refused
//!    and nothing is saved, rather than saving a hidden-list change that
//!    would read as "shown" while the organization still counts nowhere.
//! 3. **Keep stdout for what was asked for.** The snippet, the organization
//!    list or the settings summary go to stdout, and status lines ("saved",
//!    "exported") to stderr, so `ah profile badge --snippet >> README.md`
//!    appends the snippet alone.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use ah_domain_types::telemetry_badge::{
    BadgeTheme, BadgeWindow, TelemetryBadgeConfig, TelemetryBadgeVisibility, normalize_badge_handle,
};
use ah_rest_api_contract::telemetry_badge::{
    TelemetryBadgeConfigResponse, TelemetryBadgeOrganization,
};
use ah_rest_client::{TelemetryBadgeSvgQuery, telemetry_badge_svg_path};
use anyhow::{Context, Result, anyhow, bail};
use clap::{Args, Subcommand, ValueEnum};

use crate::rest_cli::{
    RestTargetArgs, describe_rest_client_error, print_json, write_stderr_line, write_stdout,
    write_stdout_line,
};

/// `ah profile` command group: the signed-in user's public profile.
#[derive(Debug, Clone, Args)]
pub struct ProfileArgs {
    #[command(subcommand)]
    pub command: ProfileCommands,
}

/// The `ah profile` subcommands.
#[derive(Debug, Clone, Subcommand)]
pub enum ProfileCommands {
    /// Configure your public telemetry badge, print its README embed snippet
    /// and export a static copy (`specs/Public-Telemetry-Badges.md`).
    ///
    /// Without flags, prints the current settings. Every setting is off
    /// until you turn it on: the badge is disabled and every category is
    /// hidden by default.
    Badge(ProfileBadgeArgs),
}

/// A metric category of the badge (§ "Configuration Schema", `visibility`),
/// named as its `--show-*` / `--hide-*` flags name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadgeCategory {
    /// `expose_project_and_repo_counts`.
    ProjectAndRepoCounts,
    /// `expose_token_counts`.
    TokenCounts,
    /// `expose_token_breakdown`.
    TokenBreakdown,
    /// `expose_agent_families`.
    AgentFamilies,
    /// `expose_autonomous_sessions`.
    AutonomousSessions,
    /// `expose_prevented_halts`.
    PreventedHalts,
    /// `expose_deep_research`.
    DeepResearch,
    /// `expose_git_throughput`.
    GitThroughput,
    /// `expose_codebase_totals`.
    CodebaseTotals,
}

impl BadgeCategory {
    /// Every category, in the order of the configuration schema.
    pub const ALL: [BadgeCategory; 9] = [
        Self::ProjectAndRepoCounts,
        Self::TokenCounts,
        Self::TokenBreakdown,
        Self::AgentFamilies,
        Self::AutonomousSessions,
        Self::PreventedHalts,
        Self::DeepResearch,
        Self::GitThroughput,
        Self::CodebaseTotals,
    ];

    /// The flag suffix: `--show-<name>` / `--hide-<name>`. The
    /// `expose_<name>` key of the configuration, in kebab case.
    pub fn name(self) -> &'static str {
        match self {
            Self::ProjectAndRepoCounts => "project-and-repo-counts",
            Self::TokenCounts => "token-counts",
            Self::TokenBreakdown => "token-breakdown",
            Self::AgentFamilies => "agent-families",
            Self::AutonomousSessions => "autonomous-sessions",
            Self::PreventedHalts => "prevented-halts",
            Self::DeepResearch => "deep-research",
            Self::GitThroughput => "git-throughput",
            Self::CodebaseTotals => "codebase-totals",
        }
    }

    /// The category's switch in `visibility`.
    fn flag(self, visibility: &mut TelemetryBadgeVisibility) -> &mut bool {
        match self {
            Self::ProjectAndRepoCounts => &mut visibility.expose_project_and_repo_counts,
            Self::TokenCounts => &mut visibility.expose_token_counts,
            Self::TokenBreakdown => &mut visibility.expose_token_breakdown,
            Self::AgentFamilies => &mut visibility.expose_agent_families,
            Self::AutonomousSessions => &mut visibility.expose_autonomous_sessions,
            Self::PreventedHalts => &mut visibility.expose_prevented_halts,
            Self::DeepResearch => &mut visibility.expose_deep_research,
            Self::GitThroughput => &mut visibility.expose_git_throughput,
            Self::CodebaseTotals => &mut visibility.expose_codebase_totals,
        }
    }

    /// Whether `visibility` shows the category.
    pub fn shown_in(self, visibility: &TelemetryBadgeVisibility) -> bool {
        let mut copy = *visibility;
        *self.flag(&mut copy)
    }
}

/// The form `--snippet` prints (§ "Embed Snippet").
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SnippetFormat {
    /// A `<picture>` element that follows the reader's light or dark GitHub
    /// theme (HTML, which GitHub-flavoured Markdown renders). The default.
    Picture,
    /// A plain Markdown image of the badge in your default theme, for
    /// renderers that do not accept HTML.
    Markdown,
}

/// `ah profile badge`.
#[derive(Debug, Clone, Args)]
pub struct ProfileBadgeArgs {
    #[command(flatten)]
    pub target: RestTargetArgs,

    /// Turn the public badge on (it needs a handle: pass `--handle` the
    /// first time).
    #[arg(long, conflicts_with = "disable")]
    pub enable: bool,

    /// Turn the public badge off; its address then answers "unavailable".
    #[arg(long)]
    pub disable: bool,

    /// The public handle the badge address names
    /// (`/badges/users/<handle>/telemetry.svg`): 1 to 39 ASCII letters,
    /// digits, `-` or `_`, starting with a letter or digit; stored
    /// lowercase.
    #[arg(long, value_name = "HANDLE")]
    pub handle: Option<String>,

    /// The window the badge highlights when its address names none.
    #[arg(long, value_name = "7d|30d|90d", value_parser = parse_window)]
    pub window: Option<BadgeWindow>,

    /// The theme the badge uses when its address names none.
    #[arg(long, value_name = "dark|light", value_parser = parse_theme)]
    pub theme: Option<BadgeTheme>,

    /// Show the active project and repository counts (header).
    #[arg(long, conflicts_with = "hide_project_and_repo_counts")]
    pub show_project_and_repo_counts: bool,
    /// Hide the active project and repository counts.
    #[arg(long)]
    pub hide_project_and_repo_counts: bool,
    /// Show the LLM token totals (Cards 1 and 2).
    #[arg(long, conflicts_with = "hide_token_counts")]
    pub show_token_counts: bool,
    /// Hide the LLM token totals.
    #[arg(long)]
    pub hide_token_counts: bool,
    /// Show the cached / input / output token split (shown only while the
    /// token totals are shown too).
    #[arg(long, conflicts_with = "hide_token_breakdown")]
    pub show_token_breakdown: bool,
    /// Hide the cached / input / output token split.
    #[arg(long)]
    pub hide_token_breakdown: bool,
    /// Show the agent families used (Card 2).
    #[arg(long, conflicts_with = "hide_agent_families")]
    pub show_agent_families: bool,
    /// Hide the agent families used.
    #[arg(long)]
    pub hide_agent_families: bool,
    /// Show the autonomous session runs (Card 3).
    #[arg(long, conflicts_with = "hide_autonomous_sessions")]
    pub show_autonomous_sessions: bool,
    /// Hide the autonomous session runs.
    #[arg(long)]
    pub hide_autonomous_sessions: bool,
    /// Show the anti-halting recoveries (Card 3).
    #[arg(long, conflicts_with = "hide_prevented_halts")]
    pub show_prevented_halts: bool,
    /// Hide the anti-halting recoveries.
    #[arg(long)]
    pub hide_prevented_halts: bool,
    /// Show the deep-research briefs and providers (Card 4).
    #[arg(long, conflicts_with = "hide_deep_research")]
    pub show_deep_research: bool,
    /// Hide the deep-research briefs and providers.
    #[arg(long)]
    pub hide_deep_research: bool,
    /// Show commits, pull requests and line deltas (Cards 5 to 7).
    #[arg(long, conflicts_with = "hide_git_throughput")]
    pub show_git_throughput: bool,
    /// Hide commits, pull requests and line deltas.
    #[arg(long)]
    pub hide_git_throughput: bool,
    /// Show the tracked code, documentation and test totals (Card 8).
    #[arg(long, conflicts_with = "hide_codebase_totals")]
    pub show_codebase_totals: bool,
    /// Hide the tracked code, documentation and test totals.
    #[arg(long)]
    pub hide_codebase_totals: bool,

    /// List the organizations whose sessions can feed your badge, each
    /// marked included, hidden by you, or opted out by the organization, and
    /// those you are no longer a member of marked as such.
    #[arg(long)]
    pub orgs: bool,

    /// Hide an organization from your badge (repeatable).
    #[arg(long = "hide-org", value_name = "ORG_ID")]
    pub hide_org: Vec<String>,

    /// Show an organization you hid again (repeatable). An organization that
    /// opted out of badges cannot be shown.
    #[arg(long = "show-org", value_name = "ORG_ID")]
    pub show_org: Vec<String>,

    /// Print the README embed snippet for your badge: a `<picture>` element
    /// that follows the reader's light or dark theme (the default), or a
    /// plain Markdown image.
    #[arg(
        long,
        value_enum,
        value_name = "FORMAT",
        num_args = 0..=1,
        default_missing_value = "picture"
    )]
    pub snippet: Option<SnippetFormat>,

    /// Fetch your badge as it is served now and write it to PATH (replaced
    /// atomically), for a static copy committed beside the live link.
    #[arg(long, value_name = "PATH")]
    pub export: Option<PathBuf>,

    /// Print the settings as JSON instead of the summary.
    #[arg(long)]
    pub json: bool,
}

fn parse_window(value: &str) -> Result<BadgeWindow, String> {
    BadgeWindow::parse(value).ok_or_else(|| format!("`{value}` is not one of 7d, 30d, 90d"))
}

fn parse_theme(value: &str) -> Result<BadgeTheme, String> {
    BadgeTheme::parse(value).ok_or_else(|| format!("`{value}` is not one of dark, light"))
}

/// The configuration changes the flags ask for, separated from clap so the
/// rules that apply them are testable on their own.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BadgeChanges {
    /// `Some(true)` for `--enable`, `Some(false)` for `--disable`.
    pub enabled: Option<bool>,
    /// `--handle`.
    pub handle: Option<String>,
    /// `--window`.
    pub window: Option<BadgeWindow>,
    /// `--theme`.
    pub theme: Option<BadgeTheme>,
    /// `--show-*` (`true`) and `--hide-*` (`false`).
    pub categories: Vec<(BadgeCategory, bool)>,
    /// `--hide-org`.
    pub hide_orgs: Vec<String>,
    /// `--show-org`.
    pub show_orgs: Vec<String>,
}

impl ProfileBadgeArgs {
    /// The changes the flags ask for.
    pub fn changes(&self) -> BadgeChanges {
        let pairs = [
            (
                BadgeCategory::ProjectAndRepoCounts,
                self.show_project_and_repo_counts,
                self.hide_project_and_repo_counts,
            ),
            (
                BadgeCategory::TokenCounts,
                self.show_token_counts,
                self.hide_token_counts,
            ),
            (
                BadgeCategory::TokenBreakdown,
                self.show_token_breakdown,
                self.hide_token_breakdown,
            ),
            (
                BadgeCategory::AgentFamilies,
                self.show_agent_families,
                self.hide_agent_families,
            ),
            (
                BadgeCategory::AutonomousSessions,
                self.show_autonomous_sessions,
                self.hide_autonomous_sessions,
            ),
            (
                BadgeCategory::PreventedHalts,
                self.show_prevented_halts,
                self.hide_prevented_halts,
            ),
            (
                BadgeCategory::DeepResearch,
                self.show_deep_research,
                self.hide_deep_research,
            ),
            (
                BadgeCategory::GitThroughput,
                self.show_git_throughput,
                self.hide_git_throughput,
            ),
            (
                BadgeCategory::CodebaseTotals,
                self.show_codebase_totals,
                self.hide_codebase_totals,
            ),
        ];
        let categories = pairs
            .into_iter()
            .filter_map(|(category, show, hide)| {
                if show {
                    Some((category, true))
                } else if hide {
                    Some((category, false))
                } else {
                    None
                }
            })
            .collect();
        BadgeChanges {
            enabled: if self.enable {
                Some(true)
            } else if self.disable {
                Some(false)
            } else {
                None
            },
            handle: self.handle.clone(),
            window: self.window,
            theme: self.theme,
            categories,
            hide_orgs: self.hide_org.clone(),
            show_orgs: self.show_org.clone(),
        }
    }
}

/// `current` with `changes` applied: `Ok(None)` when nothing would change
/// (so nothing is sent), `Ok(Some(config))` with the whole configuration to
/// `PUT` otherwise, or the refusal of a change the spec forbids.
///
/// Refused before anything is sent: showing an organization that opted out
/// of badges (§ "Badge Scope Across Organizations"), one organization both
/// hidden and shown, a handle that is not one, and an enabled badge without
/// a handle (the server refuses the last two as well; refusing here names
/// the flag to use).
pub fn apply_changes(
    current: &TelemetryBadgeConfigResponse,
    changes: &BadgeChanges,
) -> Result<Option<TelemetryBadgeConfig>> {
    let mut config = current.config.clone();
    if let Some(enabled) = changes.enabled {
        config.enabled = enabled;
    }
    if let Some(handle) = &changes.handle {
        let handle = handle.trim();
        config.handle = if handle.is_empty() {
            None
        } else {
            Some(normalize_badge_handle(handle).ok_or_else(|| {
                anyhow!(
                    "`{handle}` is not a badge handle: use 1 to 39 ASCII letters, digits, '-' \
                     or '_', starting with a letter or digit"
                )
            })?)
        };
    }
    if config.enabled && config.handle.is_none() {
        bail!("an enabled telemetry badge needs a handle: pass --handle <HANDLE>");
    }
    if let Some(window) = changes.window {
        config.default_window = window;
    }
    if let Some(theme) = changes.theme {
        config.default_theme = theme;
    }
    for (category, shown) in &changes.categories {
        *category.flag(&mut config.visibility) = *shown;
    }

    let mut hidden: Vec<String> = config.hidden_org_ids.clone();
    for org_id in &changes.show_orgs {
        let org_id = org_id.trim();
        if changes.hide_orgs.iter().any(|hide| hide.trim() == org_id) {
            bail!("organization `{org_id}` is both hidden (--hide-org) and shown (--show-org)");
        }
        if current.organizations.iter().any(|org| org.org_id == org_id && org.opted_out) {
            bail!(
                "organization `{org_id}` opted out of telemetry badges, so it cannot be shown \
                 on your badge; nothing was changed"
            );
        }
        hidden.retain(|id| id != org_id);
    }
    for org_id in &changes.hide_orgs {
        let org_id = org_id.trim();
        if org_id.is_empty() {
            bail!("--hide-org needs an organization id");
        }
        if !hidden.iter().any(|id| id == org_id) {
            hidden.push(org_id.to_string());
        }
    }
    config.hidden_org_ids = hidden;
    // The stored form is sorted and deduplicated; compare in that form so a
    // no-op is recognized as one.
    config.hidden_org_ids = config.normalized_hidden_org_ids();
    let mut stored = current.config.clone();
    stored.hidden_org_ids = stored.normalized_hidden_org_ids();
    Ok((config != stored).then_some(config))
}

/// The origin the badge is published at: the server's `public_origin` when
/// it reported a usable one (an `http(s)` URL), else the origin this client
/// reached the server at.
pub fn badge_origin(public_origin: Option<&str>, reached_at: &url::Url) -> String {
    public_origin
        .map(|origin| origin.trim().trim_end_matches('/'))
        .filter(|origin| {
            url::Url::parse(origin)
                .is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
        })
        .map(str::to_string)
        .unwrap_or_else(|| reached_at.origin().ascii_serialization())
}

/// `text` escaped for an XML/HTML attribute value in double quotes.
fn escape_attribute(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            other => out.push(other),
        }
    }
    out
}

/// The README embed snippet of `handle`'s badge at `origin` (§ "Embed
/// Snippet"), without a trailing newline. The WebUI settings panel builds the
/// same text.
///
/// The `<picture>` form follows the reader's GitHub theme through
/// `prefers-color-scheme` sources, the documented way to show a theme-aware
/// image in a README
/// (<https://docs.github.com/en/get-started/writing-on-github/getting-started-with-writing-and-formatting-on-github/basic-writing-and-formatting-syntax#specifying-the-theme-an-image-is-shown-to>);
/// its `<img>` fallback names the badge without a theme, so the owner's
/// default theme applies. Every element is self-closed, so the snippet is
/// also well-formed XML.
pub fn embed_snippet(format: SnippetFormat, origin: &str, handle: &str) -> String {
    let url = format!("{origin}{}", telemetry_badge_svg_path(handle));
    let alt = format!("Agent Harbor telemetry for @{handle}");
    match format {
        SnippetFormat::Picture => {
            let url = escape_attribute(&url);
            [
                "<picture>".to_string(),
                format!(
                    "  <source media=\"(prefers-color-scheme: dark)\" srcset=\"{url}?theme=dark\" />"
                ),
                format!(
                    "  <source media=\"(prefers-color-scheme: light)\" srcset=\"{url}?theme=light\" />"
                ),
                format!("  <img alt=\"{}\" src=\"{url}\" />", escape_attribute(&alt)),
                "</picture>".to_string(),
            ]
            .join("\n")
        }
        // A Markdown link destination ends at whitespace or an unbalanced
        // `)`; encoding those keeps an unusual origin one destination.
        SnippetFormat::Markdown => {
            let url = url.replace(' ', "%20").replace('(', "%28").replace(')', "%29");
            format!("![{alt}]({url})")
        }
    }
}

/// The status column of one row of `--orgs`: whether the organization
/// feeds the badge, and, for one the user is no longer a member of (whose
/// sessions still count unless it is hidden or opted out), that they left.
fn org_status(org: &TelemetryBadgeOrganization) -> String {
    let status = if org.opted_out {
        "opted out by the organization (cannot be shown)"
    } else if org.hidden {
        "hidden by you"
    } else {
        "included"
    };
    if org.former_member {
        format!("{status}, no longer a member")
    } else {
        status.to_string()
    }
}

/// The `--orgs` listing.
pub fn render_orgs(organizations: &[TelemetryBadgeOrganization]) -> Vec<String> {
    if organizations.is_empty() {
        return vec![
            "No organizations: none of your sessions ran in an organization yet.".to_string(),
        ];
    }
    let width = organizations.iter().map(|org| org.org_id.len()).max().unwrap_or(0).max(12);
    let mut lines = vec![format!("{:<width$}  STATUS", "ORGANIZATION")];
    for org in organizations {
        lines.push(format!("{:<width$}  {}", org.org_id, org_status(org)));
    }
    lines
}

/// The settings summary printed without `--snippet`, `--orgs` or `--export`.
pub fn render_summary(response: &TelemetryBadgeConfigResponse, origin: &str) -> Vec<String> {
    let config = &response.config;
    let yes_no = |value: bool| if value { "yes" } else { "no" };
    let mut lines = vec![
        format!(
            "Telemetry badge:  {}",
            if config.enabled {
                "enabled"
            } else {
                "disabled"
            }
        ),
        format!(
            "Handle:           {}",
            config
                .handle
                .as_deref()
                .map_or("(none)".to_string(), |handle| format!("@{handle}"))
        ),
        format!("Default window:   {}", config.default_window.as_str()),
        format!("Default theme:    {}", config.default_theme.as_str()),
        format!(
            "Forge-verified pull requests only: {}",
            yes_no(config.require_forge_verified_commits)
        ),
    ];
    if let Some(handle) = &config.handle {
        lines.push(format!(
            "Badge address:    {origin}{}",
            telemetry_badge_svg_path(handle)
        ));
    }
    let (shown, hidden): (Vec<BadgeCategory>, Vec<BadgeCategory>) = BadgeCategory::ALL
        .into_iter()
        .partition(|category| category.shown_in(&config.visibility));
    let names = |categories: &[BadgeCategory]| {
        if categories.is_empty() {
            "(none)".to_string()
        } else {
            categories.iter().map(|category| category.name()).collect::<Vec<_>>().join(", ")
        }
    };
    lines.push(format!("Shown categories:  {}", names(&shown)));
    lines.push(format!("Hidden categories: {}", names(&hidden)));
    let count = |predicate: fn(&TelemetryBadgeOrganization) -> bool| {
        response.organizations.iter().filter(|org| predicate(org)).count()
    };
    lines.push(format!(
        "Organizations:    {} ({} included, {} hidden by you, {} opted out; see --orgs)",
        response.organizations.len(),
        count(|org| org.included),
        count(|org| org.hidden && !org.opted_out),
        count(|org| org.opted_out),
    ));
    lines.push(format!("Revision:         {}", response.revision));
    lines
}

/// Write `bytes` to `path` atomically: into a temporary file in the same
/// directory, flushed to disk, then renamed over `path`, so a reader (or a
/// commit) never sees a half-written badge and a failed fetch leaves the
/// previous copy in place.
pub fn write_atomically(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    if path.is_dir() {
        bail!("{} is a directory", path.display());
    }
    let mut temporary = tempfile::Builder::new()
        .prefix(".ah-badge-")
        .suffix(".svg.tmp")
        .tempfile_in(parent)
        .with_context(|| format!("cannot create a temporary file in {}", parent.display()))?;
    temporary
        .write_all(bytes)
        .and_then(|()| temporary.as_file().sync_all())
        .with_context(|| format!("cannot write the badge beside {}", path.display()))?;
    temporary
        .persist(path)
        .map_err(|error| anyhow!("cannot replace {}: {}", path.display(), error.error))?;
    Ok(())
}

impl ProfileArgs {
    /// Run the command.
    pub async fn run(self, config: &crate::config::Config) -> Result<()> {
        match self.command {
            ProfileCommands::Badge(args) => args.run(config).await,
        }
    }
}

impl ProfileBadgeArgs {
    /// Run `ah profile badge`.
    pub async fn run(self, config: &crate::config::Config) -> Result<()> {
        let target = self.target.client(config)?;
        let client = target.rest_client();
        let describe = |error: ah_rest_client::RestClientError| {
            anyhow!("{}", describe_rest_client_error(&error))
        };
        let mut response = client
            .get_telemetry_badge_config()
            .await
            .map_err(describe)
            .context("cannot read your telemetry badge settings")?;

        if let Some(changed) = apply_changes(&response, &self.changes())? {
            response = client
                .put_telemetry_badge_config(&changed)
                .await
                .map_err(describe)
                .context("the telemetry badge settings were not saved")?;
            write_stderr_line(format!(
                "Saved telemetry badge settings (revision {}).",
                response.revision
            ))?;
        }

        let origin = badge_origin(response.public_origin.as_deref(), target.base_url());
        let handle = response.config.handle.clone();
        let wants_output = self.orgs || self.snippet.is_some() || self.export.is_some();

        if self.json {
            print_json(&response)?;
        } else if !wants_output {
            for line in render_summary(&response, &origin) {
                write_stdout_line(line)?;
            }
        }
        if self.orgs && !self.json {
            for line in render_orgs(&response.organizations) {
                write_stdout_line(line)?;
            }
        }
        if let Some(format) = self.snippet {
            let Some(handle) = handle.as_deref() else {
                bail!("your badge has no handle yet: pass --handle <HANDLE>");
            };
            if !response.config.enabled {
                write_stderr_line(
                    "Note: your badge is disabled, so these links show the \"unavailable\" \
                     card until you run `ah profile badge --enable`.",
                )?;
            }
            write_stdout(embed_snippet(format, &origin, handle))?;
            write_stdout_line("")?;
        }
        if let Some(path) = &self.export {
            let Some(handle) = handle.as_deref().filter(|_| response.config.enabled) else {
                bail!(
                    "your badge is not enabled, so there is nothing to export: run `ah profile \
                     badge --enable --handle <HANDLE>` first"
                );
            };
            let bytes = client
                .get_public_telemetry_badge_svg(handle, &TelemetryBadgeSvgQuery::default())
                .await
                .map_err(describe)
                .context("cannot fetch your telemetry badge")?;
            write_atomically(path, &bytes)?;
            write_stderr_line(format!(
                "Exported the badge of @{handle} ({} bytes) to {}.",
                bytes.len(),
                path.display()
            ))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response(
        config: TelemetryBadgeConfig,
        organizations: Vec<TelemetryBadgeOrganization>,
    ) -> TelemetryBadgeConfigResponse {
        TelemetryBadgeConfigResponse {
            config,
            revision: 4,
            organizations,
            public_origin: None,
        }
    }

    fn org(id: &str, hidden: bool, opted_out: bool) -> TelemetryBadgeOrganization {
        TelemetryBadgeOrganization {
            org_id: id.to_string(),
            included: !hidden && !opted_out,
            hidden,
            opted_out,
            former_member: false,
        }
    }

    fn enabled_as(handle: &str) -> TelemetryBadgeConfig {
        TelemetryBadgeConfig {
            enabled: true,
            handle: Some(handle.to_string()),
            ..TelemetryBadgeConfig::default()
        }
    }

    /// No flag changes nothing, and re-applying the stored values is a
    /// no-op too: nothing is sent either way.
    #[test]
    fn no_change_sends_nothing() {
        let mut stored = enabled_as("zah");
        stored.hidden_org_ids = vec!["org-b".to_string(), "org-a".to_string()];
        let current = response(stored, vec![]);
        assert_eq!(
            apply_changes(&current, &BadgeChanges::default()).expect("ok"),
            None
        );
        let same = BadgeChanges {
            enabled: Some(true),
            handle: Some("ZAH".to_string()),
            hide_orgs: vec!["org-a".to_string()],
            ..BadgeChanges::default()
        };
        assert_eq!(apply_changes(&current, &same).expect("ok"), None);
    }

    /// Every flag lands in the whole configuration that is sent, leaving the
    /// settings no flag named as they were.
    #[test]
    fn changes_apply_to_the_whole_configuration() {
        let mut stored = TelemetryBadgeConfig {
            require_forge_verified_commits: true,
            ..TelemetryBadgeConfig::default()
        };
        stored.visibility.expose_git_throughput = true;
        let current = response(stored, vec![org("org-a", false, false)]);
        let changes = BadgeChanges {
            enabled: Some(true),
            handle: Some(" Zah ".to_string()),
            window: Some(BadgeWindow::Days30),
            theme: Some(BadgeTheme::Light),
            categories: vec![
                (BadgeCategory::DeepResearch, true),
                (BadgeCategory::GitThroughput, false),
            ],
            hide_orgs: vec!["org-a".to_string()],
            show_orgs: vec![],
        };
        let sent = apply_changes(&current, &changes).expect("ok").expect("a change");
        assert!(sent.enabled);
        assert_eq!(sent.handle.as_deref(), Some("zah"));
        assert_eq!(sent.default_window, BadgeWindow::Days30);
        assert_eq!(sent.default_theme, BadgeTheme::Light);
        assert!(
            sent.require_forge_verified_commits,
            "an unnamed setting is kept"
        );
        assert!(sent.visibility.expose_deep_research);
        assert!(!sent.visibility.expose_git_throughput);
        assert!(
            !sent.visibility.expose_token_counts,
            "an unnamed category stays off"
        );
        assert_eq!(sent.hidden_org_ids, vec!["org-a".to_string()]);
    }

    /// The spec's refusals, each before anything is sent: an opted-out
    /// organization cannot be shown; an id cannot be hidden and shown at
    /// once; an enabled badge needs a handle; a handle must be one.
    #[test]
    fn forbidden_changes_are_refused() {
        let mut stored = enabled_as("zah");
        stored.hidden_org_ids = vec!["org-out".to_string()];
        let current = response(
            stored,
            vec![org("org-in", false, false), org("org-out", true, true)],
        );
        let show_opted_out = BadgeChanges {
            show_orgs: vec!["org-out".to_string()],
            ..BadgeChanges::default()
        };
        let error = apply_changes(&current, &show_opted_out).expect_err("refused").to_string();
        assert!(error.contains("opted out"), "{error}");
        assert!(error.contains("org-out"), "{error}");

        let both = BadgeChanges {
            show_orgs: vec!["org-in".to_string()],
            hide_orgs: vec!["org-in".to_string()],
            ..BadgeChanges::default()
        };
        assert!(apply_changes(&current, &both).is_err());

        let disabled = response(TelemetryBadgeConfig::default(), vec![]);
        let enable_without_handle = BadgeChanges {
            enabled: Some(true),
            ..BadgeChanges::default()
        };
        let error = apply_changes(&disabled, &enable_without_handle)
            .expect_err("refused")
            .to_string();
        assert!(error.contains("--handle"), "{error}");
        let clear_handle_while_enabled = BadgeChanges {
            handle: Some(String::new()),
            ..BadgeChanges::default()
        };
        assert!(apply_changes(&current, &clear_handle_while_enabled).is_err());
        for not_a_handle in ["-zah", "za h", "zah/x", "z".repeat(40).as_str()] {
            let change = BadgeChanges {
                handle: Some(not_a_handle.to_string()),
                ..BadgeChanges::default()
            };
            assert!(apply_changes(&current, &change).is_err(), "{not_a_handle}");
        }
    }

    /// Showing a hidden organization removes it from the hidden list; showing
    /// one that is not hidden changes nothing.
    #[test]
    fn show_org_unhides() {
        let mut stored = enabled_as("zah");
        stored.hidden_org_ids = vec!["org-a".to_string(), "org-b".to_string()];
        let current = response(
            stored,
            vec![org("org-a", true, false), org("org-b", true, false)],
        );
        let show = BadgeChanges {
            show_orgs: vec!["org-a".to_string()],
            ..BadgeChanges::default()
        };
        let sent = apply_changes(&current, &show).expect("ok").expect("a change");
        assert_eq!(sent.hidden_org_ids, vec!["org-b".to_string()]);
        let show_included = BadgeChanges {
            show_orgs: vec!["org-c".to_string()],
            ..BadgeChanges::default()
        };
        assert_eq!(apply_changes(&current, &show_included).expect("ok"), None);
    }

    /// The `<picture>` snippet, exactly; it is well-formed XML; attribute
    /// values are escaped; the Markdown form is one image.
    #[test]
    fn snippets_are_exact_and_escaped() {
        let snippet = embed_snippet(SnippetFormat::Picture, "https://agent-harbor.com", "zah");
        assert_eq!(
            snippet,
            "<picture>\n  <source media=\"(prefers-color-scheme: dark)\" \
             srcset=\"https://agent-harbor.com/badges/users/zah/telemetry.svg?theme=dark\" />\n  \
             <source media=\"(prefers-color-scheme: light)\" \
             srcset=\"https://agent-harbor.com/badges/users/zah/telemetry.svg?theme=light\" />\n  \
             <img alt=\"Agent Harbor telemetry for @zah\" \
             src=\"https://agent-harbor.com/badges/users/zah/telemetry.svg\" />\n</picture>"
        );
        let odd = embed_snippet(SnippetFormat::Picture, "https://a.test/x\"&<>", "zah");
        assert!(
            odd.contains("https://a.test/x&quot;&amp;&lt;&gt;/badges"),
            "{odd}"
        );
        assert!(!odd.contains("x\"&"), "{odd}");
        assert_eq!(
            embed_snippet(SnippetFormat::Markdown, "https://h.test", "zah"),
            "![Agent Harbor telemetry for @zah](https://h.test/badges/users/zah/telemetry.svg)"
        );
    }

    /// The server's public origin wins when it is an http(s) URL; otherwise
    /// the address the client reached the server at.
    #[test]
    fn badge_origin_prefers_the_public_origin() {
        let reached = url::Url::parse("http://127.0.0.1:4040/").expect("url");
        assert_eq!(
            badge_origin(Some("https://agent-harbor.com/"), &reached),
            "https://agent-harbor.com"
        );
        assert_eq!(badge_origin(None, &reached), "http://127.0.0.1:4040");
        assert_eq!(badge_origin(Some("  "), &reached), "http://127.0.0.1:4040");
        assert_eq!(
            badge_origin(Some("javascript:alert(1)"), &reached),
            "http://127.0.0.1:4040"
        );
    }

    /// The organization list marks each state; the opted-out one says it
    /// cannot be shown.
    #[test]
    fn orgs_render_each_state() {
        let lines = render_orgs(&[
            org("org-a", false, false),
            org("org-b", true, false),
            org("org-c", true, true),
        ]);
        assert!(lines[1].starts_with("org-a") && lines[1].ends_with("included"));
        assert!(lines[2].ends_with("hidden by you"));
        assert!(lines[3].ends_with("opted out by the organization (cannot be shown)"));
        assert!(render_orgs(&[])[0].starts_with("No organizations"));
        // An organization the user left keeps its state and says they left.
        let left = TelemetryBadgeOrganization {
            former_member: true,
            ..org("org-d", false, false)
        };
        let hidden_left = TelemetryBadgeOrganization {
            former_member: true,
            ..org("org-e", true, false)
        };
        let lines = render_orgs(&[left, hidden_left]);
        assert!(
            lines[1].ends_with("  included, no longer a member"),
            "{lines:?}"
        );
        assert!(
            lines[2].ends_with("  hidden by you, no longer a member"),
            "{lines:?}"
        );
    }

    /// The atomic write replaces an existing file and leaves no temporary
    /// file behind; a directory is refused.
    #[test]
    fn export_write_replaces_atomically() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("badge.svg");
        std::fs::write(&path, b"old").expect("seed");
        write_atomically(&path, b"<svg/>").expect("write");
        assert_eq!(std::fs::read(&path).expect("read"), b"<svg/>");
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .expect("list")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("badge.svg")]);
        assert!(write_atomically(dir.path(), b"<svg/>").is_err());
    }
}
