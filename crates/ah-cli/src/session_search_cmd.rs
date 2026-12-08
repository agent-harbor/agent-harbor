// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah search --sessions` and `ah session show --around`: the client side of
//! the server's session search (`specs/Federated-Session-Search.md` §3.3,
//! §5 and §8.1; `specs/Fleet-Session-Archive.md` §4).
//!
//! Both read their query in the session-search language first
//! ([`crate::session_search_query`], HSS3) and ask the server only for a
//! query it serves. The output forms (`--format table|json|jsonl`,
//! `--count`, `--ids-only`), their schema version, the resume hand-off of
//! each hit (FSA7) and the exit statuses are `specs/CLI/search.md`,
//! "Session search output" and "Exit status".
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
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::config::Config;
use crate::history_cmd::client::{HistoryClient, path_segment, query_string};
use crate::rest_cli::{
    RestTargetArgs, TargetEndpoint, print_json, resolve_auth, resolve_target_endpoint,
    write_stderr_line, write_stdout, write_stdout_line,
};
use crate::session_search_query::{
    EXCERPT_ENDPOINT, ErrorDocument, HubRequest, QueryProblem, SCHEMA_VERSION, SEARCH_ENDPOINT,
    plan_hub_request, render_problems, with_flag_operators,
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

/// How results are printed (`--format`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionOutput {
    /// One row per hit, with the matched snippet under it.
    Table,
    /// One JSON document ([`SCHEMA_VERSION`]).
    Json,
    /// One JSON object per line: a `hit` record per hit, then a `summary`.
    Jsonl,
}

/// What is printed of the hits: all of them, their count (`--count`) or
/// their session ids (`--ids-only`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionView {
    /// Every field of every hit.
    Hits,
    /// The number of hits.
    Count,
    /// One session id per hit.
    Ids,
}

/// The exit status of a search that found sessions (also the status of a
/// successful `--help-query`).
pub const EXIT_HITS: i32 = 0;
/// The exit status of a request that failed (transport or server).
pub const EXIT_FAILED: i32 = 1;
/// The exit status of a refused query: a language error, an operator the
/// hub does not serve, or a misuse of the flags. The hub is not asked.
pub const EXIT_USAGE: i32 = 2;
/// The exit status of a search that ran and found no session.
pub const EXIT_NO_HITS: i32 = 3;

/// A session search or excerpt that ends with a status other than success:
/// no hits ([`EXIT_NO_HITS`]), a refused query ([`EXIT_USAGE`]) or a failed
/// request that was already reported in the output's form
/// ([`EXIT_FAILED`]). The command has printed what it had to; `main` prints
/// `message` on stderr, when there is one, and exits with `status`
/// (`specs/CLI/search.md`, "Exit status").
#[derive(Debug)]
pub struct SessionSearchExit {
    /// The process exit status.
    pub status: i32,
    /// A line for stderr, when the output has not said it.
    pub message: Option<String>,
}

impl std::fmt::Display for SessionSearchExit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.message {
            Some(message) => f.write_str(message),
            None => write!(f, "session search ended with status {}", self.status),
        }
    }
}

impl std::error::Error for SessionSearchExit {}

impl SessionSearchExit {
    fn quiet(status: i32) -> anyhow::Error {
        Self {
            status,
            message: None,
        }
        .into()
    }
}

/// The name a hit's `origin_server` gets: the `--server` (or
/// `--remote-server`) the user named, else `local`.
pub fn queried_server_name(rest: &RestTargetArgs) -> String {
    rest.server
        .clone()
        .or_else(|| rest.remote_server.clone())
        .unwrap_or_else(|| "local".to_string())
}

/// The `ah` flags that name the server `rest` names, for a printed command:
/// `--server <name>` or `--remote-server <name>`, never a credential.
fn server_flags(rest: &RestTargetArgs) -> String {
    match (&rest.server, &rest.remote_server) {
        (Some(server), _) => format!(" --server {}", shell_words::quote(server)),
        (None, Some(server)) => format!(" --remote-server {}", shell_words::quote(server)),
        (None, None) => String::new(),
    }
}

