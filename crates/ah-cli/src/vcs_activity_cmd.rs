// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah vcs-activity show|status|authors` (`specs/VCS-Activity-Metrics.md`
//! § "Where the series are exported", item 3, and § "The registry";
//! milestones VAM-M1, VAM-M2 and VAM-M3).
//!
//! `show` and `status` print the daemon's last VCS activity metrics pass, read
//! from the daemon's database **read-only**
//! (`ah_local_db::connection::open_sqlite_read_only`): the database belongs
//! to the daemon, and reading a report never migrates or writes it, nor
//! starts a daemon.
//!
//! * `show [--window 7d|30d|90d] [--by repo,author,file_type] [--format
//!   text|json|prometheus]`: the counts. `text` sums the series over every
//!   label but `--by` in one window (default `30d`, by repository and
//!   author); `json` prints the series themselves; `prometheus` prints the
//!   exposition format a node-exporter textfile collector reads
//!   (<https://github.com/prometheus/node_exporter#textfile-collector>), the
//!   same names and label names every export surface uses. `json` and
//!   `prometheus` print every window unless `--window` names one.
//! * `status`: when the last pass ran, what is pending (backlog, blobs that
//!   could not be read), what was skipped, the `(repo, author)` pairs
//!   `max-series` dropped, and per counted remote its branches, commits in
//!   the window and mirror object-store size.
//!
//! The report holds the series the export surfaces carry: after
//! `unresolved-authors`, `include-authors`, `exclude-authors` and
//! `max-series`.
//!
//! Counting is off by default (`[vcs-activity-metrics] enabled`, host files
//! only); with it off, or before the first pass, both commands say so.
//!
//! `authors add|link|unlink|list|conflicts` is the author registry's CLI
//! source (`ah_vcs_activity::authors`):
//!
//! * `list` prints the registry as a pass builds it: the configured authors
//!   (host files), the self source (your global `user.email` and
//!   `user.signingkey`), and the stored CLI rows, each feature with the
//!   source that assigned it.
//! * `conflicts` prints the last pass's identity conflicts (counted commits
//!   whose features named two authors) and the features a lower source
//!   assigned to another author than a higher one did.
//! * `add`, `link` and `unlink` write the stored rows in the daemon's
//!   database (opening it, and migrating it, as commands do when no daemon
//!   performs the write); the daemon reads them at its next pass. A feature
//!   the configuration or the self source assigns is not the CLI's to move.
//!
//! `list` and `conflicts` read the database read-only.

use ah_domain_types::telemetry_badge::BadgeWindow;
use ah_vcs_activity::authors::{FeatureArg, LinkOutcome, source_place};
use ah_vcs_activity::registry::{Registry, SelfIdentity, read_self_identity};
use ah_vcs_activity::report::{GroupBy, render_json, render_prometheus, render_text};
use ah_vcs_activity::{EngineSettings, FeatureKind, Report};
use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand, ValueEnum};

/// Append a formatted line to the output `String` (written to stdout once,
/// at the end, so a failure part-way prints nothing half-done).
macro_rules! outln {
    ($out:ident, $($arg:tt)*) => {{
        $out.push_str(&format!($($arg)*));
        $out.push('\n');
    }};
}

/// [`outln`] without the newline.
macro_rules! out {
    ($out:ident, $($arg:tt)*) => {{
        $out.push_str(&format!($($arg)*));
    }};
}

/// `ah vcs-activity`.
#[derive(Args, Clone, Debug)]
pub struct VcsActivityArgs {
    #[command(subcommand)]
    pub command: VcsActivityCommands,
}

/// The `ah vcs-activity` subcommands.
#[derive(Subcommand, Clone, Debug)]
pub enum VcsActivityCommands {
    /// Print the per-author commits and lines of the last pass
    Show(ShowArgs),
    /// Print the last pass's time, backlog, skips and counted remotes
    Status,
    /// Manage the author registry (add, link, unlink, list, conflicts)
    Authors(AuthorsArgs),
}

/// `ah vcs-activity authors`.
#[derive(Args, Clone, Debug)]
pub struct AuthorsArgs {
    #[command(subcommand)]
    pub command: AuthorsCommands,
}

