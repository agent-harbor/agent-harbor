// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `GET /api/v1/autocomplete` and `GET /api/v1/prompt-history`
//! (specs/REST-Service/API.md § Composer Autocomplete, § Prompt History; the
//! operator, 2026-11-24: "Most of its logic shuold exists in the server. The
//! REST API related to it must be feature complete"). The server tokenizes,
//! sources and ranks with the TUI dashboard's matcher
//! (`ah-composer-complete`), builds each replacement and the ghost text, so a
//! composer only shows and edits.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use ah_composer_complete::nucleo_matcher;
use ah_composer_complete::rank::{CommandCandidate, fuzzy_rank, rank_commands};
use ah_composer_complete::token::{byte_to_utf16_offset, utf16_to_byte_offset};
use ah_composer_complete::{ComposerTrigger, FileIndex, ghost_text, token_at};
use ah_local_db::{TeamContext, TenantContext};
use ah_rest_api_contract::composer_autocomplete::{
    ComposerAutocompleteItem, ComposerAutocompleteItemKind, ComposerAutocompleteQuery,
    ComposerAutocompleteResponse, ComposerAutocompleteTrigger, ComposerGhostText, ComposerMode,
    PromptHistoryItem, PromptHistoryQuery, PromptHistoryResponse,
};
use ah_rest_api_contract::{FilterQuery, SessionEvent};
use axum::{
    Extension, Json,
    extract::{Query, State},
};
use chrono::{DateTime, TimeZone, Utc};

use crate::error::{ServerError, ServerResult};
use crate::handlers::sessions::{require_tenant_session, require_tenant_session_row};
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::services::RepositoryService;
use crate::state::AppState;

/// Rows by default and at most.
const DEFAULT_LIMIT: usize = 25;
const MAX_LIMIT: usize = 50;
/// How long a built file index answers before it is rebuilt (the TUI's
/// refresh interval).
const INDEX_TTL: Duration = Duration::from_secs(5);
/// The shortest needle a term is completed for.
const TERM_MIN_LEN: usize = 2;

fn to_contract(trigger: ComposerTrigger) -> ComposerAutocompleteTrigger {
    match trigger {
        ComposerTrigger::At => ComposerAutocompleteTrigger::At,
        ComposerTrigger::Slash => ComposerAutocompleteTrigger::Slash,
        ComposerTrigger::Backtick => ComposerAutocompleteTrigger::Backtick,
        ComposerTrigger::Term => ComposerAutocompleteTrigger::Term,
    }
}

fn from_contract(trigger: ComposerAutocompleteTrigger) -> ComposerTrigger {
    match trigger {
        ComposerAutocompleteTrigger::At => ComposerTrigger::At,
        ComposerAutocompleteTrigger::Slash => ComposerTrigger::Slash,
        ComposerAutocompleteTrigger::Backtick => ComposerTrigger::Backtick,
        ComposerAutocompleteTrigger::Term => ComposerTrigger::Term,
    }
}

/// What a request completes against.
enum Context {
    /// A repository's checkout (a new task).
    Repository {
        root: PathBuf,
        record: ah_local_db::RepoRecord,
    },
    /// A session's own workspace.
    Session {
        root: PathBuf,
        /// Its repository, when the server knows it (for terms).
        repository: Option<(PathBuf, ah_local_db::RepoRecord)>,
        agent: String,
    },
}

/// A built file index and what of it the agent added (session mode).
#[derive(Clone)]
struct CachedIndex {
    built: Instant,
    index: Arc<FileIndex>,
    added: Arc<HashSet<String>>,
}

fn index_cache() -> &'static Mutex<HashMap<(PathBuf, bool), CachedIndex>> {
    static CACHE: OnceLock<Mutex<HashMap<(PathBuf, bool), CachedIndex>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The tracked files of `root` and their directories (`dir/`).
async fn tracked_paths(root: &Path) -> ServerResult<Vec<String>> {
    let files = RepositoryService::repository_files_at(root).await?;
    let mut paths: HashSet<String> = HashSet::new();
    for file in files {
        let path = file.path.replace('\\', "/");
        let mut dir = path.as_str();
        while let Some(slash) = dir.rfind('/') {
            dir = &dir[..slash];
            if !paths.insert(format!("{dir}/")) {
                break;
            }
        }
        paths.insert(path);
    }
    Ok(paths.into_iter().collect())
}

