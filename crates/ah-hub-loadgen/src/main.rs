// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Load harness for the hub's hot paths.
//!
//! Implements the harness of `specs/REST-Service/API.md` HPA-AREQ3: it seeds a
//! hub with a history of the reference shape and replays the reference
//! workload against it, the way production clients drive the hub:
//!
//! - **ingest**: sessions registered as a daemon registers its direct sessions
//!   (`PUT /api/v1/sessions/{id}/direct` with `X-AH-Device-Id`) and appended to
//!   with binary AHR frame batches (`POST …/recording/append`), mixing PTY data
//!   and agent events at production-shaped rates;
//! - **follow**: SSE followers of `/sessions/{id}/events`, measuring the time
//!   from an append's send to the event's arrival (each appended agent event
//!   carries a `hpb:<unix-ns>` marker in its message);
//! - **load**: late joiners opening the SSE stream (time to the first event)
//!   and reading `/events/history`;
//! - **list and inbox**: the WebUI sidebar (`GET /sessions?perPage=200` every
//!   5 s), `SessionContext` (`perPage=50` every 30 s), the inbox, the running
//!   list, and `/watch` cards, at the clients' default intervals.
//!
//! When given the hub's pid it samples the process from `/proc` (CPU, read
//! syscall bytes, disk reads, RSS) and reports bytes read per byte ingested.
//! The report is a JSON document and a table on stdout.

mod prng;
mod proc_sample;
mod report;
mod workload;

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Parser, ValueEnum};

/// Command-line options. Defaults are the reference workload of HPA-AREQ2
/// scaled by `--scale` where the quantity grows with history.
#[derive(Debug, Clone, Parser)]
#[command(
    name = "ah-hub-loadgen",
    about = "Replay a production-shaped workload against a hub"
)]
pub struct Args {
    /// The hub's base URL, e.g. http://127.0.0.1:39030.
    #[arg(long)]
    pub base_url: String,

    /// The hub's process id, for CPU, I/O and RSS samples (Linux /proc).
    #[arg(long)]
    pub hub_pid: Option<u32>,

    /// An `Authorization` header value sent on every request, when the hub
    /// requires one.
    #[arg(long, env = "AH_LOADGEN_AUTHORIZATION", hide_env_values = true)]
    pub authorization: Option<String>,

    /// Scale of the history (historical sessions and recording sizes): 1.0 is
    /// the reference workload (20,000 recordings, p50 1 MB).
    #[arg(long, default_value_t = 0.05)]
    pub scale: f64,

    /// Historical (finished) sessions to seed; default 20,000 × scale.
    #[arg(long)]
    pub historical: Option<usize>,

    /// Active (running) sessions.
    #[arg(long, default_value_t = 100)]
    pub active: usize,

    /// Active sessions that append during the run.
    #[arg(long, default_value_t = 20)]
    pub appending: usize,

    /// Aggregate ingest rate across the appending sessions, bytes per second.
    #[arg(long, default_value_t = 50 * 1024)]
    pub ingest_bytes_per_sec: usize,

    /// The size of the one large active recording, in MB (reference: 600).
    #[arg(long, default_value_t = 50)]
    pub big_recording_mb: usize,

    /// Live SSE followers.
    #[arg(long, default_value_t = 50)]
    pub followers: usize,

    /// Late joiners per minute (SSE open → first event, and a history page).
    #[arg(long, default_value_t = 10)]
    pub late_joiners_per_min: usize,

    /// WebUI clients (sidebar, SessionContext, inbox, watch cards).
    #[arg(long, default_value_t = 20)]
    pub webui_clients: usize,

    /// Watch cards each WebUI client keeps open. Without --authorization every
    /// client shares one credential, and the hub allows 64 watch streams per
    /// credential and 8 per session, so the default keeps 20 clients at 60.
    #[arg(long, default_value_t = 3)]
    pub watch_cards: usize,

