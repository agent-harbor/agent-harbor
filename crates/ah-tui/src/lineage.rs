// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The lineage total of a resumed conversation
//! (`specs/LLM-Request-Capture.md` LRC-AREQ2: "A conversation resumed from an
//! earlier session (`--resume`) also has a lineage total: the sum over the
//! chain of sessions it continues").
//!
//! The chain is found through the agent's own session id. Claude Code keeps
//! its session id when it resumes one (`--resume <id>`, `--continue`; it
//! takes a new id only with `--fork-session`, Claude Code 2.1.312), and it
//! reports the id on every status-line update, which the recorder records as
//! the session's `agent_session_report` event. An earlier Agent Harbor session
//! that reported one of the viewed session's native ids continues the same
//! conversation; the native ids that session reported in turn (a `/clear`
//! starts a new one) lead further back. The search runs over the local
//! daemon's durable session events, which hold every session the daemon
//! recorded, at most [`MAX_LINEAGE_SESSIONS`] sessions deep, each session
//! visited once (a cycle ends there).
//!
//! The earlier sessions' cost is the sum of their own `llm_usage` records,
//! each request once, priced as the viewed session's are. A session found
//! without records (recorded before usage records existed) makes the lineage
//! partial; so does a resumed launch for which no earlier session is found
//! (it ran on another machine, or under another daemon).

use std::collections::{BTreeSet, VecDeque};

use ah_domain_types::CostLineage;
use ah_llm_cost::session_cost::SessionCost;
use ah_llm_usage::{LedgerExt, UsageLedger};
use ah_rest_api_contract::SessionEvent;

/// The most earlier sessions a lineage follows.
pub const MAX_LINEAGE_SESSIONS: usize = 16;

/// The durable kind of an agent's session report (the contract event's
/// `type`).
const AGENT_SESSION_REPORT_KIND: &str = "agent_session_report";
/// The durable kind of a usage record.
const LLM_USAGE_KIND: &str = "llm_usage";

/// Whether an agent launch resumes an earlier conversation: Claude Code's
/// `--resume` / `-r` (with or without an id) and `--continue` / `-c`
/// (<https://code.claude.com/docs/en/cli-reference>), Codex's `resume`
/// subcommand (also under `exec`), OpenCode's `--continue` / `-c` and
/// `--session` / `-s`. `command` is the agent program, `args` its arguments.
pub fn launch_resumes_a_session(command: &str, args: &[String]) -> bool {
    let program = std::path::Path::new(command)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(command);
    let claude_flag = |arg: &str| {
        matches!(arg, "--resume" | "-r" | "--continue" | "-c") || arg.starts_with("--resume=")
    };
    match program {
        // `codex resume` and `codex exec resume`.
        "codex" => match args.first().map(String::as_str) {
            Some("resume") => true,
            Some("exec") => args.get(1).is_some_and(|arg| arg == "resume"),
            _ => false,
        },
        // OpenCode's `--continue` / `-c` ("continue the last session") and
        // `--session` / `-s <id>` ("session id to continue"), on the TUI and
        // on `opencode run` / `attach` alike (OpenCode 1.14.31's CLI;
        // `--fork` with either continues into a new session).
        "opencode" => args.iter().any(|arg| {
            matches!(arg.as_str(), "--continue" | "-c" | "--session" | "-s")
                || arg.starts_with("--session=")
        }),
        // Claude Code, and any launcher that passes its arguments through.
        _ => args.iter().any(|arg| claude_flag(arg)),
    }
}

/// The native session a launch's own arguments name as the one it continues,
/// with the agent: `codex resume <uuid>`, `codex exec resume <uuid>` and
/// `opencode --session` / `-s <id>` / `--session=<id>`, as
/// [`ah_agents::launch_resume`] reads them (the recorder's watcher reads the
/// launch through the same function, so it follows the session reported
/// here). `None` for every other launch. A launch that continues "the most
/// recent session" (`codex resume --last`, `opencode --continue` / `-c`)
/// names no id in its arguments: the recorder names the session from the
/// agent's native home before spawn, and its id is reported from the
/// session's header once the agent writes to it
/// ([`agent_session_report_from_header`], `source: session-file`).
pub fn launch_named_session(command: &str, args: &[String]) -> Option<(&'static str, String)> {
    let program = std::path::Path::new(command)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(command);
    let (agent, name) = match program {
        "codex" => (ah_core::observed_events::AgentType::Codex, "codex"),
        "opencode" => (ah_core::observed_events::AgentType::OpenCode, "opencode"),
        _ => return None,
    };
    match ah_agents::launch_resume(&agent, args)? {
        ah_agents::LaunchResume::Named(session_id) => Some((name, session_id)),
        ah_agents::LaunchResume::MostRecent(_) => None,
    }
}