/// The command that continues a session the server holds in its agent
/// (`specs/Fleet-Session-Archive.md` §5, FSA7): `ah session resume <id>
/// --agent <agent>`, for the agents archived resume launches (Claude Code
/// and Codex); `None` for another agent.
pub fn archived_resume_command(
    rest: &RestTargetArgs,
    session_id: &str,
    agent: &str,
) -> Option<String> {
    crate::session_resume_archived::ARCHIVED_RESUME_AGENTS
        .contains(&agent)
        .then(|| {
            format!(
                "ah session resume{} {} --agent {}",
                server_flags(rest),
                shell_words::quote(session_id),
                shell_words::quote(agent)
            )
        })
}

/// The command that continues a hit (FSA7; FSA7b for a native session found
/// in place, which the executor holding it resumes one turn at a time), or
/// `None` when its agent has no resume the CLI launches.
pub fn resume_command(rest: &RestTargetArgs, hit: &SessionSearchHit) -> Option<String> {
    match hit {
        SessionSearchHit::AgentHarbor(hit) => {
            archived_resume_command(rest, &hit.session_id, &hit.agent_type)
        }
        SessionSearchHit::AgentNative(hit) => {
            let agent = hit.source_agent.as_str();
            (hit.resumable && crate::session_resume_archived::ARCHIVED_RESUME_AGENTS.contains(&agent))
                .then(|| {
                    format!(
                        "ah session resume{} --native {} --executor {} --non-interactive --message '<next turn>'",
                        server_flags(rest),
                        shell_words::quote(&format!("{agent}:{}", hit.session_id)),
                        shell_words::quote(&hit.origin_node),
                    )
                })
        }
    }
}

/// One `ah search --sessions` request, as the command line gave it.
#[derive(Debug, Clone)]
pub struct SessionSearchRequest<'a> {
    /// The query words as typed, joined by spaces.
    pub query: &'a str,
    /// `--agent`, a shorthand for `agent:`.
    pub agent: Option<&'a str>,
    /// Hits to ask for.
    pub limit: usize,
    /// `--format`.
    pub output: SessionOutput,
    /// `--count`, `--ids-only` or neither.
    pub view: SessionView,
}

/// What the command asked the hub, echoed in the machine-readable output.
#[derive(Debug, Clone, Serialize)]
struct RequestEcho<'a> {
    /// The free text sent as `q`.
    q: &'a str,
    /// The `agent` parameter sent.
    agent: Option<&'a str>,
    /// The `limit` parameter sent.
    limit: usize,
    /// The server asked (`local` for this machine's daemon).
    server: &'a str,
}

/// A hit of the machine-readable output: the hub's §5 hit and the command
/// that continues it.
#[derive(Debug, Serialize)]
struct HitRecord<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    record: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    schema_version: Option<u32>,
    #[serde(flatten)]
    hit: &'a SessionSearchHit,
    resume_command: Option<String>,
}

/// The `--format json` document, and with `record: "summary"` the last line
/// of `--format jsonl`.
#[derive(Debug, Serialize)]
struct SearchDocument<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    record: Option<&'static str>,
    schema_version: u32,
    /// The query the command parsed: the words and the flags' operators.
    query: &'a str,
    request: &'a RequestEcho<'a>,
    total_hits: usize,
    truncated: bool,
    elapsed_ms: u64,
    index_features: &'a [String],
    unserved: &'a [ah_rest_api_contract::SessionSearchUnserved],
    suggestions: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    hits: Option<Vec<HitRecord<'a>>>,
}

/// The machine-readable form of `--count` (with `count`) and `--ids-only`
/// (with `ids`).
#[derive(Debug, Serialize)]
struct CountOrIds<'a> {
    schema_version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ids: Option<Vec<&'a str>>,
    truncated: bool,
}

/// Print a refused query in the output's form and return the usage status.
fn refuse_query(query: &str, problems: &[QueryProblem], output: SessionOutput) -> anyhow::Error {
    let printed = match output {
        SessionOutput::Table => write_stderr_line(render_problems(query, problems).trim_end()),
        SessionOutput::Json | SessionOutput::Jsonl => print_error_document(query, problems, output),
    };
    match printed {
        Ok(()) => SessionSearchExit::quiet(EXIT_USAGE),
        Err(error) => error,
    }
}

