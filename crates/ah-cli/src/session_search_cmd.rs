// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah search --sessions` and `ah session show --around`: the client side of
//! the server's session search (`specs/Federated-Session-Search.md` §3.3,
//! §5 and §8.1; `specs/Fleet-Session-Archive.md` §4).
//!
//! Both ask one server: the one `--server` names, else this machine's
//! daemon. The server's federated fan-out to executors, and the merge of
//! several servers' results, are not built yet.

use std::fmt::Write as _;

use ah_rest_api_contract::{SessionExcerptResponse, SessionSearchHit, SessionSearchResponse};
use anyhow::Result;

use crate::config::Config;
use crate::rest_cli::{RestTargetArgs, print_json, write_stdout};

/// How results are printed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionOutput {
    /// One row per hit, with the matched snippet under it.
    Table,
    /// The server's response as JSON.
    Json,
}

/// The name a hit's `origin_server` gets: the `--server` (or
/// `--remote-server`) the user named, else `local`.
pub fn queried_server_name(rest: &RestTargetArgs) -> String {
    rest.server
        .clone()
        .or_else(|| rest.remote_server.clone())
        .unwrap_or_else(|| "local".to_string())
}

/// Run a session search against the server `rest` names and print it.
///
/// # Errors
///
/// The server's or the transport's error.
pub async fn run_session_search(
    rest: &RestTargetArgs,
    config: &Config,
    query: &str,
    limit: usize,
    agent: Option<&str>,
    output: SessionOutput,
) -> Result<()> {
    let target = rest.client_or_observe_local_daemon(config).await?;
    let mut response = target.rest_client().search_sessions(query, Some(limit), agent).await?;
    let server = queried_server_name(rest);
    for hit in &mut response.hits {
        match hit {
            SessionSearchHit::AgentHarbor(hit) => {
                hit.origin_server.get_or_insert_with(|| server.clone());
            }
            SessionSearchHit::AgentNative(hit) => {
                hit.origin_server.get_or_insert_with(|| server.clone());
            }
        }
    }
    match output {
        SessionOutput::Json => print_json(&response),
        SessionOutput::Table => write_stdout(render_search_table(&response)),
    }
}

fn shorten(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// The table `ah search --sessions` prints: one row per hit, best first
/// (score, session, agent, kind: `recorded`, `imported` or `native`, origin
/// node, last update, title), then where the match was and the snippet.
pub fn render_search_table(response: &SessionSearchResponse) -> String {
    let mut out = String::new();
    if response.hits.is_empty() {
        let _ = writeln!(out, "No sessions match {:?}.", response.query);
        return out;
    }
    let _ = writeln!(
        out,
        "{:<5}  {:<36}  {:<12}  {:<8}  {:<24}  {:<16}  TITLE",
        "SCORE", "SESSION", "AGENT", "KIND", "ORIGIN", "UPDATED"
    );
    for hit in &response.hits {
        match hit {
            SessionSearchHit::AgentHarbor(hit) => {
                let kind = if hit.imported { "imported" } else { "recorded" };
                let _ = writeln!(
                    out,
                    "{:<5.2}  {:<36}  {:<12}  {:<8}  {:<24}  {:<16}  {}",
                    hit.score,
                    hit.session_id,
                    shorten(&hit.agent_type, 12),
                    kind,
                    shorten(&hit.origin_node, 24),
                    hit.updated_at.format("%Y-%m-%d %H:%M"),
                    shorten(&hit.title, 60),
                );
                let place = hit.matched_in.as_deref().unwrap_or("across the session");
                let _ = writeln!(out, "       matched in {place}: {}", hit.matched_snippet);
                if let Some(cwd) = &hit.working_directory {
                    let _ = writeln!(out, "       cwd: {cwd}");
                }
                if let (Some(host), Some(path)) = (&hit.node_hostname, &hit.native_file_path) {
                    let _ = writeln!(out, "       native: {host}:{path}");
                }
            }
            SessionSearchHit::AgentNative(hit) => {
                let _ = writeln!(
                    out,
                    "{:<5.2}  {:<36}  {:<12}  {:<8}  {:<24}  {:<16}  {}",
                    hit.score,
                    hit.session_id,
                    shorten(&hit.source_agent, 12),
                    "native",
                    shorten(&hit.origin_node, 24),
                    hit.updated_at.format("%Y-%m-%d %H:%M"),
                    shorten(&hit.title, 60),
                );
                let _ = writeln!(out, "       matched: {}", hit.matched_snippet);
            }
        }
    }
    if response.truncated {
        let _ = writeln!(
            out,
            "(more sessions matched than one search verifies; refine the query)"
        );
    }
    out
}

/// Fetch and print the excerpt of one session around `query`.
///
/// # Errors
///
/// The server's or the transport's error.
pub async fn run_session_excerpt(
    rest: &RestTargetArgs,
    config: &Config,
    session_id: &str,
    query: &str,
    context: usize,
    json: bool,
) -> Result<()> {
    let target = rest.client_or_observe_local_daemon(config).await?;
    let excerpt = target
        .rest_client()
        .session_excerpt(session_id, query, Some(context), None)
        .await?;
    if json {
        return print_json(&excerpt);
    }
    write_stdout(render_excerpt(&excerpt))
}

/// The text `ah session show --around` prints.
pub fn render_excerpt(excerpt: &SessionExcerptResponse) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{} ({}): {} match(es) for {:?}",
        excerpt.title, excerpt.agent_type, excerpt.total_matches, excerpt.query
    );
    for window in &excerpt.windows {
        let _ = writeln!(
            out,
            "\n--- turn {} ({}{}) ---",
            window.matched_turn_index,
            window.tier,
            if window.phrase { ", exact" } else { "" }
        );
        for turn in &window.turns {
            let marker = if turn.matched { ">" } else { " " };
            let at = turn.created_at.as_deref().unwrap_or("");
            let _ = writeln!(out, "{marker} [{}] {} {}", turn.turn_index, turn.kind, at);
            for line in turn.text.lines() {
                let _ = writeln!(out, "{marker}     {line}");
            }
        }
    }
    out
}
