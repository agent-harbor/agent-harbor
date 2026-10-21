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

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use ah_agents::agy_session::source::{AgyDataRoots, AgyResolveOptions};
use ah_agents::session_pollution::{PollutionFacts, PollutionRoots, TestPollution};
use ah_agents::session_watchers::{GooseSessionWatcher, OpenCodeSessionWatcher};

use super::session_audit::{AuditJob, SessionAudit, SessionOutcome};
use super::structure::{UNRECORDED_VERSION, file_extension};
use crate::session_file_cmd::{LazyAgyRoots, SessionFileAgent, discover_session_files_with};

/// A file modified more recently than this is still being written.
pub(crate) const QUIET_PERIOD: Duration = Duration::from_secs(60);

/// Whose stores to read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StoreLocations {
    /// The home directory the stores are under.
    pub(crate) home: PathBuf,
    /// Honor the agents' store-relocating variables (`CLAUDE_CONFIG_DIR`,
    /// `CODEX_HOME`, `COPILOT_HOME`, `GEMINI_DIR`) and running `agy`
    /// processes' data roots. Off for `--root`, which names a home to read
    /// exactly.
    pub(crate) honor_environment: bool,
}

impl StoreLocations {
    fn env_dir(&self, variable: &str) -> Option<PathBuf> {
        self.honor_environment
            .then(|| std::env::var_os(variable))
            .flatten()
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    }

    /// The directories holding `agent`'s sessions.
    pub(crate) fn store_dirs(&self, agent: SessionFileAgent) -> Vec<PathBuf> {
        let home = &self.home;
        match agent {
            SessionFileAgent::ClaudeCode => {
                let config =
                    self.env_dir("CLAUDE_CONFIG_DIR").unwrap_or_else(|| home.join(".claude"));
                vec![config.join("projects")]
            }
            SessionFileAgent::Codex => {
                let codex_home = self.env_dir("CODEX_HOME").unwrap_or_else(|| home.join(".codex"));
                // Codex moves archived threads out of `sessions/`.
                vec![
                    codex_home.join("sessions"),
                    codex_home.join("archived_sessions"),
                ]
            }
            SessionFileAgent::Goose => vec![ah_core::agent_paths::goose_sessions_dir(home)],
            SessionFileAgent::Opencode => vec![home.join(".local/share/opencode")],
            SessionFileAgent::Grok => vec![home.join(".grok/sessions")],
            SessionFileAgent::Gemini => {
                let gemini = self.env_dir("GEMINI_DIR").unwrap_or_else(|| home.join(".gemini"));
                vec![gemini.join("tmp")]
            }
            SessionFileAgent::Qwen => vec![home.join(".qwen/projects")],
            SessionFileAgent::Copilot => {
                let copilot = self.env_dir("COPILOT_HOME").unwrap_or_else(|| home.join(".copilot"));
                vec![copilot.join("session-state")]
            }
            SessionFileAgent::AntiGravity => {
                self.agy_roots().roots().iter().map(|root| root.path.join("brain")).collect()
            }
        }
    }

    fn agy_roots(&self) -> AgyDataRoots {
        if self.honor_environment {
            AgyDataRoots::for_current_user(&[])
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
        for dir in locations.store_dirs(agent) {
            if !dir.is_dir() {
                continue;
            }
            *plan.store_dirs_present.entry(agent).or_default() += 1;
            count_files_by_extension(&dir, plan.store_files.entry(agent).or_default());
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
                plan_file(
                    &mut plan,
                    agent,
                    file.path,
                    file.lossy_fallback.is_some(),
                    context,
                );
            }
        }
    }
    plan
}

fn plan_file(
    plan: &mut Plan,
    agent: SessionFileAgent,
    path: PathBuf,
    lossy: bool,
    context: &PlanContext<'_>,
) {
    let Ok(metadata) = std::fs::metadata(&path) else {
        plan.skip(agent, "vanished");
        return;
    };
    let is_store = path.extension().is_some_and(|extension| extension == "db");
    if modified_within(&path, is_store, context.now, QUIET_PERIOD) {
        plan.skip(agent, "active");
        return;
    }
    let job = |sqlite_session_id: Option<String>, store_cwd: Option<String>| PlannedSession {
        job: AuditJob {
            agent,
            path: path.clone(),
            sqlite_session_id,
            store_cwd,
            timeout_secs: context.timeout_secs,
        },
        bytes: metadata.len(),
        lossy,
    };
    if !is_store {
        plan.jobs.push(job(None, None));
        return;
    }
    let sessions = match agent {
        SessionFileAgent::Opencode => OpenCodeSessionWatcher::list_sqlite_sessions(&path),
        SessionFileAgent::Goose => GooseSessionWatcher::list_sqlite_sessions(&path),
        // No other agent keeps a multi-session SQLite store; its converter
        // decides what a `.db` is.
        _ => {
            plan.jobs.push(job(None, None));
            return;
        }
    };
    let settled = |outcome: SessionOutcome, pollution: Option<TestPollution>| AuditedSession {
        agent,
        path: path.clone(),
        bytes: metadata.len(),
        lossy: false,
        audit: SessionAudit::ended(UNRECORDED_VERSION.to_string(), pollution, outcome),
    };
    let sessions = match sessions {
        Ok(sessions) => sessions,
        Err(error) => {
            let class = super::session_audit::error_class(&anyhow::Error::new(error));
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
            plan.jobs.push(job(Some(session.id), session.cwd));
        }
    }
}

/// Count the files under `dir` by extension (lower-cased; `<none>`; an
/// extension not in the known list is `<other>`, see
/// [`file_extension`]), without following symlinks. Names are never kept:
/// they may be named after a working directory or a prompt, and so may the
/// part of a name after its last dot.
fn count_files_by_extension(dir: &Path, counts: &mut BTreeMap<String, u64>) {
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
                let extension = entry
                    .path()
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
        }
    }

    fn locations(home: &Path) -> StoreLocations {
        StoreLocations {
            home: home.to_path_buf(),
            honor_environment: false,
        }
    }

    #[test]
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
        assert_eq!(
            agy,
            vec![
                home.join(".gemini/antigravity/brain"),
                home.join(".gemini/antigravity-cli/brain")
            ]
        );
    }

    #[test]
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

    #[test]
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