/// The index of `root`: its tracked files (a checkout), or everything under it
/// with the untracked files marked added (a session's workspace).
async fn file_index(root: &Path, session: bool) -> ServerResult<CachedIndex> {
    let key = (root.to_path_buf(), session);
    if let Some(cached) = index_cache().lock().ok().and_then(|cache| cache.get(&key).cloned()) {
        if cached.built.elapsed() < INDEX_TTL {
            return Ok(cached);
        }
    }
    let built = if session {
        let scan_root = root.to_path_buf();
        let scanned = tokio::task::spawn_blocking(move || {
            ah_composer_complete::file_index::scan_filesystem_entries(&scan_root)
        })
        .await
        .map_err(|error| ServerError::Internal(format!("scan the session workspace: {error}")))?;
        // A workspace that is not a repository has nothing "added": all is its.
        let tracked: HashSet<String> =
            tracked_paths(root).await.map(|p| p.into_iter().collect()).unwrap_or_default();
        let added: HashSet<String> = if tracked.is_empty() {
            HashSet::new()
        } else {
            scanned
                .iter()
                .filter(|p| !p.ends_with('/') && !tracked.contains(*p))
                .cloned()
                .collect()
        };
        CachedIndex {
            built: Instant::now(),
            index: Arc::new(FileIndex::from_paths(scanned)),
            added: Arc::new(added),
        }
    } else {
        CachedIndex {
            built: Instant::now(),
            index: Arc::new(FileIndex::from_paths(tracked_paths(root).await?)),
            added: Arc::new(HashSet::new()),
        }
    };
    if let Ok(mut cache) = index_cache().lock() {
        cache.insert(key, built.clone());
    }
    Ok(built)
}

fn item(
    label: String,
    replacement: String,
    kind: ComposerAutocompleteItemKind,
    detail: Option<String>,
    score: f64,
    keep_open: bool,
) -> ComposerAutocompleteItem {
    ComposerAutocompleteItem {
        label,
        replacement,
        kind,
        detail,
        score,
        keep_open,
    }
}

fn file_items(
    cached: &CachedIndex,
    needle: &str,
    session: bool,
    limit: usize,
) -> Vec<ComposerAutocompleteItem> {
    if needle.is_empty() {
        return Vec::new();
    }
    let mut matcher = nucleo_matcher::Matcher::new(nucleo_matcher::Config::DEFAULT);
    cached
        .index
        .search(needle, &mut matcher, &mut None, limit)
        .into_iter()
        .map(|m| {
            let dir = m.is_dir();
            let added = session && cached.added.contains(&m.path);
            let kind = if dir {
                ComposerAutocompleteItemKind::Directory
            } else if session {
                ComposerAutocompleteItemKind::WorkspaceFile
            } else {
                ComposerAutocompleteItemKind::File
            };
            item(
                m.path.clone(),
                format!("@{}", m.path),
                kind,
                added.then(|| "added in this session".to_string()),
                f64::from(m.score),
                dir,
            )
        })
        .collect()
}

/// The workflows of `root/.agents/workflows` (scripts, `.txt`, `.yaml`).
async fn workflows(root: &Path) -> Vec<(String, Option<String>)> {
    let dir = root.join(".agents").join("workflows");
    tokio::task::spawn_blocking(move || ah_composer_complete::workflows::list_workflow_files(&dir))
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|w| (w.name, w.description))
        .collect()
}

