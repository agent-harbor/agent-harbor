// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which native sessions the audit reads.
//!
//! Each agent's store directories are those of
//! `specs/Federated-Session-Search.md` §4, searched with the same discovery
//! as `ah session-file list` ([`discover_session_files_with`]), without its
//! interactive file cap. A SQLite store holding many sessions (OpenCode
//! `opencode.db`, Goose `sessions.db`) becomes one job per session; a
//! session of such a store with no messages is `empty` and needs no job. A
//! file written to within the last [`QUIET_PERIOD`] is left out and counted
//! as `active`, the same rule the import applies
//! (`specs/Fleet-Session-Archive.md` §3 "Exclusions"): its writer may be mid-record.
//!
//! AntiGravity keeps a conversation as a transcript (`brain/<id>/…`), a
//! trajectory store (`conversations/<id>.db`, or the IDE's sealed `.pb`), or
//! both, and the Antigravity app, the IDE and the IDE's demo-mode backup hold
//! copies of the same conversations in their own data roots. Each
//! conversation is audited once ([`keep_one_copy_per_agy_conversation`]);
//! every other copy is counted as `duplicate-copy`.
//!
//! Goose 1.10+ imports each legacy `sessions/<id>.jsonl` into `sessions.db`
//! and leaves the file in place; a file whose every message the store's
//! session holds is counted as `duplicate-copy` and the store's session is
//! audited ([`is_imported_goose_legacy_session`]).
//!
//! OpenCode keeps a session in its legacy JSON storage, in a SQLite store,
//! or in both (its JSON-to-SQLite migration copies the JSON storage and
//! leaves it in place), and in more than one store when builds of several
//! release channels ran. Its files are planned together through
//! [`OpenCodeSessionIndex`], which keeps one copy per session; every other
//! copy is counted as `duplicate-copy`, never audited a second time.
//!
//! A pre-0.4x Gemini CLI `session-*.json` that a later Gemini CLI migrated to
//! the `.jsonl` beside it is counted as `duplicate-copy` too
//! ([`is_migrated_legacy_session_document`]).
//!
//! A store file that is, by its name and place, no session (Claude Code's
//! workflow journal, Grok's search index, Gemini CLI's project marker; see
//! `ah_agents::session_watchers::store_layout`) is never planned, and is
//! counted as `not-a-session:<what it is>`. A Grok session directory with a
//! `summary.json` and no transcript is settled here from its summary
//! ([`plan_grok_transcriptless`]): empty when it counts no message, a failure
//! otherwise.

use std::collections::{BTreeMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use ah_agents::agy_session::source::{AgyDataRoots, AgyResolveOptions, running_agy_data_roots};
use ah_agents::copilot_chat_session;
use ah_agents::cursor_session::{self, CursorSourceKind};
use ah_agents::session_pollution::{PollutionFacts, PollutionRoots, TestPollution};
use ah_agents::session_watchers::{
    CursorSessionWatcher, GooseSessionWatcher, OpenCodeSessionCopy, OpenCodeSessionIndex,
    OpenCodeSessionWatcher, ZedSessionWatcher, grok_sessions_without_transcript,
    is_migrated_legacy_session_document, is_zcode_session_store, non_session_store_file,
    recorded_time_span_ms,
};
use ah_agents::windsurf_session;
use ah_agents::zed_session::{self, ZedStoreFile};

pub(crate) use super::session_audit::SessionOutcome;
use super::session_audit::{AuditJob, SessionAudit};
use super::structure::{self, UNRECORDED_VERSION, file_extension};
use crate::session_file_cmd::{
    DiscoveredSessionFile, LazyAgyRoots, SessionFileAgent, discover_session_files_with,
    keep_one_copy_per_agy_conversation,
};

/// A file modified more recently than this is still being written.
pub(crate) const QUIET_PERIOD: Duration = Duration::from_secs(60);

/// Whose stores to read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StoreLocations {
    /// The home directory the stores are under.
    pub(crate) home: PathBuf,
    /// Honor the agents' store-relocating variables (`CLAUDE_CONFIG_DIR`,
    /// `CODEX_HOME`, `COPILOT_HOME`, `GEMINI_DIR`, and OpenCode's
    /// `XDG_DATA_HOME` and, on Windows, `LOCALAPPDATA`) and running `agy`
    /// processes' data roots. Off for `--root`, which names a home to read
    /// exactly: every variable then reads as unset, so a Windows per-user
    /// directory takes its default place under the home (`%LOCALAPPDATA%` is
    /// `<root>\AppData\Local`, `%APPDATA%` is `<root>\AppData\Roaming`).
    pub(crate) honor_environment: bool,
}

impl StoreLocations {
    /// The invoking user's own stores, as both `ah session-file audit`
    /// (without `--root`) and `ah session import` discover them: under the
    /// native agent store home
    /// ([`ah_core::user_home::resolve_native_agent_store_home`]: `USERPROFILE`
    /// on Windows, whatever `HOME` says, and `$HOME` on unix), honoring the
    /// agents' store-relocating variables.
    pub(crate) fn of_invoking_user() -> anyhow::Result<Self> {
        use anyhow::Context as _;
        Ok(Self {
            home: ah_core::user_home::resolve_native_agent_store_home()
                .context("cannot determine the home directory")?,
            honor_environment: true,
        })
    }

    /// `variable` from the process environment, when it is honored.
    fn env_var(&self, variable: &str) -> Option<OsString> {
        self.honor_environment.then(|| std::env::var_os(variable)).flatten()
    }

    /// The directories holding `agent`'s sessions.
    pub(crate) fn store_dirs(&self, agent: SessionFileAgent) -> Vec<PathBuf> {
        self.store_dirs_with_env(agent, &|variable| self.env_var(variable))
    }

    /// [`Self::store_dirs`], with the store-relocating variables looked up
    /// in `env` (tests pass a fixed environment).
    fn store_dirs_with_env(
        &self,
        agent: SessionFileAgent,
        env: &dyn Fn(&str) -> Option<OsString>,
    ) -> Vec<PathBuf> {
        let env_dir =
            |variable: &str| env(variable).filter(|value| !value.is_empty()).map(PathBuf::from);
        let home = &self.home;
        match agent {
            SessionFileAgent::ClaudeCode => {
                let config = env_dir("CLAUDE_CONFIG_DIR").unwrap_or_else(|| home.join(".claude"));
                vec![config.join("projects")]
            }
            SessionFileAgent::Codex => {
                let codex_home = env_dir("CODEX_HOME").unwrap_or_else(|| home.join(".codex"));
                // Codex moves archived threads out of `sessions/`.
                vec![
                    codex_home.join("sessions"),
                    codex_home.join("archived_sessions"),
                ]
            }
            SessionFileAgent::Goose => vec![ah_core::agent_paths::goose_sessions_dir(home)],
            // OpenCode honours `XDG_DATA_HOME` on every platform; its default
            // directory, and on Windows `%LOCALAPPDATA%\opencode`, are read as
            // well (`ah_core::agent_paths`).
            SessionFileAgent::Opencode => {
                ah_core::agent_paths::opencode_data_dir_candidates(home, env)
            }
            SessionFileAgent::Grok => vec![home.join(".grok/sessions")],
            SessionFileAgent::Gemini => {
                let gemini = env_dir("GEMINI_DIR").unwrap_or_else(|| home.join(".gemini"));
                vec![gemini.join("tmp")]
            }
            SessionFileAgent::Qwen => vec![home.join(".qwen/projects")],
            SessionFileAgent::Copilot => {
                let copilot = env_dir("COPILOT_HOME").unwrap_or_else(|| home.join(".copilot"));
                vec![copilot.join("session-state")]
            }
            // A conversation's transcript is under `brain/`, its trajectory
            // store under `conversations/`; one with no transcript is read
            // from the store (FSA2m classes M4, M5).
            SessionFileAgent::AntiGravity => self
                .agy_roots()
                .roots()
                .iter()
                .flat_map(|root| [root.path.join("brain"), root.path.join("conversations")])
                .collect(),
            // The CLI's stores (`CURSOR_CONFIG_DIR`, `XDG_CONFIG_HOME`), the
            // agent transcripts (`CURSOR_DATA_DIR`) and the IDE's global
            // state database (`ah_agents::cursor_session::paths`).
            SessionFileAgent::Cursor => {
                let env = |variable: &str| {
                    env(variable).map(|value| value.to_string_lossy().into_owned())
                };
                let mut dirs = cursor_session::paths::cli_chats_dirs(home, &env);
                dirs.extend(cursor_session::paths::transcript_project_dirs(home, &env));
                dirs.extend(cursor_session::paths::ide_global_storage_dirs(home, &env));
                dirs
            }
            // Every VS Code (and Insiders) window's `chatSessions/` and
            // `chatEditingSessions/`, and the global empty-window and
            // transferred sessions (`ah_agents::copilot_chat_session::paths`).
            SessionFileAgent::CopilotChat => {
                let env = |variable: &str| {
                    env(variable).map(|value| value.to_string_lossy().into_owned())
                };
                copilot_chat_session::paths::store_dirs(home, &env)
            }
            // Each channel's `cascade/` and `implicit/`
            // (`ah_agents::windsurf_session`).
            SessionFileAgent::Windsurf => windsurf_session::store_dirs(home),
            // Zed's `threads/` and `conversations/` (`ah_agents::zed_session`).
            SessionFileAgent::Zed => {
                let env = |variable: &str| {
                    env(variable).map(|value| value.to_string_lossy().into_owned())
                };
                zed_session::store_dirs(home, &env)
            }
            // Muse keeps its data under `$XDG_DATA_HOME/muse` on macOS as
            // on Linux (`specs/3rd-Party-Agents/Muse.md`, "Where are chat
            // sessions stored?").
            SessionFileAgent::Muse => {
                let data =
                    env_dir("XDG_DATA_HOME").unwrap_or_else(|| home.join(".local").join("share"));
                vec![data.join("muse").join("sessions")]
            }
            // ZCode's data root is `ZCODE_DATA_BASE_DIR`, else the home
            // (`docs/research/ZCode-Session-File-Format.md`). The store holds
            // every session of that root; it is read as one source, its most
            // recently updated session (per-session planning is ZCode
            // campaign M10's, with the writer).
            SessionFileAgent::Zcode => {
                let root = env_dir("ZCODE_DATA_BASE_DIR").unwrap_or_else(|| home.to_path_buf());
                vec![root.join(".zcode").join("cli").join("db")]
            }
            // MiniMax Code's data dir is `MINIMAX_DATA_DIR`, else `~/.minimax`
            // (`docs/research/MiniMax-Code-Session-File-Format.md`); each
            // session is a dated directory below `v2/sessions/`.
            SessionFileAgent::MinimaxCode => {
                let root = env_dir("MINIMAX_DATA_DIR").unwrap_or_else(|| home.join(".minimax"));
                vec![root.join("v2").join("sessions")]
            }
        }
    }