    /// Of each WebUI client's `--watch-cards`, how many watch ENDED
    /// (historical) sessions instead of active ones, as a production
    /// dashboard also shows recently ended sessions. Such a card has no live
    /// topic in the hub, so it takes the hub's topic-less path. The total
    /// number of cards is unchanged. 0 (the default) keeps every card on an
    /// active session, as before; the report records it only when non-zero.
    #[arg(long, default_value_t = 0)]
    pub watch_ended_cards: usize,

    /// When the run ends, write each follower's last SSE event id (the `id:`
    /// of the last event it received) to this JSON file, keyed by the
    /// follower's index and session. A following run's
    /// `--resume-follow-cursors` reads it.
    #[arg(long)]
    pub save_follow_cursors: Option<std::path::PathBuf>,

    /// Read follower cursors from this JSON file (as `--save-follow-cursors`
    /// wrote it): each follower's first connect sends its saved id as
    /// `Last-Event-ID`, as a browser's EventSource does when it reconnects
    /// after a hub restart. That is the hub's resume-from-cursor catch-up,
    /// which a follower without a cursor (a from-start replay) never takes.
    /// Once a follower has a cursor, each later reconnect sends the last id
    /// it received. Without this option the first connect of every follower
    /// is from the start, as before.
    #[arg(long)]
    pub resume_follow_cursors: Option<std::path::PathBuf>,

    /// CLI/TUI pollers (inbox and the running list).
    #[arg(long, default_value_t = 30)]
    pub cli_pollers: usize,

    /// FM25 evaluation schedulers (hosts): each reads the inbox every 15 s
    /// and, a few times a minute, one session's history page.
    #[arg(long, default_value_t = 5)]
    pub scheduler_pollers: usize,

    /// Foreground wrappers (`ah claude` and friends), each polling
    /// `GET /account-limits` every 30 s (ah-redundancy-audit R4). 300 is the
    /// production rate of 2026-11-25: 597 requests a minute at macbook-2012.
    #[arg(long, default_value_t = 300)]
    pub wrappers: usize,

    /// Account-limits event streams the wrappers hold (`/account-limits/events`),
    /// each reconnecting every 5-15 min; a reconnect replays the history
    /// (R4: 70 held from 37 wrappers on one host).
    ///
    /// Default 0: ah-redundancy-audit's R4 was corrected on 2026-11-25, and the
    /// stream a wrapper holds is its session's event stream
    /// (`?kinds=llm_usage`), not this one.
    #[arg(long, default_value_t = 0)]
    pub wrapper_streams: usize,

    /// Measured run length after warm-up, seconds.
    #[arg(long, default_value_t = 300)]
    pub duration_secs: u64,

    /// Warm-up before measuring, seconds.
    #[arg(long, default_value_t = 30)]
    pub warmup_secs: u64,

    /// Seed only, then exit.
    #[arg(long)]
    pub seed_only: bool,

    /// Skip seeding (the hub already holds a seeded history from an earlier
    /// run with the same `--seed-tag`).
    #[arg(long)]
    pub skip_seed: bool,

    /// Append to, and follow, direct sessions registered at the start of
    /// this run instead of seeded ones: no history before the run, numbered
    /// from 1 by their producer. These are sessions created after a hub
    /// deploy. Without it the appending sessions are seeded ones, as every
    /// session alive in production is at deploy time.
    #[arg(long)]
    pub fresh_appending: bool,

    /// What the appenders upload. `daemon` is a fleet daemon's live upload
    /// of a direct session (`ah-server/src/direct_upstream.rs`): agent events
    /// only, each `event_idx` equal to its frame sequence, gapless. That is
    /// production's shape. `in-vm` interleaves PTY data records with the agent
    /// events in one frame sequence, as an in-VM session's recording does, so
    /// the agent events' `event_idx` skip numbers. `daemon` is the default
    /// since the CI gate stored its first baseline with it (2026-11-26); the
    /// report's workload records the shape, and the gate compares only runs
    /// of the same workload.
    #[arg(long, value_enum, default_value_t = UploadShape::Daemon)]
    pub upload_shape: UploadShape,