fn print_error_document(
    query: &str,
    problems: &[QueryProblem],
    output: SessionOutput,
) -> Result<()> {
    let document = ErrorDocument {
        schema_version: SCHEMA_VERSION,
        query,
        errors: problems,
    };
    match output {
        SessionOutput::Jsonl => {
            let mut value = serde_json::to_value(&document)?;
            if let Some(object) = value.as_object_mut() {
                object.insert("record".to_string(), serde_json::Value::from("error"));
            }
            write_stdout_line(serde_json::to_string(&value)?)
        }
        _ => print_json(&document),
    }
}

/// Run a session search against the server `rest` names and print it.
///
/// The query is parsed and mapped onto what the hub serves first
/// ([`plan_hub_request`]); a refused query is printed with its problems and
/// the hub is not asked.
///
/// # Errors
///
/// [`SessionSearchExit`] for no hits, a refused query, or a failed request
/// already reported as JSON; otherwise the server's or the transport's
/// error.
pub async fn run_session_search(
    rest: &RestTargetArgs,
    config: &Config,
    request: &SessionSearchRequest<'_>,
) -> Result<()> {
    let query = with_flag_operators(request.query, request.agent);
    let planned = match plan_hub_request(&query, SEARCH_ENDPOINT) {
        Ok(planned) => planned,
        Err(problems) => return Err(refuse_query(&query, &problems, request.output)),
    };
    let fetched = fetch_session_search(rest, config, &planned, request.limit).await;
    let mut response = match fetched {
        Ok(response) => response,
        Err(error) if request.output != SessionOutput::Table => {
            let message = format!("{error:#}");
            print_error_document(
                &query,
                &[QueryProblem::request_failed(message.clone())],
                request.output,
            )?;
            return Err(SessionSearchExit {
                status: EXIT_FAILED,
                message: Some(message),
            }
            .into());
        }
        Err(error) => return Err(error),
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
    let echo = RequestEcho {
        q: &planned.q,
        agent: planned.agent.as_deref(),
        limit: request.limit,
        server: &server,
    };
    print_search(rest, &query, &echo, &response, request)?;
    if response.hits.is_empty() {
        return Err(SessionSearchExit::quiet(EXIT_NO_HITS));
    }
    Ok(())
}

/// `GET /api/v1/search/sessions` with the planned `q` and `agent`.
async fn fetch_session_search(
    rest: &RestTargetArgs,
    config: &Config,
    planned: &HubRequest,
    limit: usize,
) -> Result<SessionSearchResponse> {
    match local_data_client(rest, config).await? {
        Some(client) => {
            let query = query_string(&[
                ("q", Some(planned.q.clone())),
                ("limit", Some(limit.to_string())),
                ("agent", planned.agent.clone()),
            ]);
            get_typed(&client, &format!("api/v1/search/sessions?{query}")).await
        }
        None => {
            let target = rest.client_or_observe_local_daemon(config).await?;
            Ok(target
                .rest_client()
                .search_sessions(&planned.q, Some(limit), planned.agent.as_deref())
                .await?)
        }
    }
}

/// Print a search's response in the request's form.
fn print_search(
    rest: &RestTargetArgs,
    query: &str,
    echo: &RequestEcho<'_>,
    response: &SessionSearchResponse,
    request: &SessionSearchRequest<'_>,
) -> Result<()> {
    let machine = request.output != SessionOutput::Table;
    let print_doc = |doc: &CountOrIds<'_>| -> Result<()> {
        if request.output == SessionOutput::Jsonl {
            write_stdout_line(serde_json::to_string(doc)?)
        } else {
            print_json(doc)
        }
    };
    match request.view {
        SessionView::Count if machine => print_doc(&CountOrIds {
            schema_version: SCHEMA_VERSION,
            count: Some(response.hits.len()),
            ids: None,
            truncated: response.truncated,
        }),
        SessionView::Count => write_stdout_line(response.hits.len().to_string()),
        SessionView::Ids if machine => print_doc(&CountOrIds {
            schema_version: SCHEMA_VERSION,
            count: None,
            ids: Some(response.hits.iter().map(SessionSearchHit::session_id).collect()),
            truncated: response.truncated,
        }),
        SessionView::Ids => {
            let mut out = String::new();
            for hit in &response.hits {
                let _ = writeln!(out, "{}", hit.session_id());
            }
            write_stdout(out)
        }
        SessionView::Hits => match request.output {
            SessionOutput::Table => write_stdout(render_search_table_with(response, |hit| {
                resume_command(rest, hit)
            })),
            SessionOutput::Json => {
                let hits = response
                    .hits
                    .iter()
                    .map(|hit| HitRecord {
                        record: None,
                        schema_version: None,
                        hit,
                        resume_command: resume_command(rest, hit),
                    })
                    .collect();
                print_json(&summary(query, echo, response, None, Some(hits)))
            }
            SessionOutput::Jsonl => {
                let mut out = String::new();
                for hit in &response.hits {
                    let record = HitRecord {
                        record: Some("hit"),
                        schema_version: Some(SCHEMA_VERSION),
                        hit,
                        resume_command: resume_command(rest, hit),
                    };
                    let _ = writeln!(out, "{}", serde_json::to_string(&record)?);
                }
                let _ = writeln!(
                    out,
                    "{}",
                    serde_json::to_string(&summary(query, echo, response, Some("summary"), None))?
                );
                write_stdout(out)
            }
        },
    }
}