async fn slash_items(
    root: &Path,
    agent: Option<&str>,
    needle: &str,
    limit: usize,
) -> Vec<ComposerAutocompleteItem> {
    let mut matcher = nucleo_matcher::Matcher::new(nucleo_matcher::Config::DEFAULT);
    let mut items = Vec::new();
    // The agent's own commands come first (session mode).
    if let Some(agent) = agent {
        let commands = ah_composer_complete::agent_commands::for_agent(agent);
        let names: Vec<&str> = commands.iter().map(|(name, _)| *name).collect();
        for (i, score) in fuzzy_rank(needle, &names, &mut matcher) {
            let (name, description) = commands[i];
            items.push(item(
                name.to_string(),
                format!("/{name}"),
                ComposerAutocompleteItemKind::AgentCommand,
                Some(description.to_string()),
                f64::from(score),
                false,
            ));
        }
    }
    let workflows = workflows(root).await;
    let names: Vec<&str> = workflows.iter().map(|(name, _)| name.as_str()).collect();
    for (i, score) in fuzzy_rank(needle, &names, &mut matcher) {
        let (name, description) = &workflows[i];
        items.push(item(
            name.clone(),
            format!("/{name}"),
            ComposerAutocompleteItemKind::Workflow,
            description.clone(),
            f64::from(score),
            false,
        ));
    }
    items.truncate(limit);
    items
}

/// The shell commands for `needle` (the text after the backtick).
fn backtick_items(needle: &str, limit: usize) -> Vec<ComposerAutocompleteItem> {
    let path_env = std::env::var("PATH").unwrap_or_default();
    let words: Vec<&str> = needle.split(' ').collect();
    let before = &needle[..needle.len() - words.last().map_or(0, |w| w.len())];
    if words.len() > 1 {
        // A subcommand of a known command (`git ch`).
        return ah_core::autocomplete::complete_shell_commands(&path_env, needle, limit)
            .into_iter()
            .map(|c| {
                let more = !c.subcommands.is_empty();
                let text = format!("{before}{}", c.command);
                item(
                    text.clone(),
                    if more {
                        format!("`{text} ")
                    } else {
                        format!("`{text}`")
                    },
                    ComposerAutocompleteItemKind::Command,
                    more.then(|| c.subcommands.join(", ")),
                    c.relevance_score,
                    more,
                )
            })
            .collect();
    }
    let path_commands =
        ah_core::autocomplete::complete_shell_commands(&path_env, needle, usize::MAX);
    let mut candidates: Vec<CommandCandidate> = ah_composer_complete::shell::BUILTINS
        .iter()
        .map(|(name, _)| CommandCandidate {
            name: (*name).to_string(),
            from_shell: true,
        })
        .collect();
    candidates.extend(path_commands.iter().map(|c| CommandCandidate {
        name: c.command.clone(),
        from_shell: false,
    }));
    rank_commands(needle, &candidates)
        .into_iter()
        .take(limit)
        .map(|i| {
            let name = &candidates[i].name;
            let builtin = ah_composer_complete::shell::builtin_description(name);
            let subcommands = path_commands
                .iter()
                .find(|c| &c.command == name)
                .map(|c| c.subcommands.clone())
                .unwrap_or_default();
            let more = !subcommands.is_empty();
            let detail =
                builtin.map(str::to_string).or_else(|| more.then(|| subcommands.join(", ")));
            item(
                name.clone(),
                if more {
                    format!("`{name} ")
                } else {
                    format!("`{name}`")
                },
                ComposerAutocompleteItemKind::Command,
                detail,
                if name == needle { 1.0 } else { 0.9 },
                more,
            )
        })
        .collect()
}

/// The workspace terms for `needle`, and whether the term index is ready.
async fn term_items(
    service: &RepositoryService,
    tenant: &TenantContext,
    repository: Option<&(PathBuf, ah_local_db::RepoRecord)>,
    needle: &str,
    limit: usize,
) -> ServerResult<(Vec<ComposerAutocompleteItem>, bool)> {
    if needle.chars().count() < TERM_MIN_LEN {
        return Ok((Vec::new(), false));
    }
    let Some((root, record)) = repository else {
        return Ok((Vec::new(), false));
    };
    let terms = service.workspace_terms_enumerator(tenant, record, root).await?;
    let ready = terms.is_ready();
    let outcome = terms.lookup(needle, limit.max(1) * 4);
    let names: Vec<String> = outcome.entries.iter().map(|e| e.term.clone()).collect();
    let ranked = ah_composer_complete::rank::rank_terms(needle, &names);
    Ok((
        ranked
            .into_iter()
            .take(limit)
            .map(|i| {
                let entry = &outcome.entries[i];
                item(
                    entry.term.clone(),
                    entry.term.clone(),
                    ComposerAutocompleteItemKind::Term,
                    None,
                    f64::from(entry.weight),
                    false,
                )
            })
            .collect(),
        !ready,
    ))
}