/// The agent's session report a launch's own arguments make
/// ([`launch_named_session`]): the native session id they name, stamped
/// resumed and marked as coming from the launch arguments. The recorder
/// records it when the launch starts, before the agent writes to the
/// session; the lineage matches the id against the earlier Agent Harbor
/// sessions that reported it (`specs/LLM-Request-Capture.md` LRC-AREQ2).
pub fn agent_session_report_from_launch(
    command: &str,
    args: &[String],
    now_ms: u64,
) -> Option<ah_rest_api_contract::SessionAgentSessionReportEvent> {
    let (agent, session_id) = launch_named_session(command, args)?;
    Some(ah_rest_api_contract::SessionAgentSessionReportEvent {
        agent: agent.as_bytes().to_vec(),
        native_session_id: session_id.into_bytes(),
        total_cost_micro_usd: None,
        resumed: true,
        timestamp: now_ms,
        source: ah_rest_api_contract::AGENT_SESSION_REPORT_SOURCE_LAUNCH_ARGUMENTS
            .as_bytes()
            .to_vec(),
    })
}

/// The native session ids `events` (one session's durable events) reported.
fn reported_native_ids(events: &[ah_local_db::session_events::SessionEvent]) -> BTreeSet<String> {
    events
        .iter()
        .filter(|row| row.kind == AGENT_SESSION_REPORT_KIND)
        .filter_map(|row| row.payload.as_deref())
        .filter_map(|payload| serde_json::from_str::<SessionEvent>(payload).ok())
        .filter_map(|event| match event {
            SessionEvent::AgentSessionReport(report) => {
                Some(String::from_utf8_lossy(&report.native_session_id).into_owned())
            }
            _ => None,
        })
        .filter(|id| !id.is_empty())
        .collect()
}

/// The sessions other than `skip` that reported the native session id `id`.
async fn sessions_reporting(
    store: &ah_local_db::session_events::SessionEventStore<'_>,
    id: &str,
    skip: &BTreeSet<String>,
) -> anyhow::Result<BTreeSet<String>> {
    // The payload is the contract event's JSON, the id a JSON string.
    let needle = format!("\"nativeSessionId\":{}", serde_json::to_string(id)?);
    let rows = store.find_with_text(AGENT_SESSION_REPORT_KIND, &needle).await?;
    Ok(rows
        .into_iter()
        .filter(|row| !skip.contains(&row.session_id))
        .filter(|row| reported_native_ids(std::slice::from_ref(row)).contains(id))
        .map(|row| row.session_id)
        .collect())
}

/// The lineage of the session `session_id`, whose agent reported the native
/// session ids `native_ids` and was (`resumed`) or was not launched to resume
/// a conversation, from the durable session events in `pool`.
///
/// `None` when the conversation continues no earlier session that the store
/// knows of and the launch did not resume one: the session has no lineage.
pub async fn resolve_lineage(
    pool: &ah_local_db::AnyPool,
    session_id: &str,
    native_ids: &BTreeSet<String>,
    resumed: bool,
) -> anyhow::Result<Option<CostLineage>> {
    let store = ah_local_db::session_events::SessionEventStore::new(pool);
    let mut visited: BTreeSet<String> = BTreeSet::from([session_id.to_string()]);
    let mut searched: BTreeSet<String> = BTreeSet::new();
    let mut queue: VecDeque<String> = native_ids.iter().cloned().collect();
    let mut earlier: Vec<String> = Vec::new();
    while let Some(id) = queue.pop_front() {
        if !searched.insert(id.clone()) {
            continue;
        }
        for found in sessions_reporting(&store, &id, &visited).await? {
            if earlier.len() >= MAX_LINEAGE_SESSIONS {
                break;
            }
            visited.insert(found.clone());
            let events = store.read_after(&found, 0).await?;
            queue.extend(reported_native_ids(&events));
            earlier.push(found);
        }
    }
    if earlier.is_empty() {
        return Ok(resumed.then(|| CostLineage {
            partial: true,
            ..CostLineage::default()
        }));
    }
    let streams = store.read_all_for_sessions(&earlier).await?;
    let table = crate::view_model::context_breakdown::price_table();
    let mut lineage = CostLineage {
        sessions: u32::try_from(earlier.len()).unwrap_or(u32::MAX),
        ..CostLineage::default()
    };
    for session in &earlier {
        let mut ledger = UsageLedger::new();
        for row in streams.get(session).into_iter().flatten() {
            if row.kind != LLM_USAGE_KIND {
                continue;
            }
            let Some(SessionEvent::LlmUsage(record)) =
                row.payload.as_deref().and_then(|payload| serde_json::from_str(payload).ok())
            else {
                continue;
            };
            ledger.ingest_event(&record);
        }
        if ledger.is_empty() {
            // Recorded before usage records existed: its cost is not known.
            lineage.partial = true;
            continue;
        }
        let cost = SessionCost::from_ledger(&ledger, table);
        let totals = cost.totals();
        lineage.api_equivalent_usd += totals.api_equivalent;
        lineage.real_usd += totals.real;
        lineage.without_real += u32::try_from(totals.without_real).unwrap_or(u32::MAX);
        lineage.requests += u32::try_from(totals.requests).unwrap_or(u32::MAX);
        lineage.partial |= cost.partial();
    }
    Ok(Some(lineage))
}