/// The features a command names, one flag per kind (each repeatable).
#[derive(Args, Clone, Debug, Default)]
pub struct FeatureFlags {
    /// A commit email address
    #[arg(long = "email", value_name = "EMAIL")]
    pub emails: Vec<String>,
    /// An SSH signing key's fingerprint (SHA256:…, as `ssh-keygen -l` prints)
    #[arg(long = "ssh-key", value_name = "FINGERPRINT")]
    pub ssh_keys: Vec<String>,
    /// An OpenPGP signing key's fingerprint or 16-hex key id
    #[arg(long = "openpgp-key", value_name = "KEY")]
    pub openpgp_keys: Vec<String>,
    /// A forge account: github:<id>, gitlab:<id> or gitlab:<host>:<id>
    #[arg(long = "forge-account", value_name = "ACCOUNT")]
    pub forge_accounts: Vec<String>,
}

impl FeatureFlags {
    fn features(&self) -> Vec<FeatureArg> {
        let mut features = Vec::new();
        for (kind, values) in [
            (FeatureKind::Email, &self.emails),
            (FeatureKind::SshKey, &self.ssh_keys),
            (FeatureKind::OpenpgpKey, &self.openpgp_keys),
            (FeatureKind::ForgeAccount, &self.forge_accounts),
        ] {
            features.extend(values.iter().map(|value| FeatureArg {
                kind,
                value: value.clone(),
            }));
        }
        features
    }
}

/// The `ah vcs-activity authors` subcommands.
#[derive(Subcommand, Clone, Debug)]
pub enum AuthorsCommands {
    /// Declare an author (its key derived from the first --email when not
    /// given) and link the features given
    Add {
        /// The author key, the `author` label: 1 to 64 of a-z, 0-9, '.', '_', '-'
        key: Option<String>,
        /// A name for display (never exported)
        #[arg(long)]
        display_name: Option<String>,
        #[command(flatten)]
        features: FeatureFlags,
    },
    /// Link features to a registered author
    Link {
        /// The author key
        key: String,
        #[command(flatten)]
        features: FeatureFlags,
    },
    /// Remove features the CLI linked
    Unlink {
        #[command(flatten)]
        features: FeatureFlags,
    },
    /// Print the registry: every author and feature, with its source
    List,
    /// Print the last pass's identity conflicts and the shadowed features
    Conflicts,
}

/// How `show` prints.
#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShowFormat {
    /// A table summed by `--by`.
    Text,
    /// The series, as JSON.
    Json,
    /// The Prometheus exposition format.
    Prometheus,
}

/// `ah vcs-activity show`.
#[derive(Args, Clone, Debug)]
pub struct ShowArgs {
    /// The window: 7d, 30d or 90d (text: default 30d; json and prometheus:
    /// every window unless given)
    #[arg(long)]
    pub window: Option<String>,
    /// The labels the text rows are grouped by, comma-separated: repo,
    /// author, file_type (default repo,author)
    #[arg(long, value_delimiter = ',')]
    pub by: Vec<String>,
    /// The output format
    #[arg(long, value_enum, default_value = "text")]
    pub format: ShowFormat,
}

/// The daemon's last report, or why there is none.
async fn last_report() -> Result<Option<Report>> {
    let path =
        ah_local_db::Database::default_daemon_path().context("locating the daemon's database")?;
    if !path.exists() {
        return Ok(None);
    }
    let pool = ah_local_db::connection::open_sqlite_read_only(&path)
        .await
        .with_context(|| format!("opening {} read-only", path.display()))?;
    let stored = ah_local_db::VcsActivityStore::new(&pool).report().await;
    let stored = match stored {
        Ok(stored) => stored,
        // A database a build before VAM-M1 migrated has no report table.
        Err(error) if format!("{error}").contains("no such table") => return Ok(None),
        Err(error) => return Err(error).context("reading the VCS activity report"),
    };
    let Some((_, report)) = stored else {
        return Ok(None);
    };
    Ok(Some(
        serde_json::from_value(report).context("decoding the VCS activity report")?,
    ))
}

/// Whether the host configuration turns counting on (for the message when
/// there is no report).
fn counting_enabled() -> Option<bool> {
    crate::vcs_activity_config::configured_settings()
        .map(|settings: EngineSettings| settings.enabled)
}

fn no_report_message() -> String {
    match counting_enabled() {
        Some(false) => {
            "VCS activity metrics are off: set [vcs-activity-metrics] enabled = true in \
                        your user configuration (host files only) and restart the daemon"
                .to_string()
        }
        Some(true) => "no VCS activity pass has completed yet".to_string(),
        None => {
            "the [vcs-activity-metrics] configuration is refused; see the logged error".to_string()
        }
    }
}