    /// When the wrappers poll `GET /account-limits`, which matters most in
    /// the restart-shaped scenario (no warm-up, a fresh hub). `spread` (the
    /// default, unchanged since R4) staggers the first polls evenly over
    /// 30 s, then polls every 30 s. `burst` is production's client before
    /// RA-M11: every wrapper polls within the first second after the hub
    /// comes up, then every 30 s, with no backoff on errors (the post-restart
    /// herd). `ra-m11` is RA-M11's client herd control: the first poll after
    /// U[0, 30 s], then U[24, 36 s] after a success, and after a 5xx, 429,
    /// timeout or connect error max(U[24, 36], Retry-After + U[0, step]) with
    /// the step 30, 60, 120 s (reset by a success); after another 4xx
    /// max(U[24, 36], Retry-After). Retry-After is capped at 600 s.
    #[arg(long, value_enum, default_value_t = WrapperHerd::Spread)]
    pub wrapper_herd: WrapperHerd,

    /// Prefix of the seeded session ids, so a seeded hub can be reused.
    #[arg(long, default_value = "hpb")]
    pub seed_tag: String,

    /// Concurrent requests while seeding.
    #[arg(long, default_value_t = 16)]
    pub seed_concurrency: usize,

    /// Per-request timeout, seconds. A timed-out request is counted as an
    /// error and recorded at the timeout.
    #[arg(long, default_value_t = 60)]
    pub request_timeout_secs: u64,

    /// Where to write the JSON report.
    #[arg(long)]
    pub report: Option<PathBuf>,

    /// PRNG seed, for repeatable runs.
    #[arg(long, default_value_t = 0x5eed_2026_1124)]
    pub rng_seed: u64,
}

impl Args {
    /// Historical sessions to seed.
    pub fn historical_count(&self) -> usize {
        self.historical.unwrap_or(((20_000.0 * self.scale).round() as usize).max(1))
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(args.request_timeout_secs))
        .pool_max_idle_per_host(512)
        .build()
        .context("build the HTTP client")?;
    let hub = Arc::new(workload::Hub::new(http, &args)?);
    hub.wait_healthy(Duration::from_secs(120)).await?;

    let plan = workload::Plan::new(&args);
    if !args.skip_seed {
        let started = std::time::Instant::now();
        workload::seed(&hub, &plan, &args).await?;
        progress(&format!(
            "seeded {} historical and {} active sessions in {:.1}s",
            plan.historical.len(),
            plan.active.len(),
            started.elapsed().as_secs_f64()
        ));
    }
    if args.seed_only {
        return Ok(());
    }

    let outcome = workload::run(hub, plan, &args).await?;
    let report = report::Report::build(&args, outcome);
    // The table is the tool's output; a closed stdout is not worth failing a
    // run whose JSON report is still written below.
    let _ = writeln!(std::io::stdout().lock(), "{}", report.table());
    if let Some(path) = &args.report {
        std::fs::write(path, serde_json::to_vec_pretty(&report)?)
            .with_context(|| format!("write the report to {}", path.display()))?;
        progress(&format!("report written to {}", path.display()));
    }
    Ok(())
}

/// A progress line on stderr. The harness is a command-line tool whose
/// stderr is its progress log; it has no tracing subscriber of its own.
pub fn progress(line: &str) {
    let _ = writeln!(std::io::stderr().lock(), "{line}");
}

/// See [`Args::wrapper_herd`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum WrapperHerd {
    /// First polls staggered evenly over 30 s, then every 30 s.
    Spread,
    /// Every first poll within 1 s, then every 30 s, no backoff.
    Burst,
    /// RA-M11's jitter and backoff.
    #[value(name = "ra-m11")]
    RaM11,
}

impl WrapperHerd {
    /// The name the CLI and the report use.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Spread => "spread",
            Self::Burst => "burst",
            Self::RaM11 => "ra-m11",
        }
    }
}

/// See [`Args::upload_shape`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum UploadShape {
    /// Agent events only, gapless (a fleet daemon's direct upload).
    Daemon,
    /// PTY data and agent events in one sequence (an in-VM session).
    InVm,
}