/// How long a lineage read through the daemon may take.
pub const LINEAGE_READ_DEADLINE: std::time::Duration = std::time::Duration::from_secs(5);

/// [`resolve_lineage`] performed by the daemon on its own store, read through
/// `registry` (a hub whose state is in PostgreSQL). A lineage marked
/// unavailable when the daemon cannot answer.
pub async fn resolve_lineage_through(
    registry: &dyn ah_server::session_registry_reader::RegistryReader,
    session_id: &str,
    native_ids: &BTreeSet<String>,
    resumed: bool,
) -> Option<CostLineage> {
    // Never a local or an empty lineage in its place: the view says the
    // lineage is unavailable.
    let unavailable = || {
        Some(CostLineage {
            partial: true,
            unavailable: true,
            ..CostLineage::default()
        })
    };
    let op = ah_core::session_registry_wire::RegistryOp::CostLineage {
        session_id: session_id.to_string(),
        native_ids: native_ids.iter().cloned().collect(),
        resumed,
    };
    match registry.read(&op).await {
        Ok(value) => match serde_json::from_value::<Option<CostLineage>>(value) {
            Ok(lineage) => lineage,
            Err(error) => {
                tracing::debug!(%error, "lineage: the daemon's answer does not decode");
                unavailable()
            }
        },
        Err(error) => {
            tracing::debug!(%error, "lineage: the daemon cannot read the session events");
            unavailable()
        }
    }
}

/// [`resolve_lineage`] against the local daemon's database
/// (`ah_local_db::Database::default_daemon_path`); `None` when it cannot be
/// opened (no daemon ever ran here) and the launch did not resume, a partial
/// lineage when it did.
pub async fn resolve_lineage_locally(
    session_id: &str,
    native_ids: &BTreeSet<String>,
    resumed: bool,
) -> Option<CostLineage> {
    let partial_if_resumed = || {
        resumed.then(|| CostLineage {
            partial: true,
            ..CostLineage::default()
        })
    };
    let Ok(path) = ah_local_db::Database::default_daemon_path() else {
        return partial_if_resumed();
    };
    // On a hub whose state is in PostgreSQL the session events are the
    // daemon's to read (`specs/Auto-Daemonization.md` § "Work that runs once
    // per host", the registry's other readers); the file holds none.
    let hub = ah_server::session_registry_reader::registry_is_the_daemons(&path).then(|| {
        ah_server::session_registry_reader::DaemonRegistryReader::for_database(
            &path,
            LINEAGE_READ_DEADLINE,
        )
    });
    resolve_lineage_at(
        &path,
        hub.as_ref()
            .map(|hub| hub as &dyn ah_server::session_registry_reader::RegistryReader),
        session_id,
        native_ids,
        resumed,
    )
    .await
}