fn window_of(raw: Option<&str>) -> Result<Option<BadgeWindow>> {
    match raw {
        None => Ok(None),
        Some(raw) => match BadgeWindow::parse(raw) {
            Some(window) => Ok(Some(window)),
            None => bail!("--window must be 7d, 30d or 90d, not {raw:?}"),
        },
    }
}

impl VcsActivityArgs {
    /// Run the command; `json` is the global `--json` flag (`status` as
    /// JSON; `show` takes `--format json`).
    pub async fn run(&self, json: bool) -> Result<()> {
        use std::io::Write as _;
        let mut out = String::new();
        let result = self.render(json, &mut out).await;
        let mut stdout = std::io::stdout().lock();
        stdout.write_all(out.as_bytes())?;
        stdout.flush()?;
        result
    }

    async fn render(&self, json: bool, out: &mut String) -> Result<()> {
        if let VcsActivityCommands::Authors(args) = &self.command {
            return args.render(json, out).await;
        }
        let report = last_report().await?;
        match &self.command {
            VcsActivityCommands::Show(args) => {
                let window = window_of(args.window.as_deref())?;
                let by: Vec<GroupBy> = if args.by.is_empty() {
                    vec![GroupBy::Repo, GroupBy::Author]
                } else {
                    args.by
                        .iter()
                        .map(|label| {
                            GroupBy::parse(label.trim()).with_context(|| {
                                format!("--by takes repo, author and file_type, not {label:?}")
                            })
                        })
                        .collect::<Result<_>>()?
                };
                let Some(report) = report else {
                    bail!("{}", no_report_message());
                };
                match args.format {
                    ShowFormat::Text => {
                        out!(
                            out,
                            "{}",
                            render_text(&report, window.unwrap_or(BadgeWindow::Days30), &by)
                        )
                    }
                    ShowFormat::Json => {
                        let document = render_json(&report, window);
                        outln!(out, "{}", serde_json::to_string_pretty(&document)?);
                    }
                    ShowFormat::Prometheus => out!(out, "{}", render_prometheus(&report, window)),
                }
            }
            VcsActivityCommands::Authors(_) => unreachable!("handled above"),
            VcsActivityCommands::Status => {
                let Some(report) = report else {
                    if json {
                        outln!(
                            out,
                            "{}",
                            serde_json::json!({ "report": null, "message": no_report_message() })
                        );
                        return Ok(());
                    }
                    outln!(out, "{}", no_report_message());
                    return Ok(());
                };
                if json {
                    let document = serde_json::json!({
                        "computed_at": report.computed_at,
                        "pending": report.pending,
                        "skipped": report.skipped,
                        "series_dropped": report.series_dropped,
                        "dropped_pairs": report.dropped_pairs,
                        "remotes": report.remotes,
                    });
                    outln!(out, "{}", serde_json::to_string_pretty(&document)?);
                    return Ok(());
                }
                outln!(out, "last pass: {} (Unix seconds)", report.computed_at);
                for (reason, count) in &report.pending {
                    outln!(out, "pending {reason}: {count}");
                }
                for (reason, count) in &report.skipped {
                    outln!(out, "skipped {reason}: {count}");
                }
                if report.series_dropped > 0 {
                    outln!(
                        out,
                        "series dropped by max-series: {} (raise \
                         [vcs-activity-metrics] max-series to export them)",
                        report.series_dropped
                    );
                    for pair in &report.dropped_pairs {
                        outln!(
                            out,
                            "dropped\t{}\t{}\t{} series",
                            pair.repo,
                            pair.author,
                            pair.series
                        );
                    }
                }
                for remote in &report.remotes {
                    let objects = remote
                        .objects_bytes
                        .map_or("-".to_string(), |bytes| format!("{bytes} bytes"));
                    outln!(
                        out,
                        "{}\t{}\tbranches {}\tcommits in 90d {}\tmirror objects {}{}",
                        remote.repo,
                        remote.mirror_kind,
                        remote.branches,
                        remote.commits_in_window,
                        objects,
                        remote.error.as_ref().map_or(String::new(), |e| format!("\terror: {e}"))
                    );
                }
            }
        }
        Ok(())
    }
}