    fn agy_roots(&self) -> AgyDataRoots {
        if self.honor_environment {
            // `agy`'s own rule (`gemini_dir_for_current_user`: `GEMINI_DIR`,
            // else `~/.gemini`), with `~` this discovery's home rather than
            // the profile's known folder, so every store is read under one
            // home.
            let gemini_dir = self
                .env_var("GEMINI_DIR")
                .filter(|dir| !dir.is_empty())
                .map_or_else(|| self.home.join(".gemini"), PathBuf::from);
            let process_roots = running_agy_data_roots(&gemini_dir);
            AgyDataRoots::from_parts(Some(&gemini_dir), &[], process_roots)
        } else {
            AgyDataRoots::from_parts(Some(&self.home.join(".gemini")), &[], Vec::new())
        }
    }
}

/// How discovery recognizes `agent`'s files under its store directories:
/// by the agent's file-name pattern, or by the path-based inference
/// (`infer_agent_type_from_path`) when the pattern alone is too broad
/// (OpenCode accepts any `.json`, which `storage/message/` and
/// `storage/part/` are full of; Qwen any `.jsonl`).
fn discovery_filter(agent: SessionFileAgent) -> Option<SessionFileAgent> {
    match agent {
        SessionFileAgent::Opencode | SessionFileAgent::Qwen => None,
        _ => Some(agent),
    }
}

/// One session to audit, with what the report needs about its file.
#[derive(Debug, Clone)]
pub(crate) struct PlannedSession {
    pub(crate) job: AuditJob,
    /// The file's size; a store's sessions share one file.
    pub(crate) bytes: u64,
    /// AntiGravity: the conversation has no `transcript_full.jsonl`.
    pub(crate) lossy: bool,
}

/// A session and its audit. The path stays in the process: reports never
/// name files.
#[derive(Debug, Clone)]
pub(crate) struct AuditedSession {
    pub(crate) agent: SessionFileAgent,
    pub(crate) path: PathBuf,
    pub(crate) bytes: u64,
    pub(crate) lossy: bool,
    pub(crate) audit: SessionAudit,
}

/// What discovery found.
#[derive(Debug, Default)]
pub(crate) struct Plan {
    pub(crate) jobs: Vec<PlannedSession>,
    /// Sessions settled without a worker: stores that could not be listed
    /// (failed), and store sessions with no messages (empty).
    pub(crate) settled: Vec<AuditedSession>,
    /// `(agent, reason)` → files left out.
    pub(crate) skipped: BTreeMap<(SessionFileAgent, String), u64>,
    /// Store directories present, per agent.
    pub(crate) store_dirs_present: BTreeMap<SessionFileAgent, u64>,
    /// Every file in the store directories, by extension, per agent. A
    /// store whose files discovery does not recognize as sessions shows up
    /// here and nowhere else (a new layout the converters do not read yet).
    pub(crate) store_files: BTreeMap<SessionFileAgent, BTreeMap<String, u64>>,
}

impl Plan {
    fn skip(&mut self, agent: SessionFileAgent, reason: impl Into<String>) {
        *self.skipped.entry((agent, reason.into())).or_default() += 1;
    }
}

/// What [`plan`] needs besides where to look.
pub(crate) struct PlanContext<'a> {
    /// Each job's read-and-convert limit.
    pub(crate) timeout_secs: u64,
    /// "Now", for the quiet period.
    pub(crate) now: SystemTime,
    /// For sessions settled here rather than by a worker.
    pub(crate) roots: &'a PollutionRoots,
    /// Canonical directories discovery never enters: a store directory
    /// whose canonical path lies under one is left out as
    /// `agent-harbor-home`. The import passes Agent Harbor's own agent homes
    /// (`$AH_HOME/agents`), whose sessions the recorder already uploaded
    /// (`specs/Fleet-Session-Archive.md` §3 "Exclusions"); the audit passes
    /// none.
    pub(crate) excluded_roots: &'a [PathBuf],
}

/// Find every session of `agents` under `locations`.
pub(crate) fn plan(
    agents: &[SessionFileAgent],
    locations: &StoreLocations,
    context: &PlanContext<'_>,
) -> Plan {
    let mut plan = Plan::default();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    // Symlinks into these roots are followed (`antigravity-cli/brain/<id>`
    // links into the `--app_data_dir` root).
    let agy_flag_roots: Vec<PathBuf> =
        locations.agy_roots().roots().iter().map(|root| root.path.clone()).collect();
    let lazy_roots = LazyAgyRoots::new(&agy_flag_roots);
    for &agent in agents {
        // OpenCode's files, planned together once all are found.
        let mut opencode_files: Vec<PathBuf> = Vec::new();
        // AntiGravity's, kept one per conversation across its data roots.
        let mut agy_files: Vec<DiscoveredSessionFile> = Vec::new();
        // Cursor's, kept one per conversation across its stores.
        let mut cursor_files: Vec<PathBuf> = Vec::new();
        // VS Code Copilot Chat's, kept one per session across its copies.
        let mut copilot_chat_files: Vec<PathBuf> = Vec::new();
        for dir in distinct_existing_dirs(locations.store_dirs(agent)) {
            let canonical = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
            if context.excluded_roots.iter().any(|root| canonical.starts_with(root)) {
                plan.skip(agent, "agent-harbor-home");
                continue;
            }
            *plan.store_dirs_present.entry(agent).or_default() += 1;
            census_store_files(&mut plan, agent, &dir);
            if agent == SessionFileAgent::Grok {
                plan_grok_transcriptless(&mut plan, &dir, context);
            }
            let discovered = match discover_session_files_with(
                &dir,
                discovery_filter(agent),
                &lazy_roots,
                AgyResolveOptions::default(),
                None,
            ) {
                Ok(discovered) => discovered,
                Err(error) => {
                    plan.skip(
                        agent,
                        format!("discovery-error:{}", discovery_error_class(&error)),
                    );
                    continue;
                }
            };
            for file in discovered.into_iter().filter(|file| file.agent == agent) {
                let key = std::fs::canonicalize(&file.path).unwrap_or_else(|_| file.path.clone());
                if !seen.insert(key) {
                    continue;
                }
                if agent == SessionFileAgent::Gemini
                    && is_migrated_legacy_session_document(&file.path)
                {
                    plan.skip(agent, "duplicate-copy");
                    continue;
                }
                if agent == SessionFileAgent::Opencode {
                    opencode_files.push(file.path);
                    continue;
                }
                if agent == SessionFileAgent::AntiGravity {
                    agy_files.push(file);
                    continue;
                }
                if agent == SessionFileAgent::Cursor {
                    cursor_files.push(file.path);
                    continue;
                }
                if agent == SessionFileAgent::CopilotChat {
                    copilot_chat_files.push(file.path);
                    continue;
                }
                if agent == SessionFileAgent::Goose && is_imported_goose_legacy_session(&file.path)
                {
                    plan.skip(agent, "duplicate-copy");
                    continue;
                }
                plan_file(
                    &mut plan,
                    agent,
                    file.path,
                    file.lossy_fallback.is_some(),
                    context,
                );
            }
        }
        if !opencode_files.is_empty() {
            plan_opencode(&mut plan, opencode_files, context);
        }
        if !agy_files.is_empty() {
            // The same conversation as a transcript and a store, or in
            // several data roots: one is audited, the others are counted.
            let (kept, duplicates) = keep_one_copy_per_agy_conversation(agy_files);
            for _ in 0..duplicates {
                plan.skip(agent, "duplicate-copy");
            }
            for file in kept {
                let lossy = file.lossy_fallback.is_some();
                plan_file(&mut plan, agent, file.path, lossy, context);
            }
        }
        if !cursor_files.is_empty() {
            // A transcript of a conversation whose store is read is a copy
            // (`ah_agents::cursor_session::keep_one_copy_per_conversation`).
            let (kept, duplicates) = cursor_session::keep_one_copy_per_conversation(cursor_files);
            for _ in 0..duplicates {
                plan.skip(agent, "duplicate-copy");
            }
            for path in kept {
                plan_file(&mut plan, agent, path, false, context);
            }
        }
        if !copilot_chat_files.is_empty() {
            // A session's flat file beside its log, or a transferred copy, is
            // a copy (`ah_agents::copilot_chat_session::paths::keep_one_copy_per_session`).
            let (kept, duplicates) =
                copilot_chat_session::paths::keep_one_copy_per_session(copilot_chat_files);
            for _ in 0..duplicates {
                plan.skip(agent, "duplicate-copy");
            }
            for path in kept {
                plan_file(&mut plan, agent, path, false, context);
            }
        }
    }
    plan
}