/// [`resolve_lineage_locally`] for the daemon database at `path`: through
/// `hub` (the hub's daemon) when given, else from the file.
pub async fn resolve_lineage_at(
    path: &std::path::Path,
    hub: Option<&dyn ah_server::session_registry_reader::RegistryReader>,
    session_id: &str,
    native_ids: &BTreeSet<String>,
    resumed: bool,
) -> Option<CostLineage> {
    let partial_if_resumed = || {
        resumed.then(|| CostLineage {
            partial: true,
            ..CostLineage::default()
        })
    };
    if let Some(registry) = hub {
        return resolve_lineage_through(registry, session_id, native_ids, resumed).await;
    }
    if !path.exists() {
        return partial_if_resumed();
    }
    let pool = match ah_local_db::connection::open_sqlite_read_only(path).await {
        Ok(pool) => pool,
        Err(error) => {
            tracing::debug!(%error, "lineage: the daemon database cannot be opened");
            return partial_if_resumed();
        }
    };
    match resolve_lineage(&pool, session_id, native_ids, resumed).await {
        Ok(lineage) => lineage,
        Err(error) => {
            tracing::debug!(%error, "lineage: the daemon's session events cannot be read");
            partial_if_resumed()
        }
    }
}

/// The agent's session report a watcher's session header makes
/// (`ah_agents::SessionEntryType::SessionHeader`): the agent's own session
/// id as its session file names it, for the lineage of a resumed
/// conversation. Codex names its thread in its rollout's `session_meta`
/// (`payload.id`, which `codex resume <id>` keeps), OpenCode its session in
/// its session file or store row (`ses_…`, which `opencode --session <id>`
/// keeps); the other watchers that read a session header do the same for
/// their agents. `None` for a sub-agent's file (a Codex thread spawned by
/// another, `source.subagent`, or forked from one, `forked_from_id`; an
/// OpenCode session with a `parentID`) or a header without an id: those are
/// not the session's own conversation.
pub fn agent_session_report_from_header(
    event: &ah_agents::SessionFileEvent,
    resumed: bool,
    now_ms: u64,
) -> Option<ah_rest_api_contract::SessionAgentSessionReportEvent> {
    let report = |session_id: &str| {
        let session_id = session_id.trim();
        (!session_id.is_empty()).then(|| ah_rest_api_contract::SessionAgentSessionReportEvent {
            agent: format!("{:?}", event.agent_type).to_ascii_lowercase().into_bytes(),
            native_session_id: session_id.as_bytes().to_vec(),
            total_cost_micro_usd: None,
            resumed,
            timestamp: now_ms,
            source: ah_rest_api_contract::AGENT_SESSION_REPORT_SOURCE_SESSION_FILE
                .as_bytes()
                .to_vec(),
        })
    };
    if event.sub_agent_id.is_some() {
        return None;
    }
    let ah_agents::SessionEntryType::SessionHeader {
        session_id,
        metadata,
        ..
    } = &event.entry_type
    else {
        // Qwen Code's watcher reads no header, but every chat line it reads
        // names its session (`sessionId`; the watcher's module docs give the
        // shape), which its events carry as their raw record.
        if event.agent_type != ah_core::observed_events::AgentType::Qwen {
            return None;
        }
        let raw = serde_json::from_str::<serde_json::Value>(event.raw_json.as_deref()?).ok()?;
        return report(raw.get("sessionId")?.as_str()?);
    };
    if metadata.get("forked_from_id").is_some_and(|id| !id.is_null())
        || metadata.get("parent_thread_id").is_some_and(|id| !id.is_null())
        // An OpenCode sub-agent's session (its watcher's header carries the
        // session's `parentID`).
        || metadata.get("parentID").is_some_and(|id| !id.is_null())
        || metadata.get("source").and_then(|source| source.get("subagent")).is_some()
    {
        return None;
    }
    report(session_id)
}