/// The configuration and self sources as this command reads them: the
/// configured authors of the host files, and your global Git
/// configuration's `user.email` and `user.signingkey` (read-only, with the
/// `git` on `PATH`).
fn higher_sources() -> Result<(
    Vec<ah_config_types::vcs_activity_metrics::ConfiguredAuthor>,
    SelfIdentity,
)> {
    let Some(settings) = crate::vcs_activity_config::configured_settings() else {
        bail!(
            "the [vcs-activity-metrics] configuration is refused; correct it before changing \
             the author registry (see the logged error)"
        );
    };
    let own = read_self_identity(std::path::Path::new("git"), None);
    Ok((settings.authors, own))
}

/// The daemon's database, read-only, if it exists.
async fn read_only_pool() -> Result<Option<ah_local_db::AnyPool>> {
    let path =
        ah_local_db::Database::default_daemon_path().context("locating the daemon's database")?;
    if !path.exists() {
        return Ok(None);
    }
    Ok(Some(
        ah_local_db::connection::open_sqlite_read_only(&path)
            .await
            .with_context(|| format!("opening {} read-only", path.display()))?,
    ))
}

/// The daemon's database, opened (and migrated) for a write.
async fn writable_database() -> Result<ah_local_db::Database> {
    let path =
        ah_local_db::Database::default_daemon_path().context("locating the daemon's database")?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    ah_local_db::Database::open_sqlite_path(&path, &ah_local_db::PoolConfig::default())
        .await
        .with_context(|| format!("opening the daemon database {}", path.display()))
}

fn unix_now() -> i64 {
    i64::try_from(ah_badge_attribution::unix_now()).unwrap_or(i64::MAX)
}

fn outcome_json(outcome: &LinkOutcome) -> serde_json::Value {
    match outcome {
        LinkOutcome::Linked { kind, value } => {
            serde_json::json!({"kind": kind.as_str(), "value": value, "outcome": "linked"})
        }
        LinkOutcome::Moved { kind, value, from } => serde_json::json!({
            "kind": kind.as_str(), "value": value, "outcome": "moved", "from": from
        }),
        LinkOutcome::AlreadyThe {
            kind,
            value,
            source,
        } => serde_json::json!({
            "kind": kind.as_str(), "value": value, "outcome": "already", "source": source.as_str()
        }),
    }
}

fn outcome_text(author: &str, outcome: &LinkOutcome) -> String {
    match outcome {
        LinkOutcome::Linked { kind, value } => {
            format!("linked {} {value} to {author}", kind.as_str())
        }
        LinkOutcome::Moved { kind, value, from } => {
            format!("moved {} {value} from {from} to {author}", kind.as_str())
        }
        LinkOutcome::AlreadyThe {
            kind,
            value,
            source,
        } => format!(
            "{} {value} is already {author}'s through {}",
            kind.as_str(),
            source_place(*source)
        ),
    }
}

fn registry_json(registry: &Registry) -> serde_json::Value {
    let authors: Vec<serde_json::Value> = registry
        .authors()
        .map(|author| {
            let features: Vec<&ah_vcs_activity::registry::RegistryFeature> =
                registry.features().filter(|f| f.author == author.key).collect();
            serde_json::json!({
                "key": author.key,
                "display_name": author.display_name,
                "source": author.source.as_str(),
                "features": features,
            })
        })
        .collect();
    serde_json::json!({ "authors": authors, "shadowed": registry.shadowed() })
}

