// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah session traffic` — a session's LLM traffic: the live terminal view, a
//! list, an export, or the WebUI page (`specs/LLM-Traffic-Visualizer.md`
//! § "Terminal UI and command"; `specs/CLI/session.md`).
//!
//! The data comes from the REST routes of the daemon or server
//! (`/api/v1/sessions/{id}/llm-traffic…`), or, with `--ahr`, from a recording
//! read here through the same model the server uses
//! ([`ah_llm_traffic::TrafficView`]), so every form shows the same thing.

use std::path::PathBuf;

use ah_llm_traffic::{TrafficFilter, TrafficLinks, TrafficList, TrafficView, export};
use ah_tui::llm_traffic::{RestTrafficSource, ViewOptions, ViewTrafficSource, render_list_text};
use anyhow::{Context as _, Result, bail};
use clap::{Args, ValueEnum};

use crate::config::Config;
use crate::rest_cli::{RestTargetArgs, print_json, write_stdout};

/// The export formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum TrafficExportFormat {
    /// HAR 1.2: browser developer tools, HAR viewers, mitmweb.
    Har,
    /// One request/response pair per line, in claude-trace's log shape.
    Jsonl,
}

impl TrafficExportFormat {
    fn as_str(self) -> &'static str {
        match self {
            TrafficExportFormat::Har => "har",
            TrafficExportFormat::Jsonl => "jsonl",
        }
    }
}

/// Arguments of `ah session traffic`.
#[derive(Args, Debug, Clone)]
pub struct SessionTrafficArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// The session. Ignored with `--ahr`.
    pub session_id: Option<String>,
    /// Read this AHR recording instead of the server.
    #[arg(long, value_name = "PATH")]
    pub ahr: Option<PathBuf>,
    /// Print the exchange list and exit.
    #[arg(long, conflicts_with_all = ["export", "url", "open"])]
    pub list: bool,
    /// Write the export to stdout and exit.
    #[arg(long, value_enum, value_name = "FORMAT", conflicts_with_all = ["url", "open"])]
    pub export: Option<TrafficExportFormat>,
    /// Print the WebUI page's address and exit.
    #[arg(long, conflicts_with = "open")]
    pub url: bool,
    /// Open the WebUI page in the browser and exit.
    #[arg(long)]
    pub open: bool,
    /// Search the requests and responses (with `--list`, `--export` or the
    /// terminal view).
    #[arg(long, value_name = "TEXT")]
    pub query: Option<String>,
    /// Include non-inference traffic (model lists, telemetry).
    #[arg(long)]
    pub all: bool,
    /// With `--ahr --list --json`: print every exchange's detail (the detail
    /// route's shape: the parts, the parsed conversation and response) instead
    /// of the list. The WebUI's recorded fixtures are made with it, so the
    /// stand-ins serve what the real assembler produces.
    #[arg(long, hide = true, requires = "list")]
    pub details: bool,
}

impl SessionTrafficArgs {
    fn filter(&self) -> TrafficFilter {
        TrafficFilter {
            q: self.query.clone().filter(|q| !q.trim().is_empty()),
            inference: !self.all,
            ..TrafficFilter::default()
        }
    }
}

/// Run `ah session traffic`.
pub async fn run(config: &Config, args: SessionTrafficArgs, json: bool) -> Result<()> {
    match args.ahr.clone() {
        Some(path) => run_recording(args, path, json).await,
        None => run_rest(config, args, json).await,
    }
}

fn view_options(args: &SessionTrafficArgs) -> ViewOptions {
    ViewOptions {
        query: args.query.clone(),
        all: args.all,
    }
}

fn print_list(list: &TrafficList, json: bool) -> Result<()> {
    if json {
        print_json(list)
    } else {
        write_stdout(render_list_text(list, *chrono::Local::now().offset()))
    }
}

/// `--ahr`: everything from the recording, no server.
async fn run_recording(args: SessionTrafficArgs, path: PathBuf, json: bool) -> Result<()> {
    if args.url || args.open {
        bail!("--url and --open need a server; they do not apply to --ahr");
    }
    let events = crate::session_cost::session_events_from_ahr(&path)?;
    let session_id = args.session_id.clone().unwrap_or_else(|| {
        path.file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default()
    });
    let mut view = TrafficView::from_event_list(&events);
    let filter = args.filter();
    if args.list && args.details {
        return print_json(&view.details(&filter));
    }
    if args.list {
        return print_list(
            &view.list(&session_id, &filter, TrafficLinks::default()),
            json,
        );
    }
    if let Some(format) = args.export {
        let details = view.details(&filter);
        let out = match format {
            TrafficExportFormat::Har => {
                format!(
                    "{}\n",
                    serde_json::to_string_pretty(&export::har(&session_id, &details))?
                )
            }
            TrafficExportFormat::Jsonl => export::jsonl(&details),
        };
        return write_stdout(out);
    }
    let options = view_options(&args);
    // The Terminal tab replays the same recording.
    let mut source =
        ViewTrafficSource::new(session_id, view, TrafficLinks::default()).with_recording(path);
    tokio::task::spawn_blocking(move || {
        ah_tui::llm_traffic::run(&mut source, &crate::webui::open_web_url, &options)
    })
    .await
    .context("the traffic view stopped")?
}

fn base_path(session_id: &str) -> String {
    format!(
        "/api/v1/sessions/{}/llm-traffic",
        urlencoding::encode(session_id)
    )
}

/// The list route's query string for `filter`.
fn filter_query(filter: &TrafficFilter) -> String {
    let mut query = format!("inference={}", filter.inference);
    if let Some(q) = &filter.q {
        query.push_str(&format!("&q={}", urlencoding::encode(q)));
    }
    query
}

/// The REST routes of the daemon or server.
async fn run_rest(config: &Config, args: SessionTrafficArgs, json: bool) -> Result<()> {
    if args.details {
        bail!("--details reads a recording; it needs --ahr");
    }
    let Some(session_id) = args.session_id.clone() else {
        bail!("name a session (`ah session traffic <SESSION_ID>`), or a recording with --ahr");
    };
    // Read-only: it observes the daemon and never replaces it
    // (`specs/Auto-Daemonization.md`).
    let target = args.rest.client_or_observe_local_daemon(config).await?;
    let filter = args.filter();
    let base = base_path(&session_id);

    if let Some(format) = args.export {
        let document = target
            .get_raw(&format!(
                "{base}/export?format={}&{}",
                format.as_str(),
                filter_query(&filter)
            ))
            .await
            .with_context(|| format!("export the LLM traffic of session {session_id}"))?;
        let text = String::from_utf8(document.bytes).context("the export is not UTF-8")?;
        return write_stdout(text);
    }
    if args.list || args.url || args.open {
        let list: TrafficList = target
            .rest_client()
            .get_json(&format!("{base}?{}", filter_query(&filter)))
            .await
            .with_context(|| format!("read the LLM traffic of session {session_id}"))?;
        if args.list {
            return print_list(&list, json);
        }
        let Some(web) = list.links.web else {
            bail!("the server did not report its WebUI address");
        };
        if args.open {
            crate::webui::open_web_url(&web)?;
        }
        return write_stdout(format!("{web}\n"));
    }

    let client = target.rest_client().clone();
    let handle = tokio::runtime::Handle::current();
    let options = view_options(&args);
    tokio::task::spawn_blocking(move || {
        let mut source = RestTrafficSource::connect(client, handle, &session_id);
        ah_tui::llm_traffic::run(&mut source, &crate::webui::open_web_url, &options)
    })
    .await
    .context("the traffic view stopped")?
}