/// Plan OpenCode's discovered files: one job per session, whichever of
/// OpenCode's stores hold it ([`OpenCodeSessionIndex`]).
///
/// The index lists every store and JSON session file, including those
/// written to within the [`QUIET_PERIOD`], so that a session whose chosen
/// copy is not active is still known to be held there; a session whose
/// chosen copy is in an active file is left out, and the file is counted
/// once as `active`. A session with no messages is `empty` (from a store
/// row and a JSON file alike), and every copy not chosen is counted as
/// `duplicate-copy`.
fn plan_opencode(plan: &mut Plan, files: Vec<PathBuf>, context: &PlanContext<'_>) {
    let agent = SessionFileAgent::Opencode;
    let mut sizes: BTreeMap<PathBuf, u64> = BTreeMap::new();
    let mut active: HashSet<PathBuf> = HashSet::new();
    for path in files {
        let Ok(metadata) = std::fs::metadata(&path) else {
            plan.skip(agent, "vanished");
            continue;
        };
        if modified_within(&path, is_sqlite_store(&path), context.now, QUIET_PERIOD) {
            active.insert(path.clone());
        }
        sizes.insert(path, metadata.len());
    }
    let mut index = OpenCodeSessionIndex::build(sizes.keys().cloned());
    let failed_stores = std::mem::take(&mut index.failed_stores);
    let bytes = |path: &Path| sizes.get(path).copied().unwrap_or_default();
    // Each active file that holds something to audit, counted once.
    let mut left_active: HashSet<PathBuf> = HashSet::new();
    let job = |path: &Path,
               sqlite_session_id: Option<String>,
               store_cwd: Option<String>,
               store_version: Option<String>,
               store_times_ms: Vec<i64>| PlannedSession {
        job: AuditJob {
            agent,
            path: path.to_path_buf(),
            sqlite_session_id,
            store_cwd,
            store_version,
            store_times_ms,
            timeout_secs: context.timeout_secs,
        },
        bytes: bytes(path),
        lossy: false,
    };
    let settled = |path: &Path,
                   version: Option<&str>,
                   pollution: Option<TestPollution>,
                   outcome: SessionOutcome| AuditedSession {
        agent,
        path: path.to_path_buf(),
        bytes: bytes(path),
        lossy: false,
        audit: SessionAudit::ended(
            version
                .and_then(structure::version)
                .unwrap_or_else(|| UNRECORDED_VERSION.to_string()),
            pollution,
            outcome,
        ),
    };
    for (store, sessions) in &index.stores {
        if *sessions == 0 {
            plan.skip(agent, "empty-store");
        } else if active.contains(store) {
            left_active.insert(store.clone());
        }
    }
    for failure in failed_stores {
        if active.contains(&failure.store) {
            // Mid-write; the next run reads it.
            left_active.insert(failure.store);
            continue;
        }
        let class = super::session_audit::error_class(&anyhow::Error::new(failure.error));
        plan.settled.push(settled(
            &failure.store,
            None,
            None,
            SessionOutcome::ParseFailed {
                class: format!("store:{class}"),
            },
        ));
    }
    for path in &index.unindexed {
        if active.contains(path) {
            left_active.insert(path.clone());
        } else {
            plan.jobs.push(job(path, None, None, None, Vec::new()));
        }
    }
    for _ in index.shadowed_copies() {
        plan.skip(agent, "duplicate-copy");
    }
    for session in &index.sessions {
        let path = session.copy.path();
        if active.contains(path) {
            left_active.insert(path.to_path_buf());
            continue;
        }
        if session.message_count == 0 && !session.unreadable {
            // Nothing to convert: not a converter failure. Classified here,
            // since no worker reads it.
            let mut facts = PollutionFacts::default();
            if let Some(cwd) = &session.cwd {
                facts.add_cwd(Path::new(cwd));
            }
            plan.settled.push(settled(
                path,
                session.version.as_deref(),
                context.roots.classify(&facts),
                SessionOutcome::Empty,
            ));
            continue;
        }
        plan.jobs.push(match &session.copy {
            OpenCodeSessionCopy::Sqlite { store } => job(
                store,
                Some(session.id.clone()),
                session.cwd.clone(),
                session.version.clone(),
                // The row's `time_created` and `time_updated`: its messages
                // and parts are rows too, which the audit does not scan.
                recorded_time_span_ms([session.time_created, session.time_updated]),
            ),
            // The worker reads the file's own version and directory.
            OpenCodeSessionCopy::Json { path } => job(path, None, None, None, Vec::new()),
        });
    }
    for _ in &left_active {
        plan.skip(agent, "active");
    }
}

/// Whether `path` is a legacy Goose JSONL session that Goose 1.10+ imported
/// into the `sessions.db` beside it, every message of it: that store's
/// session is audited, and the file is a `duplicate-copy`
/// ([`GooseSessionWatcher::sqlite_store_holds_legacy_session`]). A file that
/// holds more than the store's session, or a store that cannot be read,
/// leaves the file to be audited on its own.
fn is_imported_goose_legacy_session(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension == "jsonl")
        && GooseSessionWatcher::sqlite_store_holds_legacy_session(path).unwrap_or(false)
}

/// Whether the VS Code chat session at `path` reads as a session with no
/// request.
fn copilot_chat_session_is_empty(path: &Path) -> bool {
    copilot_chat_session::read_document(path).is_ok_and(|(document, _)| {
        document
            .get("requests")
            .and_then(serde_json::Value::as_array)
            .is_some_and(Vec::is_empty)
    })
}

fn is_sqlite_store(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension == "db")
        || CursorSourceKind::of_path(path) == Some(CursorSourceKind::IdeStore)
        // Zed's legacy LMDB store holds many threads too, read by id
        // (`ah_agents::zed_session`).
        || ZedStoreFile::of_path(path) == Some(ZedStoreFile::LegacyThreadsLmdb)
        // ZCode's `db.sqlite` holds every session of its home, in WAL mode.
        || is_zcode_session_store(&path.to_string_lossy())
}