/// The repository of the caller's scope whose remote is `url`, with its root.
async fn repository_by_url(
    service: &RepositoryService,
    team_ctx: &TeamContext,
    include_org: bool,
    url: &str,
) -> Option<(PathBuf, ah_local_db::RepoRecord)> {
    let records = service.repository_records(team_ctx, include_org).await.ok()?;
    let record = records.into_iter().find(|r| r.remote_url.as_deref() == Some(url))?;
    let root = PathBuf::from(record.root_path.clone()?);
    Some((root, record))
}

/// What a `workspace_id` completes against: the repository of the caller's
/// newest session that names one of the scope's repositories, else the
/// newest registered repository. (No workspace-to-repository mapping exists
/// yet to name a workspace's primary repository.)
async fn most_recent_repository_id(
    state: &AppState,
    service: &RepositoryService,
    team_ctx: &TeamContext,
    include_org: bool,
) -> ServerResult<Option<String>> {
    let records = service.repository_records(team_ctx, include_org).await?;
    let mut sessions = state
        .session_store
        .list_sessions_for_tenant(
            &FilterQuery::default(),
            team_ctx.tenant().org_id().as_str(),
            crate::handlers::sessions::allow_unscoped_sessions(state),
        )
        .await
        .map_err(|error| ServerError::Internal(format!("list sessions: {error:#}")))?;
    sessions.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    for session in &sessions {
        if let Some(url) = session.vcs.repo_url.as_deref() {
            if let Some(record) = records.iter().find(|r| r.remote_url.as_deref() == Some(url)) {
                return Ok(Some(record.id.to_string()));
            }
        }
    }
    Ok(records
        .iter()
        .max_by(|a, b| a.created_at.cmp(&b.created_at))
        .map(|r| r.id.to_string()))
}