/// The lineage of a recorded session, for the views that read a recording
/// (the post-record viewer, the `.ahr` replay viewer): the native ids its
/// agent reports name and whether its launch resumed, its own Agent Harbor
/// session id from its usage records, resolved against the local daemon's
/// store ([`resolve_lineage_locally`]). A recording whose own session id is
/// unknown cannot be told apart from the earlier sessions: its lineage is
/// partial when it was resumed, absent otherwise. `None` when the recording
/// holds no agent report or continues nothing.
pub async fn recorded_lineage_event(
    events: &[ah_core::SessionEvent],
) -> Option<ah_core::SessionEvent> {
    let mut native_ids = BTreeSet::new();
    let mut resumed = false;
    let mut own_session: Option<String> = None;
    for event in events {
        match event {
            ah_core::SessionEvent::AgentSessionReport { report, .. } => {
                if !report.native_session_id.is_empty() {
                    native_ids.insert(report.native_session_id.clone());
                }
                resumed |= report.resumed;
            }
            ah_core::SessionEvent::LlmUsage { record, .. } if own_session.is_none() => {
                own_session = record.session_id.clone().filter(|id| !id.is_empty());
            }
            _ => {}
        }
    }
    if native_ids.is_empty() {
        return None;
    }
    let lineage = match own_session {
        Some(session) => resolve_lineage_locally(&session, &native_ids, resumed).await?,
        None if resumed => CostLineage {
            partial: true,
            ..CostLineage::default()
        },
        None => return None,
    };
    Some(ah_core::SessionEvent::CostLineage {
        lineage,
        ts: chrono::Utc::now(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Codex rollout as Codex writes it: the first line a `session_meta`
    /// whose payload is `SessionMetaLine` (`third-party/codex/codex-rs/
    /// protocol/src/protocol.rs`, `SessionMeta` flattened with `git`:
    /// `session_id`, `id`, `timestamp`, `cwd`, `originator`,
    /// `cli_version`, `source`), read by the recorder's real Codex parser.
    fn codex_header(meta: &str) -> ah_agents::SessionFileEvent {
        let rollout = format!(
            "{{\"timestamp\":\"2026-11-10T09:00:00.000Z\",\"type\":\"session_meta\",\"payload\":{meta}}}\n"
        );
        let mut parser = ah_agents::session_watchers::codex::CodexSessionEventParser::new(0);
        parser
            .parse_new_content(rollout.as_bytes())
            .into_iter()
            .flat_map(|events| events.expect("parses"))
            .find(|event| {
                matches!(
                    event.entry_type,
                    ah_agents::SessionEntryType::SessionHeader { .. }
                )
            })
            .expect("a session header")
    }

    /// LRC-AREQ2 for Codex: its rollout's `session_meta` names the thread
    /// (`payload.id`, which `codex resume <id>` keeps), reported as the
    /// session's native id, resumed as the launch says; a sub-agent's or a
    /// fork's rollout reports nothing.
    #[test]
    fn a_codex_rollout_header_reports_the_thread() {
        let main = codex_header(
            r#"{"session_id":"019a-thread","id":"019a-thread","timestamp":"2026-11-10T09:00:00.000Z","cwd":"/work","originator":"codex_cli_rs","cli_version":"0.130.0","source":"cli","git":{"branch":"main"}}"#,
        );
        let report = agent_session_report_from_header(&main, true, 7).expect("a report");
        assert_eq!(report.agent, b"codex");
        assert_eq!(report.native_session_id, b"019a-thread");
        assert!(report.resumed);
        assert_eq!(
            report.total_cost_micro_usd, None,
            "Codex keeps no dollar total"
        );
        let child = codex_header(
            r#"{"session_id":"019a-thread","id":"019b-child","forked_from_id":"019a-thread","timestamp":"2026-11-10T09:01:00.000Z","cwd":"/work","originator":"codex_cli_rs","cli_version":"0.130.0","source":{"subagent":{"thread_spawn":{"parent_thread_id":"019a-thread","depth":1}}}}"#,
        );
        assert!(agent_session_report_from_header(&child, true, 7).is_none());
    }

    /// Qwen Code's chat lines name their session (`sessionId`; the shape
    /// the Qwen watcher's module docs give, confirmed against Qwen Code
    /// 0.16.0 and 0.19.9), which the recorder reports as the native id.
    #[test]
    fn a_qwen_record_names_its_session() {
        let mut event = ah_agents::SessionFileEvent::new(
            "q".to_string(),
            ah_agents::SessionEntryType::Unknown {
                description: "user".to_string(),
            },
            0,
            ah_core::observed_events::AgentType::Qwen,
        );
        event.raw_json = Some(
            r#"{"uuid":"u1","parentUuid":null,"sessionId":"3f2a-qwen","timestamp":"2026-11-10T09:00:00Z","type":"user","cwd":"/work","version":"0.19.9","message":{"role":"user","parts":[{"text":"hi"}]}}"#
                .to_string(),
        );
        let report = agent_session_report_from_header(&event, false, 1).expect("a report");
        assert_eq!(report.agent, b"qwen");
        assert_eq!(report.native_session_id, b"3f2a-qwen");
        // A sub-agent's record does not name the session's own conversation.
        let sub = event.with_sub_agent_id("tool-1".to_string());
        assert!(agent_session_report_from_header(&sub, false, 1).is_none());
    }

    /// OpenCode's watcher names its session in a header (the session file's
    /// or store row's id, `ses_…`, with its `parentID`): a top-level
    /// session's id is reported, a sub-agent's session is not the
    /// conversation's.
    #[test]
    fn an_opencode_header_reports_its_session_and_a_sub_agents_does_not() {
        let header = |parent: serde_json::Value| {
            ah_agents::SessionFileEvent::new(
                "opencode-session".to_string(),
                ah_agents::SessionEntryType::SessionHeader {
                    session_id: "ses_main".to_string(),
                    cwd: "/work".to_string(),
                    metadata: serde_json::json!({"version": "1.14.31", "parentID": parent}),
                },
                0,
                ah_core::observed_events::AgentType::OpenCode,
            )
        };
        let report = agent_session_report_from_header(&header(serde_json::Value::Null), true, 7)
            .expect("a top-level session reports its id");
        assert_eq!(report.agent, b"opencode");
        assert_eq!(report.native_session_id, b"ses_main");
        assert!(report.resumed);
        assert_eq!(
            agent_session_report_from_header(&header(serde_json::json!("ses_parent")), true, 7),
            None
        );
    }

    /// The launch forms whose arguments name the session they continue,
    /// and those that do not.
    #[test]
    fn a_launch_names_its_session_only_by_an_explicit_id() {
        let args = |list: &[&str]| list.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
        let id = "019a3f2e-1111-7222-8333-444455556666";
        let codex = Some(("codex", id.to_string()));
        assert_eq!(launch_named_session("codex", &args(&["resume", id])), codex);
        assert_eq!(
            launch_named_session("/bin/codex", &args(&["exec", "resume", id, "go"])),
            codex
        );
        assert_eq!(
            launch_named_session("codex", &args(&["resume", "--last"])),
            None
        );
        assert_eq!(
            launch_named_session("codex", &args(&["resume", "a-name"])),
            None
        );
        assert_eq!(launch_named_session("codex", &args(&["exec", "hi"])), None);
        let ses = Some(("opencode", "ses_1".to_string()));
        assert_eq!(
            launch_named_session("opencode", &args(&["--session", "ses_1"])),
            ses
        );
        assert_eq!(
            launch_named_session("opencode", &args(&["run", "-s", "ses_1"])),
            ses
        );
        assert_eq!(
            launch_named_session("opencode", &args(&["--session=ses_1"])),
            ses
        );
        assert_eq!(
            launch_named_session("opencode", &args(&["--continue"])),
            None
        );
        assert_eq!(
            launch_named_session("opencode", &args(&["-s", "ses_1", "--fork"])),
            None
        );
        assert_eq!(
            launch_named_session("claude", &args(&["--resume", id])),
            None
        );
        let report =
            agent_session_report_from_launch("codex", &args(&["resume", id]), 7).expect("a report");
        assert!(report.resumed);
        assert_eq!(report.source, b"launch-arguments");
        assert_eq!(report.native_session_id, id.as_bytes());
    }

    #[test]
    fn resumed_launches_are_recognised() {
        let args = |list: &[&str]| list.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
        assert!(launch_resumes_a_session(
            "claude",
            &args(&["--resume", "abc"])
        ));
        assert!(launch_resumes_a_session("/usr/bin/claude", &args(&["-c"])));
        assert!(launch_resumes_a_session("claude", &args(&["--resume=abc"])));
        assert!(launch_resumes_a_session("codex", &args(&["resume", "id"])));
        assert!(!launch_resumes_a_session(
            "claude",
            &args(&["--model", "opus"])
        ));
        assert!(launch_resumes_a_session(
            "codex",
            &args(&["exec", "resume", "--last"])
        ));
        assert!(!launch_resumes_a_session("codex", &args(&["exec", "hi"])));
        // OpenCode, its TUI and `opencode run` alike.
        assert!(launch_resumes_a_session(
            "opencode",
            &args(&["--session", "ses_1"])
        ));
        assert!(launch_resumes_a_session(
            "opencode",
            &args(&["-s", "ses_1"])
        ));
        assert!(launch_resumes_a_session(
            "opencode",
            &args(&["--session=ses_1"])
        ));
        assert!(launch_resumes_a_session(
            "opencode",
            &args(&["run", "-c", "hi"])
        ));
        assert!(!launch_resumes_a_session("opencode", &args(&["run", "hi"])));
    }
}