fn plan_file(
    plan: &mut Plan,
    agent: SessionFileAgent,
    path: PathBuf,
    lossy: bool,
    context: &PlanContext<'_>,
) {
    // Test-only, inert unless `AH_SESSION_AUDIT_FAULT` asks for it: crash
    // the parent here, the way a fault in the store-listing code below
    // would (`fault_injection`).
    super::session_audit::fault_injection::inject_while_planning_if_requested(&path);
    let Ok(metadata) = std::fs::metadata(&path) else {
        plan.skip(agent, "vanished");
        return;
    };
    let is_store = is_sqlite_store(&path);
    if modified_within(&path, is_store, context.now, QUIET_PERIOD) {
        plan.skip(agent, "active");
        return;
    }
    let job = |sqlite_session_id: Option<String>,
               store_cwd: Option<String>,
               store_times_ms: Vec<i64>| PlannedSession {
        job: AuditJob {
            agent,
            path: path.clone(),
            sqlite_session_id,
            store_cwd,
            store_version: None,
            store_times_ms,
            timeout_secs: context.timeout_secs,
        },
        bytes: metadata.len(),
        lossy,
    };
    if agent == SessionFileAgent::CopilotChat && copilot_chat_session_is_empty(&path) {
        // A VS Code chat session with no request (a chat view opened and
        // left; VS Code persists those too) has nothing to convert: empty,
        // not failed. A file that cannot be read is left to its worker,
        // which reports why.
        let mut facts = PollutionFacts::default();
        if let Some(cwd) = copilot_chat_session::paths::workspace_folder(&path).path {
            facts.add_cwd(&cwd);
        }
        plan.settled.push(AuditedSession {
            agent,
            path: path.clone(),
            bytes: metadata.len(),
            lossy: false,
            audit: SessionAudit::ended(
                UNRECORDED_VERSION.to_string(),
                context.roots.classify(&facts),
                SessionOutcome::Empty,
            ),
        });
        return;
    }
    if agent == SessionFileAgent::Zed
        && ZedStoreFile::of_path(&path) == Some(ZedStoreFile::TextThread)
        && zed_session::read_session(&path, None).is_ok_and(|read| read.message_count == 0)
    {
        // A text thread with no message text has nothing to convert:
        // empty, not failed (it records no working directory). One that
        // cannot be read is left to its worker, which reports why.
        plan.settled.push(AuditedSession {
            agent,
            path: path.clone(),
            bytes: metadata.len(),
            lossy: false,
            audit: SessionAudit::ended(
                UNRECORDED_VERSION.to_string(),
                context.roots.classify(&PollutionFacts::default()),
                SessionOutcome::Empty,
            ),
        });
        return;
    }
    if !is_store {
        plan.jobs.push(job(None, None, Vec::new()));
        return;
    }
    let settled = |outcome: SessionOutcome, pollution: Option<TestPollution>| AuditedSession {
        agent,
        path: path.clone(),
        bytes: metadata.len(),
        lossy: false,
        audit: SessionAudit::ended(UNRECORDED_VERSION.to_string(), pollution, outcome),
    };
    let cursor_kind = (agent == SessionFileAgent::Cursor)
        .then(|| CursorSourceKind::of_path(&path))
        .flatten();
    if cursor_kind == Some(CursorSourceKind::CliStore) {
        // One conversation per store. A store without a message, superseded
        // ones included (a chat opened and left), has nothing to convert:
        // empty, not failed. A store that cannot be read is left to its
        // worker, which reports why.
        if let Ok(read) =
            cursor_session::read_cli_store(&path, cursor_session::CliReadMode::Complete)
        {
            if read.message_count == 0 {
                let mut facts = PollutionFacts::default();
                for record in &read.records {
                    if let Ok(record) = serde_json::from_str::<serde_json::Value>(&record.json) {
                        facts.observe_record(&record);
                    }
                }
                plan.settled.push(settled(
                    SessionOutcome::Empty,
                    context.roots.classify(&facts),
                ));
                return;
            }
        }
        plan.jobs.push(job(None, None, Vec::new()));
        return;
    }
    if agent == SessionFileAgent::Zcode {
        // ZCode's store has OpenCode's `session`/`message` tables. It is read
        // as one source, its most recently updated session (per-session
        // planning is ZCode campaign M10's, with the writer), so it has
        // nothing to convert when it holds no session (`empty-store`, a store
        // ZCode created and never ran a session in) or when that session
        // holds no message (`empty`). A store that cannot be listed is left
        // to its worker, which reports why.
        match OpenCodeSessionWatcher::list_sqlite_sessions(&path) {
            Ok(sessions) if sessions.is_empty() => plan.skip(agent, "empty-store"),
            Ok(sessions) if sessions[0].message_count == 0 => {
                let mut facts = PollutionFacts::default();
                if let Some(cwd) = &sessions[0].cwd {
                    facts.add_cwd(Path::new(cwd));
                }
                plan.settled.push(settled(
                    SessionOutcome::Empty,
                    context.roots.classify(&facts),
                ));
            }
            _ => plan.jobs.push(job(None, None, Vec::new())),
        }
        return;
    }
    let sessions = match agent {
        SessionFileAgent::Goose => GooseSessionWatcher::list_sqlite_sessions(&path)
            .map_err(|error| super::session_audit::error_class(&anyhow::Error::new(error))),
        // The Cursor IDE's `state.vscdb`: one session per conversation.
        SessionFileAgent::Cursor if cursor_kind == Some(CursorSourceKind::IdeStore) => {
            CursorSessionWatcher::list_sqlite_sessions(&path)
                .map_err(|error| error.class().to_string())
        }
        // Zed's `threads.db` and legacy LMDB store: one session per thread.
        // An LMDB thread that `threads.db` beside it also holds is the
        // original of the copy Zed's migration made, which is the one read
        // (`ah_agents::zed_session`).
        SessionFileAgent::Zed => ZedSessionWatcher::list_sqlite_sessions(&path)
            .map(|sessions| without_migrated_zed_threads(plan, &path, sessions))
            .map_err(|error| error.class().to_string()),
        // No other agent keeps a multi-session SQLite store here (OpenCode's
        // are planned by `plan_opencode`); its converter decides what a
        // `.db` is.
        _ => {
            plan.jobs.push(job(None, None, Vec::new()));
            return;
        }
    };
    let sessions = match sessions {
        Ok(sessions) => sessions,
        Err(class) => {
            plan.settled.push(settled(
                SessionOutcome::ParseFailed {
                    class: format!("store:{class}"),
                },
                None,
            ));
            return;
        }
    };
    if sessions.is_empty() {
        plan.skip(agent, "empty-store");
    }
    for session in sessions {
        if session.message_count == 0 {
            // Nothing to convert: not a converter failure. Classified here,
            // since no worker reads it.
            let mut facts = PollutionFacts::default();
            if let Some(cwd) = &session.cwd {
                facts.add_cwd(Path::new(cwd));
            }
            plan.settled.push(settled(
                SessionOutcome::Empty,
                context.roots.classify(&facts),
            ));
        } else {
            plan.jobs.push(job(
                Some(session.id),
                session.cwd,
                session.recorded_times_ms,
            ));
        }
    }
}

/// Take the census of `agent`'s store directory `dir`: count its files by
/// extension ([`count_files_by_extension`]), and count each of its files that
/// is, by its name and place, none of `agent`'s sessions
/// ([`non_session_store_file`]) as skipped with the reason
/// `not-a-session:<what it is>`. Discovery never plans those files; counting
/// them says they were seen, and why they were not read.
fn census_store_files(plan: &mut Plan, agent: SessionFileAgent, dir: &Path) {
    let agent_type = agent.to_agent_type();
    let mut not_sessions: Vec<&'static str> = Vec::new();
    let mut zed_files: Vec<(PathBuf, ZedStoreFile)> = Vec::new();
    count_files_by_extension(dir, plan.store_files.entry(agent).or_default(), |path| {
        if let Some(kind) = non_session_store_file(path).filter(|kind| kind.agent() == agent_type) {
            not_sessions.push(kind.reason());
        }
        if agent == SessionFileAgent::Zed {
            if let Some(kind) = ZedStoreFile::of_path(path) {
                zed_files.push((path.to_path_buf(), kind));
            }
        }
    });
    for reason in not_sessions {
        plan.skip(agent, format!("not-a-session:{reason}"));
    }
    for (path, kind) in zed_files {
        census_zed_store_file(plan, &path, kind);
    }
}

/// Count the threads of Zed's abandoned bincode LMDB store
/// (`threads-db.0.mdb`, `ah_agents::zed_session`: counted, never converted)
/// as `unsupported-format:zed-bincode-thread` each (a store with none as
/// `empty-store`, one that cannot be parsed as
/// `unsupported-format:zed-bincode-thread-store`). Every other Zed store is
/// read by the workers.
fn census_zed_store_file(plan: &mut Plan, path: &Path, kind: ZedStoreFile) {
    let agent = SessionFileAgent::Zed;
    let Some(format) = kind.unsupported_format() else {
        return;
    };
    match zed_session::count_lmdb_threads(path) {
        Ok(0) => plan.skip(agent, "empty-store"),
        Ok(threads) => {
            for _ in 0..threads {
                plan.skip(agent, format!("unsupported-format:{format}"));
            }
        }
        Err(_) => plan.skip(agent, format!("unsupported-format:{format}-store")),
    }
}