fn summary<'a>(
    query: &'a str,
    echo: &'a RequestEcho<'a>,
    response: &'a SessionSearchResponse,
    record: Option<&'static str>,
    hits: Option<Vec<HitRecord<'a>>>,
) -> SearchDocument<'a> {
    SearchDocument {
        record,
        schema_version: SCHEMA_VERSION,
        query,
        request: echo,
        total_hits: response.total_hits,
        truncated: response.truncated,
        elapsed_ms: response.elapsed_ms,
        index_features: &response.index_features,
        unserved: &response.unserved,
        suggestions: &response.suggestions,
        hits,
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
    render_search_table_with(response, |_| None)
}

/// [`render_search_table`], with a `resume:` line under each hit that
/// `resume` gives a command for (FSA7).
pub fn render_search_table_with(
    response: &SessionSearchResponse,
    resume: impl Fn(&SessionSearchHit) -> Option<String>,
) -> String {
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
        if let Some(command) = resume(hit) {
            let _ = writeln!(out, "       resume: {command}");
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

/// `ah session show --around` in JSON: the hub's excerpt and the command
/// that continues the session.
#[derive(Debug, Serialize)]
struct ExcerptDocument<'a> {
    #[serde(flatten)]
    excerpt: &'a SessionExcerptResponse,
    resume_command: Option<String>,
}

/// Fetch and print the excerpt of one session around `query`, and the
/// command that continues the session (FSA7).
///
/// `query` is read in the session-search language and must be plain words,
/// the only thing the excerpt endpoint serves
/// ([`crate::session_search_query::EXCERPT_ENDPOINT`]); a refused query is
/// printed with its problems and the hub is not asked.
///
/// # Errors
///
/// [`SessionSearchExit`] for a refused query or a session where nothing
/// matches; otherwise the server's or the transport's error.
pub async fn run_session_excerpt(
    rest: &RestTargetArgs,
    config: &Config,
    session_id: &str,
    query: &str,
    context: usize,
    json: bool,
) -> Result<()> {
    let output = if json {
        SessionOutput::Json
    } else {
        SessionOutput::Table
    };
    let planned = match plan_hub_request(query, EXCERPT_ENDPOINT) {
        Ok(planned) => planned,
        Err(problems) => return Err(refuse_query(query, &problems, output)),
    };
    let excerpt: SessionExcerptResponse = match local_data_client(rest, config).await? {
        Some(client) => {
            let params = query_string(&[
                ("around", Some(planned.q.clone())),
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
                .session_excerpt(session_id, &planned.q, Some(context), None)
                .await?
        }
    };
    let resume = archived_resume_command(rest, &excerpt.session_id, &excerpt.agent_type);
    if json {
        print_json(&ExcerptDocument {
            excerpt: &excerpt,
            resume_command: resume,
        })?;
    } else {
        let mut text = render_excerpt(&excerpt);
        match resume {
            Some(command) => {
                let _ = writeln!(text, "\nContinue this session: {command}");
            }
            None => {
                let _ = writeln!(
                    text,
                    "\nNo resume command: `ah session resume --agent` continues {} sessions, and this one is {}.",
                    crate::session_resume_archived::ARCHIVED_RESUME_AGENTS.join(" and "),
                    excerpt.agent_type
                );
            }
        }
        write_stdout(text)?;
    }
    if excerpt.total_matches == 0 {
        return Err(SessionSearchExit::quiet(EXIT_NO_HITS));
    }
    Ok(())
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