impl AuthorsArgs {
    async fn render(&self, json: bool, out: &mut String) -> Result<()> {
        let (configured, own) = higher_sources()?;
        let now = unix_now();
        match &self.command {
            AuthorsCommands::Add {
                key,
                display_name,
                features,
            } => {
                let db = writable_database().await?;
                let added = ah_vcs_activity::authors::add(
                    db.pool(),
                    &configured,
                    &own,
                    key.as_deref(),
                    display_name.as_deref(),
                    &features.features(),
                    now,
                )
                .await;
                db.close().await;
                let (key, outcomes) = added?;
                if json {
                    let outcomes: Vec<_> = outcomes.iter().map(outcome_json).collect();
                    outln!(
                        out,
                        "{}",
                        serde_json::json!({ "author": key, "features": outcomes })
                    );
                } else {
                    outln!(out, "author {key}");
                    for outcome in &outcomes {
                        outln!(out, "{}", outcome_text(&key, outcome));
                    }
                }
            }
            AuthorsCommands::Link { key, features } => {
                let db = writable_database().await?;
                let linked = ah_vcs_activity::authors::link(
                    db.pool(),
                    &configured,
                    &own,
                    key,
                    &features.features(),
                    now,
                )
                .await;
                db.close().await;
                let outcomes = linked?;
                if json {
                    let outcomes: Vec<_> = outcomes.iter().map(outcome_json).collect();
                    outln!(
                        out,
                        "{}",
                        serde_json::json!({ "author": key, "features": outcomes })
                    );
                } else {
                    for outcome in &outcomes {
                        outln!(out, "{}", outcome_text(key, outcome));
                    }
                }
            }
            AuthorsCommands::Unlink { features } => {
                let db = writable_database().await?;
                let removed = ah_vcs_activity::authors::unlink(
                    db.pool(),
                    &configured,
                    &own,
                    &features.features(),
                )
                .await;
                db.close().await;
                let removed = removed?;
                if json {
                    let removed: Vec<_> = removed
                        .iter()
                        .map(|(kind, value, author)| {
                            serde_json::json!({"kind": kind.as_str(), "value": value, "from": author})
                        })
                        .collect();
                    outln!(out, "{}", serde_json::json!({ "unlinked": removed }));
                } else {
                    for (kind, value, author) in &removed {
                        outln!(out, "unlinked {} {value} from {author}", kind.as_str());
                    }
                }
            }
            AuthorsCommands::List => {
                let registry = match read_only_pool().await? {
                    Some(pool) => {
                        let registry =
                            ah_vcs_activity::authors::registry(&pool, &configured, &own).await;
                        pool.close().await;
                        registry?
                    }
                    None => Registry::build(&configured, &own, &[], &[]),
                };
                if json {
                    outln!(
                        out,
                        "{}",
                        serde_json::to_string_pretty(&registry_json(&registry))?
                    );
                    return Ok(());
                }
                if registry.authors().next().is_none() {
                    outln!(
                        out,
                        "no author is registered: every author is labelled per \
                         [vcs-activity-metrics] unresolved-authors"
                    );
                }
                for author in registry.authors() {
                    outln!(
                        out,
                        "{}\t{}\t{}",
                        author.key,
                        author.display_name.as_deref().unwrap_or("-"),
                        author.source.as_str()
                    );
                    for feature in registry.features().filter(|f| f.author == author.key) {
                        outln!(
                            out,
                            "  {}\t{}\t{}",
                            feature.kind,
                            feature.value,
                            feature.source.as_str()
                        );
                    }
                }
                for shadowed in registry.shadowed() {
                    outln!(
                        out,
                        "shadowed\t{}\t{}\t{} ({}) wins over {} ({})",
                        shadowed.kind,
                        shadowed.value,
                        shadowed.author,
                        shadowed.source.as_str(),
                        shadowed.shadowed_author,
                        shadowed.shadowed_source.as_str()
                    );
                }
            }
            AuthorsCommands::Conflicts => {
                let pool = read_only_pool().await?;
                let registry = match &pool {
                    Some(pool) => {
                        ah_vcs_activity::authors::registry(pool, &configured, &own).await?
                    }
                    None => Registry::build(&configured, &own, &[], &[]),
                };
                if let Some(pool) = pool {
                    pool.close().await;
                }
                let report = last_report().await?;
                let (count, conflicts) = report
                    .map(|report| (report.identity_conflicts, report.conflicts))
                    .unwrap_or_default();
                if json {
                    outln!(
                        out,
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "identity_conflicts": count,
                            "conflicts": conflicts,
                            "shadowed": registry.shadowed(),
                        }))?
                    );
                    return Ok(());
                }
                outln!(out, "identity conflicts at the last pass: {count}");
                for conflict in &conflicts {
                    outln!(
                        out,
                        "{}\t{}\tcounted for {} ({}); {} also names {}",
                        conflict.repo,
                        conflict.commit_id,
                        conflict.author,
                        conflict.decided_by,
                        conflict.other_feature,
                        conflict.other_author
                    );
                }
                if (count as usize) > conflicts.len() {
                    outln!(
                        out,
                        "({} more not listed)",
                        count as usize - conflicts.len()
                    );
                }
                for shadowed in registry.shadowed() {
                    outln!(
                        out,
                        "shadowed\t{}\t{}\t{} ({}) wins over {} ({})",
                        shadowed.kind,
                        shadowed.value,
                        shadowed.author,
                        shadowed.source.as_str(),
                        shadowed.shadowed_author,
                        shadowed.shadowed_source.as_str()
                    );
                }
            }
        }
        Ok(())
    }
}