/// `sessions` of the Zed store at `path` without the legacy LMDB threads
/// that the `threads.db` beside it also holds: Zed's migration copied them
/// there (`ah_agents::zed_session`), and that copy is the one audited. Each
/// one left out is counted as `duplicate-copy`. A `threads.db` that cannot
/// be read leaves every LMDB thread in, so that a damaged store never costs
/// a thread.
fn without_migrated_zed_threads(
    plan: &mut Plan,
    path: &Path,
    sessions: Vec<ah_agents::session_watchers::SqliteStoreSession>,
) -> Vec<ah_agents::session_watchers::SqliteStoreSession> {
    if ZedStoreFile::of_path(path) != Some(ZedStoreFile::LegacyThreadsLmdb) {
        return sessions;
    }
    let migrated = path
        .parent()
        .and_then(Path::parent)
        .map(|threads| threads.join("threads.db"))
        .filter(|db| db.is_file())
        .and_then(|db| zed_session::thread_ids(&db).ok())
        .unwrap_or_default();
    sessions
        .into_iter()
        .filter(|session| {
            let copied = migrated.contains(&session.id);
            if copied {
                plan.skip(SessionFileAgent::Zed, "duplicate-copy");
            }
            !copied
        })
        .collect()
}

/// Plan Grok's session directories that hold a `summary.json` and no
/// transcript ([`grok_sessions_without_transcript`]); those with a transcript
/// are planned from it. Grok writes the summary when a session starts and
/// the transcript with its first message, so a summary whose message counts
/// are zero is an `empty` session (classified as test pollution by its
/// working directory, as an empty store session is). A summary that counts
/// messages without a transcript is a lost transcript, and a summary that
/// cannot be read says nothing about one: both are failures
/// (`read:transcript-missing`, `read:summary-unreadable`), never dropped. A
/// summary written to within the [`QUIET_PERIOD`] is left out as `active`.
fn plan_grok_transcriptless(plan: &mut Plan, sessions_root: &Path, context: &PlanContext<'_>) {
    let agent = SessionFileAgent::Grok;
    let sessions = match grok_sessions_without_transcript(sessions_root) {
        Ok(sessions) => sessions,
        Err(error) => {
            let class = discovery_error_class(&anyhow::Error::new(error));
            plan.skip(agent, format!("discovery-error:{class}"));
            return;
        }
    };
    for session in sessions {
        let Ok(metadata) = std::fs::metadata(&session.summary_path) else {
            plan.skip(agent, "vanished");
            continue;
        };
        if modified_within(&session.summary_path, false, context.now, QUIET_PERIOD) {
            plan.skip(agent, "active");
            continue;
        }
        let (outcome, pollution) = match &session.summary {
            Ok(summary) if !summary.holds_messages() => {
                let mut facts = PollutionFacts::default();
                if let Some(cwd) = &summary.cwd {
                    facts.add_cwd(Path::new(cwd));
                }
                (SessionOutcome::Empty, context.roots.classify(&facts))
            }
            Ok(_) => (
                SessionOutcome::ParseFailed {
                    class: "read:transcript-missing".to_string(),
                },
                None,
            ),
            Err(_) => (
                SessionOutcome::ParseFailed {
                    class: "read:summary-unreadable".to_string(),
                },
                None,
            ),
        };
        plan.settled.push(AuditedSession {
            agent,
            path: session.summary_path,
            bytes: metadata.len(),
            lossy: false,
            audit: SessionAudit::ended(UNRECORDED_VERSION.to_string(), pollution, outcome),
        });
    }
}

/// The directories of `dirs` that exist, each once: two spellings of one
/// directory (a link, a junction, `..`, a different letter case on Windows)
/// would otherwise have its files counted and its sessions planned twice.
/// OpenCode's candidate directories coincide that way when `XDG_DATA_HOME`
/// is `%LOCALAPPDATA%` in another spelling, or a link joins the two.
fn distinct_existing_dirs(dirs: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    dirs.into_iter()
        .filter(|dir| dir.is_dir())
        .filter(|dir| seen.insert(std::fs::canonicalize(dir).unwrap_or_else(|_| dir.clone())))
        .collect()
}

/// Count the files under `dir` by extension (lower-cased; `<none>`; an
/// extension not in the known list is `<other>`, see
/// [`file_extension`]), without following symlinks, and show each file's
/// path to `visit`. Names are never kept: they may be named after a working
/// directory or a prompt, and so may the part of a name after its last dot.
fn count_files_by_extension(
    dir: &Path,
    counts: &mut BTreeMap<String, u64>,
    mut visit: impl FnMut(&Path),
) {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                stack.push(entry.path());
            } else if file_type.is_file() {
                let path = entry.path();
                visit(&path);
                let extension = path
                    .extension()
                    .map(|extension| file_extension(&extension.to_string_lossy()).to_string())
                    .unwrap_or_else(|| "<none>".to_string());
                *counts.entry(extension).or_default() += 1;
            }
        }
    }
}

/// Whether `path` (and, for a SQLite store, its write-ahead log) was
/// modified within `period` before `now`.
fn modified_within(path: &Path, is_store: bool, now: SystemTime, period: Duration) -> bool {
    let recent = |path: &Path| {
        std::fs::metadata(path)
            .and_then(|metadata| metadata.modified())
            .ok()
            .is_some_and(|modified| {
                // A modification time in the future is as live as it gets.
                now.duration_since(modified).map_or(true, |age| age < period)
            })
    };
    if recent(path) {
        return true;
    }
    if is_store {
        let mut wal = path.as_os_str().to_os_string();
        wal.push("-wal");
        return recent(Path::new(&wal));
    }
    false
}