/// Handler: `GET /api/v1/autocomplete`.
pub async fn composer_autocomplete(
    State(state): State<AppState>,
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    Query(query): Query<ComposerAutocompleteQuery>,
) -> ServerResult<Json<ComposerAutocompleteResponse>> {
    let limit = query.limit.map_or(DEFAULT_LIMIT, |l| l as usize).clamp(1, MAX_LIMIT);

    // The token: trigger + needle, or line + cursor.
    let (trigger, needle, span) = match (&query.trigger, &query.needle, &query.line) {
        (Some(trigger), Some(needle), None) => {
            (Some(from_contract(*trigger)), needle.clone(), None)
        }
        (None, None, Some(line)) => {
            let cursor =
                query.cursor.map_or(line.len(), |c| utf16_to_byte_offset(line, c as usize));
            match token_at(line, cursor) {
                Some(token) => (
                    Some(token.trigger),
                    token.needle,
                    Some((
                        byte_to_utf16_offset(line, token.start) as u32,
                        byte_to_utf16_offset(line, token.end) as u32,
                    )),
                ),
                None => (None, String::new(), None),
            }
        }
        _ => {
            return Err(ServerError::BadRequest(
                "give the token as `trigger` and `needle`, or as `line` (and `cursor`)".into(),
            ));
        }
    };

    // The context: exactly one of repository, session, workspace.
    let named = [
        query.repository_id.is_some(),
        query.session_id.is_some(),
        query.workspace_id.is_some(),
    ]
    .iter()
    .filter(|named| **named)
    .count();
    if named != 1 {
        return Err(ServerError::BadRequest(
            "name exactly one of `repository_id`, `session_id` and `workspace_id`".into(),
        ));
    }
    let mode = query.mode.unwrap_or(if query.session_id.is_some() {
        ComposerMode::Session
    } else {
        ComposerMode::NewTask
    });
    if mode == ComposerMode::Session && query.session_id.is_none() {
        return Err(ServerError::BadRequest(
            "`mode=session` completes against a `session_id`".into(),
        ));
    }

    let mut response = ComposerAutocompleteResponse {
        trigger: trigger.map(to_contract),
        needle: needle.clone(),
        token_start: span.map(|(start, _)| start),
        token_end: span.map(|(_, end)| end),
        mode,
        items: Vec::new(),
        ghost: None,
        indexing: false,
    };
    let Some(trigger) = trigger else {
        return Ok(Json(response));
    };
    if trigger == ComposerTrigger::Backtick && mode == ComposerMode::Session {
        return Err(ServerError::UnprocessableEntity(
            "trigger-not-offered: a session is not a shell, so `` ` `` offers nothing in session mode"
                .into(),
        ));
    }

    let service = RepositoryService::new(state.db.clone());
    let include_org = principal.can_access_org_level_resources();
    let context = if let Some(session_id) = &query.session_id {
        let internal = require_tenant_session(
            &state,
            team_ctx.tenant(),
            session_id,
            "composer_autocomplete",
        )
        .await?;
        let mount = internal.session.workspace.mount_path.trim().to_string();
        let root = PathBuf::from(&mount);
        if mount.is_empty() || !root.is_dir() {
            return Err(ServerError::Conflict(format!(
                "session-workspace-unavailable: the workspace of session {session_id} is gone"
            )));
        }
        let repository = match internal.session.vcs.repo_url.as_deref() {
            Some(url) => repository_by_url(&service, &team_ctx, include_org, url).await,
            None => None,
        };
        Context::Session {
            root,
            repository,
            agent: internal.session.agent.agent.software.to_string(),
        }
    } else {
        let repository_id = match (&query.repository_id, &query.workspace_id) {
            (Some(id), _) => id.clone(),
            (None, Some(_workspace)) => {
                most_recent_repository_id(&state, &service, &team_ctx, include_org)
                    .await?
                    .ok_or_else(|| {
                        ServerError::NotFound(
                            "repository-not-found: the workspace has no repository".into(),
                        )
                    })?
            }
            _ => unreachable!("exactly one context is named"),
        };
        let (root, record) =
            service.repository_root(&team_ctx, include_org, &repository_id).await?;
        Context::Repository { root, record }
    };

    let (items, indexing) = match (&context, trigger) {
        (Context::Repository { root, .. }, ComposerTrigger::At) => (
            file_items(&file_index(root, false).await?, &needle, false, limit),
            false,
        ),
        (Context::Session { root, .. }, ComposerTrigger::At) => (
            file_items(&file_index(root, true).await?, &needle, true, limit),
            false,
        ),
        (Context::Repository { root, .. }, ComposerTrigger::Slash) => {
            (slash_items(root, None, &needle, limit).await, false)
        }
        (Context::Session { root, agent, .. }, ComposerTrigger::Slash) => {
            (slash_items(root, Some(agent), &needle, limit).await, false)
        }
        (_, ComposerTrigger::Backtick) => (backtick_items(&needle, limit), false),
        (Context::Repository { root, record }, ComposerTrigger::Term) => {
            term_items(
                &service,
                team_ctx.tenant(),
                Some(&(root.clone(), record.clone())),
                &needle,
                limit,
            )
            .await?
        }
        (Context::Session { repository, .. }, ComposerTrigger::Term) => {
            term_items(
                &service,
                team_ctx.tenant(),
                repository.as_ref(),
                &needle,
                limit,
            )
            .await?
        }
    };

    let prefix_len = trigger.prefix().len();
    let completions: Vec<&str> = items
        .iter()
        .map(|i| &i.replacement[prefix_len..])
        .map(|s| s.trim_end_matches('`'))
        .collect();
    response.ghost = ghost_text(&needle, &completions).map(|g| ComposerGhostText {
        shared: g.shared,
        shortest: g.shortest,
    });
    response.items = items;
    response.indexing = indexing;
    Ok(Json(response))
}

/// Unix seconds or milliseconds as a time.
fn event_time(timestamp: u64) -> DateTime<Utc> {
    let ms = if timestamp > 100_000_000_000 {
        timestamp
    } else {
        timestamp * 1000
    };
    Utc.timestamp_millis_opt(ms as i64).single().unwrap_or_default()
}

