// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Amp POC backend (thin binary).
//!
//! A minimal, standalone server that speaks just enough of the amp
//! thread-actor protocol to drive a REAL amp-cli to its native
//! "Approval Required" surface with only the LLM mocked.
//!
//! The protocol implementation lives in the reusable library
//! (`amp_poc_backend::amp_proto`), which `llm-api-proxy` also consumes so the
//! same endpoints + tool_lease→approval→result flow are served there. This
//! binary is a thin CLI + HTTP-server wrapper around it.
//!
//! See SPEC.md for the reconstructed wire protocol (captured first-hand from
//! the amp SEA binary JS).
//!
//! Env:
//!   AMP_POC_ADDR       bind addr (default 127.0.0.1:8790)
//!   AMP_POC_MARKER     path the mocked "shell" tool should touch on approval
//!   AMP_POC_FRAMELOG   optional file to append every WS frame (jsonl)

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use ah_logging::{CliLogLevel, CliLoggingArgs};
use amp_poc_backend::amp_proto::{AmpProtoConfig, AmpScenarioTool, AmpState, amp_routes};
use axum::response::IntoResponse;
use clap::Parser;

#[derive(Parser, Debug, Clone)]
struct Args {
    #[arg(long, env = "AMP_POC_ADDR", default_value = "127.0.0.1:8790")]
    addr: String,
    /// Marker file the mock shell tool touches when approved.
    #[arg(long, env = "AMP_POC_MARKER")]
    marker: Option<PathBuf>,
    /// Append every wire frame here as jsonl.
    #[arg(long, env = "AMP_POC_FRAMELOG")]
    framelog: Option<PathBuf>,
    /// Optional JSON array of scripted amp-native tool calls to serve, e.g.
    /// `[{"tool_name":"create_file","tool_call_id":"t1","args":{"path":"a.txt","content":"hi"}}]`.
    /// When set, the server drives real amp to RUN each tool instead of the
    /// single Bash-`touch <marker>` fallback (primarily for protocol recon).
    #[arg(long, env = "AMP_POC_SCENARIO_TOOLS")]
    scenario_tools: Option<String>,
    /// `--log-level`, `--log-format`, `--log-dir` and `--log-file`.
    #[command(flatten)]
    logging: CliLoggingArgs,
}

async fn fallback(method: axum::http::Method, uri: axum::http::Uri) -> impl IntoResponse {
    tracing::warn!(%method, %uri, "unhandled request");
    (axum::http::StatusCode::NOT_FOUND, "not found")
}

#[tokio::main]
async fn main() {
    let args = Args::parse();
    // Through ah_logging, so that every record, the wire frames included,
    // passes its credential-scrubbing writer (specs/Logging-Guidelines.md §
    // "Implementation Requirements").
    let _logging_guard = match args.logging.clone().init_with_default_level(
        "amp-poc-backend",
        false,
        CliLogLevel::Info,
    ) {
        Ok(guard) => guard,
        Err(err) => {
            #[allow(clippy::disallowed_methods)]
            {
                eprintln!("amp-poc-backend: cannot initialise logging: {err:#}");
            }
            std::process::exit(1);
        }
    };
    let addr: SocketAddr = args.addr.parse().expect("valid addr");

    let scenario_tools: Vec<AmpScenarioTool> = args
        .scenario_tools
        .as_deref()
        .map(|raw| {
            let items: Vec<serde_json::Value> =
                serde_json::from_str(raw).expect("AMP_POC_SCENARIO_TOOLS must be a JSON array");
            items
                .into_iter()
                .map(|v| AmpScenarioTool {
                    tool_name: v
                        .get("tool_name")
                        .and_then(|x| x.as_str())
                        .unwrap_or("Bash")
                        .to_string(),
                    tool_call_id: v
                        .get("tool_call_id")
                        .and_then(|x| x.as_str())
                        .unwrap_or("t0")
                        .to_string(),
                    args: v.get("args").cloned().unwrap_or_else(|| serde_json::json!({})),
                })
                .collect()
        })
        .unwrap_or_default();

    // The standalone POC drives amp from a FLAT tool list and has no scenario
    // roles and no workspace to resolve a relative path against — those belong
    // to the `llm-api-proxy` host, which mounts this same core. Defaulted rather
    // than spelled out so a field added for that host does not break this binary.
    let mut state = AmpState::new(AmpProtoConfig {
        marker: args.marker.clone(),
        framelog: args.framelog.clone(),
        scenario_tools,
        ..Default::default()
    });
    // Recon hook: log each served scenario tool to stderr so the standalone
    // binary can validate the served→executed→result round-trip.
    state = state.with_tool_event_hook(Arc::new(|index, tool| {
        #[allow(clippy::disallowed_methods)]
        {
            eprintln!(
                "[served-tool] index={index} name={} id={}",
                tool.tool_name, tool.tool_call_id
            );
        }
    }));

    let app = amp_routes(state).fallback(fallback);

    tracing::info!("amp-poc-backend listening on http://{addr}");
    // POC startup banner on stderr (in addition to the structured log above) so the
    // address is visible without a tracing subscriber configured.
    #[allow(clippy::disallowed_methods)]
    {
        eprintln!("amp-poc-backend listening on http://{addr}");
    }
    let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
    axum::serve(listener, app).await.unwrap();
}
