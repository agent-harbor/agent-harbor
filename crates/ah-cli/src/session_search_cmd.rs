// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah search --sessions` and `ah session show --around`: the client side of
//! the server's session search (`specs/Federated-Session-Search.md` §3.3,
//! §5 and §8.1; `specs/Fleet-Session-Archive.md` §4).
//!
//! Both ask one server: the one `--server` names, else this machine's
//! daemon. The server's federated fan-out to executors, and the merge of
//! several servers' results, are not built yet.
//!
//! On this machine's daemon both routes are data endpoints of the
//! `session-history` source (`specs/Sensitive-Data-Sources.md` § "Daemon
//! authentication as implemented (SDS5)"), which refuse an unauthenticated
//! caller. Without an explicit REST credential the commands therefore reach
//! the daemon the way `ah history` does
//! ([`crate::history_cmd::client::HistoryClient`]): with the session's
//! capability token on the daemon's session listener inside a session, and
//! otherwise with a connection-bound GUI token minted over the control
//! socket, which the daemon revokes when the command exits. A remote
//! `--server`, or an explicit `--api-key`/`--bearer-token`, keeps the REST
//! credential it names.

use std::fmt::Write as _;

use ah_rest_api_contract::{
    AgentHarborSessionHit, SessionExcerptResponse, SessionSearchHit, SessionSearchResponse,
};
use ah_rest_client::AuthMethod;
use anyhow::{Context as _, Result};
use serde::de::DeserializeOwned;

use crate::config::Config;
use crate::history_cmd::client::{HistoryClient, path_segment, query_string};
use crate::rest_cli::{
    RestTargetArgs, TargetEndpoint, print_json, resolve_auth, resolve_target_endpoint, write_stdout,
};

/// The data client of this machine's daemon, when the commands should use
/// one: no remote server is named and no REST credential is given (see the
/// module docs). `None` keeps the REST target and its credential.
async fn local_data_client(
    rest: &RestTargetArgs,
    config: &Config,
) -> Result<Option<HistoryClient>> {
    let local = matches!(
        resolve_target_endpoint(rest, config),
        TargetEndpoint::LocalDaemon
    );
    if !local || !matches!(resolve_auth(rest).method, AuthMethod::None) {
        return Ok(None);
    }
    HistoryClient::connect().await.map(Some)
}

/// `GET` `path_and_query` with `client` and decode the success body.
async fn get_typed<T: DeserializeOwned>(client: &HistoryClient, path_and_query: &str) -> Result<T> {
    let body = client.get(path_and_query).await?;
    serde_json::from_value(body).context("decoding the daemon's response")
}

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
    let mut response: SessionSearchResponse = match local_data_client(rest, config).await? {
        Some(client) => {
            let query = query_string(&[
                ("q", Some(query.to_string())),
                ("limit", Some(limit.to_string())),
                ("agent", agent.map(str::to_string)),
            ]);
            get_typed(&client, &format!("api/v1/search/sessions?{query}")).await?
        }
        None => {
            let target = rest.client_or_observe_local_daemon(config).await?;
            target.rest_client().search_sessions(query, Some(limit), agent).await?
        }
    };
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
/// (score, session, agent, kind: `harbor` for a session the server holds or
/// `native` for one found in place, origin node, last update, title), then
/// where the match was and the snippet, the working directory, and the
/// session's provenance where it has one (the host it came from, the id its
/// agent gave it and its native path; Fleet-Session-Archive.md §4 "CLI").
pub fn render_search_table(response: &SessionSearchResponse) -> String {
    let mut out = String::new();
    if response.hits.is_empty() {
        let _ = writeln!(out, "No sessions match {:?}.", response.query);
        write_coverage(&mut out, response);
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
                let _ = writeln!(
                    out,
                    "{:<5.2}  {:<36}  {:<12}  {:<8}  {:<24}  {:<16}  {}",
                    hit.score,
                    hit.session_id,
                    shorten(&hit.agent_type, 12),
                    "harbor",
                    shorten(&hit.origin_node, 24),
                    hit.updated_at.format("%Y-%m-%d %H:%M"),
                    shorten(&hit.title, 60),
                );
                let place = hit.matched_in.as_deref().unwrap_or("across the session");
                let _ = writeln!(out, "       matched in {place}: {}", hit.matched_snippet);
                if let Some(cwd) = &hit.working_directory {
                    let _ = writeln!(out, "       cwd: {cwd}");
                }
                if let Some(provenance) = provenance_line(hit) {
                    let _ = writeln!(out, "       {provenance}");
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
    write_coverage(&mut out, response);
    out
}

/// What the server's index could not serve, and its did-you-mean
/// suggestions (`specs/Encrypted-Chat-History-Database.md`, "Index features
/// are configurable").
fn write_coverage(out: &mut String, response: &SessionSearchResponse) {
    for part in &response.unserved {
        let _ = writeln!(
            out,
            "(not fully searched: {}; needs {})",
            part.reason, part.needs
        );
    }
    if !response.suggestions.is_empty() {
        let _ = writeln!(out, "Did you mean: {}?", response.suggestions.join(", "));
    }
}

/// The provenance line of a hit whose session states one: `native:` followed
/// by the host, the native path and the native session id, each where
/// present; `None` for a session without provenance.
fn provenance_line(hit: &AgentHarborSessionHit) -> Option<String> {
    let mut parts = Vec::new();
    match (&hit.node_hostname, &hit.native_file_path) {
        (Some(host), Some(path)) => parts.push(format!("{host}:{path}")),
        (Some(host), None) => parts.push(host.clone()),
        (None, Some(path)) => parts.push(path.clone()),
        (None, None) => {}
    }
    if let Some(native_id) = &hit.native_session_id {
        parts.push(format!("(native id {native_id})"));
    }
    (!parts.is_empty()).then(|| format!("native: {}", parts.join(" ")))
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
    let excerpt: SessionExcerptResponse = match local_data_client(rest, config).await? {
        Some(client) => {
            let params = query_string(&[
                ("around", Some(query.to_string())),
                ("context", Some(context.to_string())),
            ]);
            get_typed(
                &client,
                &format!(
                    "api/v1/sessions/{}/excerpt?{params}",
                    path_segment(session_id)
                ),
            )
            .await?
        }
        None => {
            let target = rest.client_or_observe_local_daemon(config).await?;
            target
                .rest_client()
                .session_excerpt(session_id, query, Some(context), None)
                .await?
        }
    };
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
