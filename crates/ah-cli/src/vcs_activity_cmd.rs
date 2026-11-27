// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah vcs-activity show|status` (`specs/VCS-Activity-Metrics.md`
//! § "Where the series are exported", item 3; milestones VAM-M1 and VAM-M2).
//!
//! Both commands print the daemon's last VCS activity metrics pass, read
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

use ah_domain_types::telemetry_badge::BadgeWindow;
use ah_vcs_activity::report::{GroupBy, render_json, render_prometheus, render_text};
use ah_vcs_activity::{EngineSettings, Report};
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