/// Whether `session_id` is the caller's: its task's recorded creator is
/// `caller`. A deployment that resolves no user (single-user) records none,
/// and every session is the one user's.
async fn created_by_caller(state: &AppState, session_id: &str, caller: Option<&str>) -> bool {
    let Some(caller) = caller else {
        return true;
    };
    let Ok(mut conn) = state.db.pool().acquire().await else {
        return false;
    };
    match ah_local_db::BadgeLedgerStore::session_owner_on(&mut conn, session_id).await {
        Ok(Some(ownership)) => ownership.created_by_user_id.as_deref() == Some(caller),
        _ => false,
    }
}

/// Handler: `GET /api/v1/prompt-history`.
pub async fn prompt_history(
    State(state): State<AppState>,
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    Query(query): Query<PromptHistoryQuery>,
) -> ServerResult<Json<PromptHistoryResponse>> {
    let limit = query.limit.map_or(50, |l| l as usize).clamp(1, 200);
    let mode = query.mode.unwrap_or(if query.session_id.is_some() {
        ComposerMode::Session
    } else {
        ComposerMode::NewTask
    });
    let caller = principal.user_id.as_deref().map(str::trim).filter(|id| !id.is_empty());
    let mut items: Vec<PromptHistoryItem> = Vec::new();
    match mode {
        ComposerMode::Session => {
            let session_id = query.session_id.as_deref().ok_or_else(|| {
                ServerError::BadRequest("`mode=session` reads a `session_id`'s messages".into())
            })?;
            require_tenant_session_row(&state, team_ctx.tenant(), session_id).await?;
            let events =
                state.session_store.get_session_events(session_id).await.map_err(|error| {
                    ServerError::Internal(format!(
                        "read the events of session {session_id}: {error:#}"
                    ))
                })?;
            for event in events {
                let SessionEvent::UserInput(input) = event else {
                    continue;
                };
                if input.input_type != b"text" {
                    continue;
                }
                let author = input.user_id.as_deref().map(String::from_utf8_lossy);
                if let (Some(caller), Some(author)) = (caller, author.as_deref()) {
                    if author != caller {
                        continue;
                    }
                }
                let text = String::from_utf8_lossy(&input.content).trim().to_string();
                if text.is_empty() {
                    continue;
                }
                items.push(PromptHistoryItem {
                    text,
                    at: event_time(input.timestamp),
                    session_id: Some(session_id.to_string()),
                });
            }
        }
        ComposerMode::NewTask => {
            let service = RepositoryService::new(state.db.clone());
            let repo_url = match &query.repository_id {
                Some(id) => {
                    let (_, record) = service
                        .repository_root(&team_ctx, principal.can_access_org_level_resources(), id)
                        .await?;
                    record.remote_url.clone()
                }
                None => None,
            };
            let sessions = state
                .session_store
                .list_sessions_for_tenant(
                    &FilterQuery::default(),
                    team_ctx.tenant().org_id().as_str(),
                    crate::handlers::sessions::allow_unscoped_sessions(&state),
                )
                .await
                .map_err(|error| ServerError::Internal(format!("list sessions: {error:#}")))?;
            for session in sessions {
                if let (Some(want), Some(have)) = (&repo_url, &session.vcs.repo_url) {
                    if want != have {
                        continue;
                    }
                } else if repo_url.is_some() {
                    continue;
                }
                if !created_by_caller(&state, &session.id, caller).await {
                    continue;
                }
                let text = session.task.prompt.trim().to_string();
                if text.is_empty() {
                    continue;
                }
                items.push(PromptHistoryItem {
                    text,
                    at: session.created_at,
                    session_id: Some(session.id.clone()),
                });
            }
            // The operator's first messages of new Manager conversations.
            if repo_url.is_none() {
                for (text, at) in state
                    .config
                    .manager_conversations
                    .first_operator_messages(Some(team_ctx.tenant().org_id().as_str()))
                {
                    items.push(PromptHistoryItem {
                        text,
                        at,
                        session_id: None,
                    });
                }
            }
        }
    }
    items.sort_by(|a, b| b.at.cmp(&a.at));
    items.dedup_by(|a, b| a.text == b.text);
    items.truncate(limit);
    Ok(Json(PromptHistoryResponse { items }))
}