/// A class for a discovery failure, without its message (which names a
/// directory, and project directories are named after working directories).
fn discovery_error_class(error: &anyhow::Error) -> String {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<std::io::Error>())
        .map(|io| format!("io:{:?}", io.kind()))
        .unwrap_or_else(|| "other".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, content: &str) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, content).expect("write");
    }

    fn context(now: SystemTime) -> PlanContext<'static> {
        static ROOTS: std::sync::OnceLock<PollutionRoots> = std::sync::OnceLock::new();
        PlanContext {
            timeout_secs: 5,
            now,
            roots: ROOTS.get_or_init(PollutionRoots::for_current_host),
            excluded_roots: &[],
        }
    }

    fn locations(home: &Path) -> StoreLocations {
        StoreLocations {
            home: home.to_path_buf(),
            honor_environment: false,
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn root_mode_reads_only_the_given_home() {
        let home = Path::new("/synthetic/home");
        let dirs = locations(home).store_dirs(SessionFileAgent::Codex);
        assert_eq!(
            dirs,
            vec![
                home.join(".codex/sessions"),
                home.join(".codex/archived_sessions")
            ]
        );
        let agy = locations(home).store_dirs(SessionFileAgent::AntiGravity);
        // Every data root's transcripts and trajectory stores, the IDE's
        // demo-mode backup last (FSA2m M4, M5).
        let expected: Vec<PathBuf> = [
            "antigravity",
            "antigravity-cli",
            "antigravity-ide",
            "antigravity-backup",
        ]
        .into_iter()
        .flat_map(|root| {
            [
                home.join(".gemini").join(root).join("brain"),
                home.join(".gemini").join(root).join("conversations"),
            ]
        })
        .collect();
        assert_eq!(agy, expected);
    }

    /// Write `text` to this test's own log under
    /// `target/test-logs/session-file-audit-discovery/`, returning its path
    /// for a failure message.
    fn test_log(name: &str, text: &str) -> String {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/session-file-audit-discovery")
            .join(uuid::Uuid::new_v4().to_string())
            .join(format!("{name}.log"));
        let written = std::fs::create_dir_all(path.parent().expect("log dir"))
            .and_then(|()| std::fs::write(&path, text));
        format!(
            "log: {} ({} bytes, written: {written:?})",
            path.display(),
            text.len()
        )
    }

    /// An absolute path on this platform (`C:\…` on Windows).
    fn rooted(tail: &str) -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(format!(r"C:\{}", tail.replace('/', r"\")))
        } else {
            PathBuf::from(format!("/{tail}"))
        }
    }

    /// FSA2w W1: OpenCode's stores are read where OpenCode keeps them. Under
    /// `--root` no variable is honored and `%LOCALAPPDATA%` is
    /// `<root>\AppData\Local` on Windows (only there); with the environment
    /// honored, `XDG_DATA_HOME` comes first and the default is still read.
    /// Before the fix the audit read `<home>/.local/share/opencode` alone.
    #[test]
    #[serial_test::parallel(env)]
    fn opencode_store_dirs_follow_where_opencode_keeps_its_data() {
        let home = rooted("synthetic/home");
        let root_mode = locations(&home).store_dirs(SessionFileAgent::Opencode);
        let data_home = rooted("synthetic/xdg-data");
        let honored = StoreLocations {
            home: home.clone(),
            honor_environment: true,
        };
        let env_mode = honored.store_dirs_with_env(SessionFileAgent::Opencode, &|variable| {
            (variable == "XDG_DATA_HOME").then(|| data_home.clone().into_os_string())
        });
        let hint = test_log(
            "opencode_store_dirs_follow_where_opencode_keeps_its_data",
            &format!("root mode: {root_mode:?}\nenv mode: {env_mode:?}\n"),
        );
        let xdg_default = home.join(".local/share/opencode");
        let local_app_data = home.join("AppData/Local/opencode");
        let mut expected_root = vec![xdg_default.clone()];
        if cfg!(windows) {
            expected_root.push(local_app_data.clone());
        }
        assert_eq!(root_mode, expected_root, "{hint}");
        let mut expected_env = vec![data_home.join("opencode"), xdg_default];
        if cfg!(windows) {
            // LOCALAPPDATA is unset in this environment: its default.
            expected_env.push(local_app_data);
        }
        assert_eq!(env_mode, expected_env, "{hint}");
    }

    /// One directory reached through two spellings (here `..`; on a real
    /// host a junction, or `XDG_DATA_HOME` naming `%LOCALAPPDATA%` in another
    /// letter case) is read once, and a missing one not at all.
    #[test]
    #[serial_test::parallel(env)]
    fn a_store_directory_reached_twice_is_read_once() {
        let home = tempfile::tempdir().expect("tempdir");
        let store = home.path().join(".local/share/opencode");
        std::fs::create_dir_all(&store).expect("store dir");
        let dirs = vec![
            store.clone(),
            home.path().join(".local/share/../share/opencode"),
            home.path().join("AppData/Local/opencode"),
        ];
        let distinct = distinct_existing_dirs(dirs.clone());
        let hint = test_log(
            "a_store_directory_reached_twice_is_read_once",
            &format!("candidates: {dirs:?}\ndistinct: {distinct:?}\n"),
        );
        assert_eq!(distinct, vec![store], "{hint}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn recent_files_are_skipped_as_active_and_old_ones_planned() {
        let home = tempfile::tempdir().expect("tempdir");
        let file = home
            .path()
            .join(".claude/projects/-w/0b0e2f8e-0000-4000-8000-000000000001.jsonl");
        write(&file, "{\"type\":\"user\"}\n");
        let now = SystemTime::now();
        let plan_now = plan(
            &[SessionFileAgent::ClaudeCode],
            &locations(home.path()),
            &context(now),
        );
        assert!(plan_now.jobs.is_empty());
        assert_eq!(
            plan_now.skipped.get(&(SessionFileAgent::ClaudeCode, "active".to_string())),
            Some(&1)
        );
        let later = now + QUIET_PERIOD + Duration::from_secs(1);
        let plan_later = plan(
            &[SessionFileAgent::ClaudeCode],
            &locations(home.path()),
            &context(later),
        );
        assert_eq!(plan_later.jobs.len(), 1);
        assert_eq!(plan_later.jobs[0].bytes, 16);
    }

    /// A per-test log (`target/test-logs/session-file-audit-discovery`),
    /// named in assertion messages so a failure points at the full plan.
    struct DiscoveryTestLog {
        path: PathBuf,
    }

    impl DiscoveryTestLog {
        fn new(name: &str) -> Self {
            let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("target/test-logs/session-file-audit-discovery");
            std::fs::create_dir_all(&directory).expect("log dir");
            let path = directory.join(format!(
                "{name}-{}-{}.log",
                std::process::id(),
                uuid::Uuid::new_v4()
            ));
            std::fs::write(&path, format!("test={name}\n")).expect("log");
            Self { path }
        }

        fn plan(&self, plan: &Plan) -> &Self {
            let summary = format!(
                "jobs={:#?}\nsettled={:#?}\nskipped={:#?}\n",
                plan.jobs.iter().map(|job| &job.job).collect::<Vec<_>>(),
                plan.settled
                    .iter()
                    .map(|session| (
                        &session.path,
                        &session.audit.version,
                        &session.audit.outcome
                    ))
                    .collect::<Vec<_>>(),
                plan.skipped
            );
            std::fs::write(&self.path, summary).expect("log");
            self
        }

        fn hint(&self) -> String {
            let bytes = std::fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
            format!("log={} ({bytes} bytes)", self.path.display())
        }
    }

    /// A synthetic OpenCode legacy JSON session `id` with `messages` messages
    /// (one text part each) under `home`.
    fn opencode_json_session(home: &Path, id: &str, messages: usize) -> PathBuf {
        let storage = home.join(".local/share/opencode/storage");
        let session = storage.join("session/prj_1").join(format!("{id}.json"));
        write(
            &session,
            &serde_json::json!({"id": id, "version": "1.1.23", "projectID": "prj_1",
                "directory": "/work/synthetic", "time": {"created": 1, "updated": 2}})
            .to_string(),
        );
        for n in 0..messages {
            let message = format!("msg_{id}_{n}");
            write(
                &storage.join("message").join(id).join(format!("{message}.json")),
                &serde_json::json!({"id": message, "sessionID": id, "role": "user",
                    "time": {"created": 1}})
                .to_string(),
            );
            write(
                &storage.join("part").join(&message).join("prt_1.json"),
                &serde_json::json!({"id": "prt_1", "sessionID": id, "messageID": message,
                    "type": "text", "text": "synthetic"})
                .to_string(),
            );
        }
        session
    }

    /// A synthetic OpenCode SQLite store `name` under `home` holding
    /// `(id, messages)` sessions.
    fn opencode_store(home: &Path, name: &str, sessions: &[(&str, usize)]) -> PathBuf {
        let path = home.join(".local/share/opencode").join(name);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        let conn = rusqlite::Connection::open(&path).expect("open store");
        conn.execute_batch(
            "CREATE TABLE session (id TEXT PRIMARY KEY, directory TEXT, version TEXT, \
             time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL);
             CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, \
             data TEXT NOT NULL, time_created INTEGER NOT NULL);
             CREATE TABLE part (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, \
             message_id TEXT NOT NULL, data TEXT NOT NULL, time_created INTEGER NOT NULL);",
        )
        .expect("schema");
        for (id, messages) in sessions {
            conn.execute(
                "INSERT INTO session VALUES (?1, '/work/synthetic', '1.2.0', 1, 2)",
                [id],
            )
            .expect("session");
            for n in 0..*messages {
                conn.execute(
                    "INSERT INTO message VALUES (?1, ?2, '{\"role\":\"user\"}', ?3)",
                    rusqlite::params![format!("msg_{id}_{n}"), id, n as i64],
                )
                .expect("message");
            }
        }
        path
    }

    fn opencode_plan(home: &Path) -> Plan {
        let later = SystemTime::now() + QUIET_PERIOD + Duration::from_secs(1);
        plan(
            &[SessionFileAgent::Opencode],
            &locations(home),
            &context(later),
        )
    }

    /// FSA2m class M2: OpenCode's migration left session `ses_A` in both the
    /// JSON storage and `opencode-stable.db`. The audit reads it once, from
    /// the store, and counts the JSON copy as a duplicate; a session only the
    /// JSON storage holds is still read from it.
    #[test]
    #[serial_test::parallel(env)]
    fn opencode_session_in_json_storage_and_store_is_audited_once() {
        let home = tempfile::tempdir().expect("tempdir");
        opencode_json_session(home.path(), "ses_A", 2);
        let json_only = opencode_json_session(home.path(), "ses_J", 1);
        let store = opencode_store(home.path(), "opencode-stable.db", &[("ses_A", 2)]);
        let plan = opencode_plan(home.path());
        let log = DiscoveryTestLog::new("opencode-json-and-store-once");
        log.plan(&plan);
        let mut jobs: Vec<_> = plan
            .jobs
            .iter()
            .map(|job| (job.job.path.clone(), job.job.sqlite_session_id.clone()))
            .collect();
        jobs.sort();
        assert_eq!(
            jobs,
            vec![(store, Some("ses_A".to_string())), (json_only, None)],
            "{}",
            log.hint()
        );
        assert_eq!(
            plan.jobs.iter().find_map(|job| job.job.store_version.clone()),
            Some("1.2.0".to_string()),
            "the store row's version is carried to the worker; {}",
            log.hint()
        );
        assert!(plan.settled.is_empty(), "{}", log.hint());
        assert_eq!(
            plan.skipped.get(&(SessionFileAgent::Opencode, "duplicate-copy".to_string())),
            Some(&1),
            "{}",
            log.hint()
        );
    }

    /// Two release channels' stores holding one session: it is audited once.
    #[test]
    #[serial_test::parallel(env)]
    fn opencode_session_in_two_stores_is_audited_once() {
        let home = tempfile::tempdir().expect("tempdir");
        opencode_store(home.path(), "opencode.db", &[("ses_A", 1)]);
        opencode_store(
            home.path(),
            "opencode-local.db",
            &[("ses_A", 1), ("ses_B", 1)],
        );
        let plan = opencode_plan(home.path());
        let log = DiscoveryTestLog::new("opencode-two-stores-once");
        log.plan(&plan);
        let mut ids: Vec<_> =
            plan.jobs.iter().filter_map(|job| job.job.sqlite_session_id.clone()).collect();
        ids.sort();
        assert_eq!(
            ids,
            vec!["ses_A".to_string(), "ses_B".to_string()],
            "{}",
            log.hint()
        );
        assert_eq!(
            plan.skipped.get(&(SessionFileAgent::Opencode, "duplicate-copy".to_string())),
            Some(&1),
            "{}",
            log.hint()
        );
    }

    /// FSA2m class M3: an OpenCode JSON session with no messages is `empty`
    /// with its version, the way a store session with no messages is, not a
    /// job its converter refuses.
    #[test]
    #[serial_test::parallel(env)]
    fn opencode_json_session_without_messages_is_empty() {
        let home = tempfile::tempdir().expect("tempdir");
        let session = opencode_json_session(home.path(), "ses_B", 0);
        let plan = opencode_plan(home.path());
        let log = DiscoveryTestLog::new("opencode-json-without-messages-empty");
        log.plan(&plan);
        assert!(plan.jobs.is_empty(), "{}", log.hint());
        assert_eq!(plan.settled.len(), 1, "{}", log.hint());
        assert_eq!(plan.settled[0].path, session, "{}", log.hint());
        assert_eq!(plan.settled[0].audit.version, "1.1.23", "{}", log.hint());
        assert!(
            matches!(plan.settled[0].audit.outcome, SessionOutcome::Empty),
            "{}",
            log.hint()
        );
    }

    /// A ZCode store at `home`'s `.zcode/cli/db/db.sqlite` with ZCode's
    /// (OpenCode's) conversation tables, holding `sessions` as
    /// `(id, messages, time_updated)`: each message one user `text` part.
    fn zcode_store(home: &Path, sessions: &[(&str, usize, i64)]) -> PathBuf {
        let store = home.join(".zcode/cli/db/db.sqlite");
        std::fs::create_dir_all(store.parent().expect("store directory")).expect("mkdir");
        let conn = rusqlite::Connection::open(&store).expect("create the store");
        conn.execute_batch(
            "CREATE TABLE session (
                id text primary key, project_id text not null, parent_id text,
                slug text not null, directory text not null, title text not null,
                version text not null, time_created integer not null,
                time_updated integer not null);
             CREATE TABLE message (
                id text primary key, session_id text not null,
                time_created integer not null, time_updated integer not null,
                data text not null, sequence integer);
             CREATE TABLE part (
                id text primary key, message_id text not null, session_id text not null,
                time_created integer not null, time_updated integer not null,
                data text not null, sequence integer);
             CREATE TABLE schema_migration (id text primary key);
             INSERT INTO schema_migration VALUES ('0001');",
        )
        .expect("schema");
        for (id, messages, updated) in sessions {
            conn.execute(
                "INSERT INTO session VALUES (?1, 'project', NULL, ?1, '/workspace', 'title',
                 '0.18.0', 1000, ?2)",
                rusqlite::params![id, updated],
            )
            .expect("session");
            for index in 0..*messages {
                let message = format!("{id}_m{index}");
                conn.execute(
                    "INSERT INTO message VALUES (?1, ?2, 1001, 1001,
                     '{\"role\":\"user\",\"semantics\":{\"kind\":\"user_prompt\"}}', ?3)",
                    rusqlite::params![message, id, index],
                )
                .expect("message");
                conn.execute(
                    "INSERT INTO part VALUES (?1, ?2, ?3, 1001, 1001,
                     '{\"type\":\"text\",\"text\":\"hi\"}', 0)",
                    rusqlite::params![format!("{message}_p"), message, id],
                )
                .expect("part");
            }
        }
        store
    }

    /// FSA8 (m4, 2026-12-08): a ZCode store that holds no session yet (its
    /// schema migrations and nothing else) is left out as `empty-store`, the
    /// way an empty store of any other agent is, never a job its reader
    /// refuses as `read:no-events`.
    #[test]
    #[serial_test::parallel(env)]
    fn a_zcode_store_without_a_session_is_an_empty_store() {
        let home = tempfile::tempdir().expect("tempdir");
        zcode_store(home.path(), &[]);
        let plan = settled_plan(SessionFileAgent::Zcode, home.path());
        let log = DiscoveryTestLog::new("zcode-store-without-session");
        log.plan(&plan);
        assert!(plan.jobs.is_empty(), "{}", log.hint());
        assert!(plan.settled.is_empty(), "{}", log.hint());
        assert_eq!(
            plan.skipped.get(&(SessionFileAgent::Zcode, "empty-store".to_string())),
            Some(&1),
            "{}",
            log.hint()
        );
    }

    /// A ZCode store is read as one source, its most recently updated
    /// session (per-session planning is the ZCode campaign's M10): when that
    /// session holds no message, there is nothing to convert, and it is
    /// `empty`. When it holds one, the store is a job (the negative control:
    /// a store with a conversation is never settled `empty`).
    #[test]
    #[serial_test::parallel(env)]
    fn a_zcode_store_is_empty_only_when_its_latest_session_has_no_message() {
        let empty_home = tempfile::tempdir().expect("tempdir");
        let store = zcode_store(
            empty_home.path(),
            &[("ses_old", 2, 2000), ("ses_new", 0, 3000)],
        );
        let plan = settled_plan(SessionFileAgent::Zcode, empty_home.path());
        let log = DiscoveryTestLog::new("zcode-store-latest-session-empty");
        log.plan(&plan);
        assert!(plan.jobs.is_empty(), "{}", log.hint());
        assert_eq!(plan.settled.len(), 1, "{}", log.hint());
        assert_eq!(plan.settled[0].path, store, "{}", log.hint());
        assert!(
            matches!(plan.settled[0].audit.outcome, SessionOutcome::Empty),
            "{}",
            log.hint()
        );

        let home = tempfile::tempdir().expect("tempdir");
        let store = zcode_store(home.path(), &[("ses_old", 0, 2000), ("ses_new", 1, 3000)]);
        let plan = settled_plan(SessionFileAgent::Zcode, home.path());
        log.plan(&plan);
        assert!(plan.settled.is_empty(), "{}", log.hint());
        assert_eq!(plan.jobs.len(), 1, "{}", log.hint());
        assert_eq!(plan.jobs[0].job.path, store, "{}", log.hint());
        assert_eq!(plan.jobs[0].job.sqlite_session_id, None, "{}", log.hint());
    }

    fn settled_plan(agent: SessionFileAgent, home: &Path) -> Plan {
        let later = SystemTime::now() + QUIET_PERIOD + Duration::from_secs(1);
        plan(&[agent], &locations(home), &context(later))
    }

    /// FSA2 round D, FSA1 class 9: the workflow tool's journal beside the
    /// sub-agent transcripts it starts is no session. The transcripts are
    /// planned; the journal is counted as `not-a-session:workflow-journal`
    /// (it used to be a job, refused as `read:no-events`).
    #[test]
    #[serial_test::parallel(env)]
    fn class9_claude_workflow_journal_is_counted_not_planned() {
        let home = tempfile::tempdir().expect("tempdir");
        let project = home.path().join(".claude/projects/-w");
        let session = "0b0e2f8e-0000-4000-8000-0000000000d9";
        write(
            &project.join(format!("{session}.jsonl")),
            "{\"type\":\"user\"}\n",
        );
        let workflow = project.join(session).join("subagents/workflows/wf_0b0e2f8e-d09");
        write(
            &workflow.join("agent-a0b0e2f8e00d9.jsonl"),
            "{\"type\":\"user\"}\n",
        );
        write(
            &workflow.join("journal.jsonl"),
            "{\"type\":\"launched\"}\n{\"type\":\"started\",\"agentId\":\"a0b0e2f8e00d9\",\
             \"key\":\"k\",\"label\":\"l\",\"phase\":\"p\"}\n",
        );
        let plan = settled_plan(SessionFileAgent::ClaudeCode, home.path());
        let log = DiscoveryTestLog::new("class9-claude-workflow-journal");
        log.plan(&plan);
        let mut names: Vec<_> = plan
            .jobs
            .iter()
            .filter_map(|job| {
                job.job.path.file_name().map(|name| name.to_string_lossy().into_owned())
            })
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec![
                format!("{session}.jsonl"),
                "agent-a0b0e2f8e00d9.jsonl".to_string()
            ],
            "{}",
            log.hint()
        );
        assert!(plan.settled.is_empty(), "{}", log.hint());
        assert_eq!(
            plan.skipped,
            BTreeMap::from([(
                (
                    SessionFileAgent::ClaudeCode,
                    "not-a-session:workflow-journal".to_string()
                ),
                1
            )]),
            "{}",
            log.hint()
        );
    }

    /// A synthetic Grok `summary.json` of session `id` in working directory
    /// `cwd`, with the given message counts.
    fn grok_summary(id: &str, cwd: &str, messages: u64, chat_messages: u64) -> String {
        serde_json::json!({"info": {"id": id, "cwd": cwd}, "session_summary": "",
            "created_at": "2026-10-01T00:00:00Z", "updated_at": "2026-10-01T00:00:01Z",
            "num_messages": messages, "num_chat_messages": chat_messages,
            "current_model_id": "grok-build", "chat_format_version": 1})
        .to_string()
    }

    /// FSA2 round D, FSA1 class 11 (Grok): Grok writes a session directory's
    /// `summary.json` when the session starts and its `chat_history.jsonl`
    /// with the first message. A session directory with a transcript is a
    /// job as before; one with only a summary whose message counts are zero
    /// is an empty session (excluded as test pollution when its working
    /// directory is a temporary one); a summary that counts messages without
    /// a transcript, or that cannot be read, is a failure, never silently
    /// dropped. `session_search.sqlite` is Grok's search index, counted as
    /// no session. The old discovery saw only the transcript.
    #[test]
    #[serial_test::parallel(env)]
    fn class11_grok_summary_only_sessions_are_classified() {
        let home = tempfile::tempdir().expect("tempdir");
        let sessions = home.path().join(".grok/sessions");
        let cwd = sessions.join("%2Fwork%2Fproj");
        let with_transcript = cwd.join("0b0e2f8e-0000-4000-8000-0000000000e1");
        write(
            &with_transcript.join("summary.json"),
            &grok_summary("0b0e2f8e-0000-4000-8000-0000000000e1", "/work/proj", 2, 2),
        );
        write(
            &with_transcript.join("chat_history.jsonl"),
            "{\"type\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"hi\"}]}\n",
        );
        let empty = cwd.join("0b0e2f8e-0000-4000-8000-0000000000e2").join("summary.json");
        write(
            &empty,
            &grok_summary("0b0e2f8e-0000-4000-8000-0000000000e2", "/work/proj", 0, 0),
        );
        let temporary_cwd = std::env::temp_dir().join("synthetic-grok-run");
        let polluted = cwd.join("0b0e2f8e-0000-4000-8000-0000000000e3").join("summary.json");
        write(
            &polluted,
            &grok_summary(
                "0b0e2f8e-0000-4000-8000-0000000000e3",
                &temporary_cwd.to_string_lossy(),
                0,
                0,
            ),
        );
        let missing = cwd.join("0b0e2f8e-0000-4000-8000-0000000000e4").join("summary.json");
        write(
            &missing,
            &grok_summary("0b0e2f8e-0000-4000-8000-0000000000e4", "/work/proj", 4, 2),
        );
        let unreadable = cwd.join("0b0e2f8e-0000-4000-8000-0000000000e5").join("summary.json");
        write(&unreadable, "{\"info\":");
        write(&sessions.join("session_search.sqlite"), "SQLite format 3\0");
        let plan = settled_plan(SessionFileAgent::Grok, home.path());
        let log = DiscoveryTestLog::new("class11-grok-summary-only");
        log.plan(&plan);
        let jobs: Vec<_> = plan.jobs.iter().map(|job| job.job.path.clone()).collect();
        assert_eq!(
            jobs,
            vec![with_transcript.join("chat_history.jsonl")],
            "{}",
            log.hint()
        );
        let mut settled: Vec<_> = plan
            .settled
            .iter()
            .map(|session| {
                (
                    session.path.clone(),
                    session.audit.version.clone(),
                    session.audit.pollution.is_some(),
                    format!("{:?}", session.audit.outcome),
                )
            })
            .collect();
        settled.sort();
        let unrecorded = UNRECORDED_VERSION.to_string();
        let mut expected = vec![
            (empty, unrecorded.clone(), false, "Empty".to_string()),
            (polluted, unrecorded.clone(), true, "Empty".to_string()),
            (
                missing,
                unrecorded.clone(),
                false,
                format!(
                    "{:?}",
                    SessionOutcome::ParseFailed {
                        class: "read:transcript-missing".to_string()
                    }
                ),
            ),
            (
                unreadable,
                unrecorded,
                false,
                format!(
                    "{:?}",
                    SessionOutcome::ParseFailed {
                        class: "read:summary-unreadable".to_string()
                    }
                ),
            ),
        ];
        expected.sort();
        assert_eq!(settled, expected, "{}", log.hint());
        assert_eq!(
            plan.skipped,
            BTreeMap::from([(
                (
                    SessionFileAgent::Grok,
                    "not-a-session:search-index".to_string()
                ),
                1
            )]),
            "{}",
            log.hint()
        );
    }

    /// A Grok summary-only session written to within the quiet period is
    /// left out as `active`, as a transcript would be.
    #[test]
    #[serial_test::parallel(env)]
    fn grok_summary_only_session_being_written_is_active() {
        let home = tempfile::tempdir().expect("tempdir");
        write(
            &home
                .path()
                .join(".grok/sessions/%2Fw/0b0e2f8e-0000-4000-8000-0000000000e6/summary.json"),
            &grok_summary("0b0e2f8e-0000-4000-8000-0000000000e6", "/w", 0, 0),
        );
        let plan = plan(
            &[SessionFileAgent::Grok],
            &locations(home.path()),
            &context(SystemTime::now()),
        );
        let log = DiscoveryTestLog::new("grok-summary-only-active");
        log.plan(&plan);
        assert!(plan.jobs.is_empty(), "{}", log.hint());
        assert!(plan.settled.is_empty(), "{}", log.hint());
        assert_eq!(
            plan.skipped,
            BTreeMap::from([((SessionFileAgent::Grok, "active".to_string()), 1)]),
            "{}",
            log.hint()
        );
    }

    /// FSA2 round D, FSA1 class 11 (Gemini CLI): every project directory under
    /// `tmp/` holds a `.project_root` marker, chats or not. The marker is
    /// counted as no session; a project directory with only the marker
    /// yields no job and no failure; a chat beside a marker is still a job.
    #[test]
    #[serial_test::parallel(env)]
    fn class11_gemini_project_root_marker_is_counted_not_planned() {
        let home = tempfile::tempdir().expect("tempdir");
        let tmp = home.path().join(".gemini/tmp");
        write(&tmp.join("marker-only/.project_root"), "/work/a");
        write(&tmp.join("with-chats/.project_root"), "/work/b");
        let chat = tmp.join("with-chats/chats/session-2026-10-01T00-00-0b0e2f8e.jsonl");
        write(&chat, "{\"sessionId\":\"s\"}\n");
        let plan = settled_plan(SessionFileAgent::Gemini, home.path());
        let log = DiscoveryTestLog::new("class11-gemini-project-root");
        log.plan(&plan);
        let jobs: Vec<_> = plan.jobs.iter().map(|job| job.job.path.clone()).collect();
        assert_eq!(jobs, vec![chat], "{}", log.hint());
        assert!(plan.settled.is_empty(), "{}", log.hint());
        assert_eq!(
            plan.skipped,
            BTreeMap::from([(
                (
                    SessionFileAgent::Gemini,
                    "not-a-session:project-root-marker".to_string()
                ),
                2
            )]),
            "{}",
            log.hint()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn opencode_message_and_part_files_are_not_sessions() {
        let home = tempfile::tempdir().expect("tempdir");
        let base = home.path().join(".local/share/opencode/storage");
        write(&base.join("session/proj/ses_abc.json"), "{}");
        write(&base.join("message/ses_abc/msg_1.json"), "{}");
        write(&base.join("part/msg_1/prt_1.json"), "{}");
        let later = SystemTime::now() + QUIET_PERIOD + Duration::from_secs(1);
        let plan = plan(
            &[SessionFileAgent::Opencode],
            &locations(home.path()),
            &context(later),
        );
        let names: Vec<_> = plan
            .jobs
            .iter()
            .map(|job| job.job.path.file_name().map(|name| name.to_string_lossy().into_owned()))
            .collect();
        assert_eq!(names, vec![Some("ses_abc.json".to_string())]);
    }
}
