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

use amp_poc_backend::amp_proto::{AmpProtoConfig, AmpState, amp_routes};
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
}

async fn fallback(method: axum::http::Method, uri: axum::http::Uri) -> impl IntoResponse {
    tracing::warn!(%method, %uri, "unhandled request");
    (axum::http::StatusCode::NOT_FOUND, "not found")
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,amp_proto=debug".into()),
        )
        .with_writer(std::io::stderr)
        .init();

    let args = Args::parse();
    let addr: SocketAddr = args.addr.parse().expect("valid addr");

    let state = AmpState::new(AmpProtoConfig {
        marker: args.marker.clone(),
        framelog: args.framelog.clone(),
    });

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
