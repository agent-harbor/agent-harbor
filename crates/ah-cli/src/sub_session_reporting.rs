// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Resolve reporting at launch, before environment scrubbing or sandbox entry.
//! Contract: specs/Sub-Session-Reporting.md.

use ah_agents::AgentLaunchConfig;
use ah_domain_types::AgentSoftware;
use ah_local_db::{Database, SessionStore, SpawnParentage, TenantContext};
use std::path::PathBuf;

pub use ah_core::session_report_file::{
    SESSION_ARTIFACTS_DIR_ENV as ARTIFACTS_ENV, SESSION_REPORT_FILE_ENV as REPORT_ENV,
};

/// Apply the resolved launch fact, preserving existing SDK/reviewer parentage.
/// Forks and continuations reuse their prompt snapshot and bypass assembly.
pub async fn configure(
    session_id: Option<&str>,
    software: AgentSoftware,
    acp: bool,
    runner_owned_session: bool,
    lib: &ah_lib_loader::AhLib,
    config: &mut AgentLaunchConfig,
) -> anyhow::Result<()> {
    let mut candidate = config.clone();
    if let Err(error) = configure_inner(
        session_id,
        software,
        acp,
        runner_owned_session,
        lib,
        &mut candidate,
    )
    .await
    {
        tracing::warn!(%error, "sub-session reporting unavailable; continuing launch without a report file");
    } else {
        *config = candidate;
    }
    Ok(())
}

async fn configure_inner(
    session_id: Option<&str>,
    software: AgentSoftware,
    acp: bool,
    runner_owned_session: bool,
    lib: &ah_lib_loader::AhLib,
    config: &mut AgentLaunchConfig,
) -> anyhow::Result<()> {
    let context: Option<serde_json::Value> = std::env::var("AH_LAUNCH_REPORTING_CONTEXT")
        .ok()
        .map(|raw| serde_json::from_str(&raw))
        .transpose()?;
    let context = context
        .filter(|value| value["session_id"].as_str().is_some_and(|id| Some(id) == session_id));
    if context.as_ref().is_some_and(|value| value["reuse_prompt"] == true) {
        return Ok(());
    }
    let recorded_parents: Vec<String> = context
        .as_ref()
        .map(|value| serde_json::from_value(value["parent_session_ids"].clone()))
        .transpose()?
        .unwrap_or_default();
    let enclosing = std::env::var("AH_SESSION_ID").ok();
    let supervisor = crate::session_progress::notify_session_from_env();
    // A bare `ah agent start` inherits clap's session-id default from its
    // parent. It must get a new identity. Recorder and daemon launches already
    // own an id, established by their context snapshot or runner socket.
    let session_id = if context.is_none()
        && !runner_owned_session
        && enclosing.as_deref().is_some_and(|id| Some(id) == session_id)
    {
        None
    } else {
        session_id
    };

    let recipient = crate::session_progress::resolve_recipient_session(
        None,
        enclosing.as_deref(),
        supervisor.as_deref(),
    );
    let db_path = Database::default_daemon_path()?;
    // On a hub whose state is in PostgreSQL the session rows are the
    // daemon's: the parentage is recorded through it, and the file (which
    // holds no registry there, and may not exist) is never opened
    // (`specs/Auto-Daemonization.md` § "Work that runs once per host").
    let hub = crate::run_sessions::RunSessions::registry_handle(
        &db_path,
        session_id.unwrap_or("sub-session-reporting"),
    );
    // Ordinary top-level config assembly must not create a ledger.
    if recipient.is_none()
        && recorded_parents.is_empty()
        && (session_id.is_none() || (hub.is_none() && !db_path.exists()))
    {
        return Ok(());
    }
    let Some((id, parents)) = record_parentage_at(
        &db_path,
        hub.as_ref(),
        session_id,
        recorded_parents,
        recipient.map(|parent| parent.session_id),
        config.working_dir.to_string_lossy().into_owned(),
    )
    .await?
    else {
        return Ok(());
    };
    let report = ah_core::session_report_file::session_report_file(&id)
        .ok_or_else(|| anyhow::anyhow!("invalid reporting session id: {id}"))?;
    let artifacts = report.parent().expect("report has an artifacts directory");
    std::fs::create_dir_all(artifacts)?;
    anyhow::ensure!(
        !std::fs::symlink_metadata(artifacts)?.file_type().is_symlink(),
        "artifacts directory is a symlink"
    );
    let artifacts = artifacts.canonicalize()?;
    let report = artifacts.join(ah_core::session_report_file::SESSION_REPORT_FILE_NAME);
    // Never truncate an account already written by the agent on a retry.
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(&report)?;
    anyhow::ensure!(file.metadata()?.is_file(), "report is not a regular file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        anyhow::ensure!(
            file.metadata()?.nlink() == 1,
            "report has multiple hard links"
        );
    }
    // The base builder may already carry the enclosing session id. Replace it
    // rather than relying on adapters to agree about first/last-value wins.
    config
        .env_vars
        .retain(|(key, _)| !["AH_SESSION_ID", ARTIFACTS_ENV, REPORT_ENV].contains(&key.as_str()));
    // The DIRECT parent is a routing coordinate, not access to its ledger.
    // Export it deliberately through command env so the sandbox's
    // inherited-env allowlist does not erase the parent named by the blocker
    // command. It is deliberately NOT the notification recipient
    // (`AH_NOTIFY_SESSION_ID` / its alias `AH_SUPERVISOR_SESSION_ID`): a
    // reviewer's parent is its review-run node, whose queue no monitor reads,
    // while its notifications belong to the agent that ran `ah review`. The
    // recipient is inherited unchanged (specs/Agent-Notification-Channel.md
    // § "The parent and the notification recipient are two variables").
    let parent_env = crate::session_progress::ENV_PARENT_SESSION_ID;
    config.env_vars.retain(|(key, _)| key != parent_env);
    config.env_vars.push((parent_env.into(), parents[0].clone()));
    if let Ok(server) = std::env::var("AH_REMOTE_SERVER") {
        if !server.trim().is_empty() {
            config.env_vars.retain(|(key, _)| key != "AH_REMOTE_SERVER");
            config.env_vars.push(("AH_REMOTE_SERVER".into(), server));
        }
    }
    config.env_vars.extend([
        ("AH_SESSION_ID".into(), id),
        (
            ARTIFACTS_ENV.into(),
            artifacts.to_string_lossy().into_owned(),
        ),
        (REPORT_ENV.into(), report.to_string_lossy().into_owned()),
    ]);
    let text = lib.load_category_asset("roles/fragments", "sub-session-reporting.md")?;
    anyhow::ensure!(
        !text.trim().is_empty(),
        "sub-session reporting fragment is empty"
    );
    deliver(software, acp, text, config);
    Ok(())
}

/// Record the parentage of a launch where the registry is: through the hub's
/// daemon (`hub`, a hub whose state is in PostgreSQL; it fails at once when no
/// daemon answers, and the launch goes on without its report file), else in
/// the daemon database at `db_path`.
pub(crate) async fn record_parentage_at(
    db_path: &std::path::Path,
    hub: Option<&crate::run_sessions::RunSessions>,
    session_id: Option<&str>,
    recorded_parents: Vec<String>,
    recipient: Option<String>,
    workspace_path: String,
) -> anyhow::Result<Option<(String, Vec<String>)>> {
    if let Some(hub) = hub {
        let op = crate::session_write::RegistryOp::RecordSpawnParentage {
            session_id: session_id.map(str::to_owned),
            recorded_parents,
            recipient,
            workspace_path,
        };
        return match hub.registry(op).await {
            crate::run_sessions::RegistryAnswer::Value(value) => Ok(serde_json::from_value(value)?),
            other => {
                anyhow::bail!("the hub's daemon did not record the session's parentage: {other:?}")
            }
        };
    }
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let db = Database::open_sqlite_path(db_path, &Default::default()).await?;
    record_parentage(&db, session_id, recorded_parents, recipient, workspace_path).await
}

/// Record a launch's spawn parentage and workspace on its session row in
/// `db`: the daemon's store on a hub, the file on a SQLite host. `None` when
/// there is nothing to record (a fork or a continuation, or no parent); else
/// the session it was recorded on and its parents, first the one it reports
/// to.
pub(crate) async fn record_parentage(
    db: &Database,
    session_id: Option<&str>,
    recorded_parents: Vec<String>,
    recipient: Option<String>,
    workspace_path: String,
) -> anyhow::Result<Option<(String, Vec<String>)>> {
    let tenant = match session_id {
        Some(id) => SessionStore::tenant_id_for_session(db.pool(), id)
            .await?
            .map(|id| ah_local_db::TenantId::new(&id))
            .transpose()?
            .map(TenantContext::new)
            .unwrap_or_default(),
        None => TenantContext::default(),
    };
    let store = SessionStore::new(db.pool(), &tenant);
    let existing = match session_id {
        Some(id) => store.get(id).await?,
        None => None,
    };
    if existing
        .as_ref()
        .is_some_and(|row| row.forked_from_session_id.is_some() || row.continues_from.is_some())
    {
        return Ok(None);
    }
    let mut parents = existing
        .as_ref()
        .map(|row| SpawnParentage::decode(row.parent_session_ids.as_deref()).ids().to_vec())
        .unwrap_or_default();
    for parent in recorded_parents {
        if !parents.contains(&parent) {
            parents.push(parent);
        }
    }
    if let Some(parent) = recipient {
        // A recorder/daemon re-exec names THIS session in AH_SESSION_ID.
        // The waiting session in that case is carried separately or in the row.
        if Some(parent.as_str()) != session_id && !parents.contains(&parent) {
            parents.push(parent);
        }
    }
    if parents.is_empty() {
        return Ok(None);
    }
    let id = session_id
        .filter(|id| !parents.iter().any(|parent| parent == id))
        .map(str::to_owned)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let mut row = existing
        .filter(|row| row.id == id)
        .unwrap_or_else(|| crate::run_sessions::blank_record(&id));
    SpawnParentage::from_ids(&parents).record_on(&mut row);
    row.workspace_path = Some(workspace_path);
    if store.get(&id).await?.is_some() {
        store.update(&row).await?;
    } else {
        store.insert(&row).await?;
    }
    Ok(Some((id, parents)))
}

fn deliver(software: AgentSoftware, acp: bool, text: String, config: &mut AgentLaunchConfig) {
    // ACP bridges expose no native system-prompt CLI channel. Their first
    // prompt (including an empty start's follow-up) carries the fallback.
    if !acp && matches!(software, AgentSoftware::Claude | AgentSoftware::Codex) {
        if let Some(system) = config.system_prompt.as_mut() {
            system.text.push_str("\n\n");
            system.text.push_str(&text);
        } else {
            config.system_prompt =
                Some(ah_agents::traits::AgentSystemPrompt { text, append: true });
        }
    } else if let Some(prompt) = config.prompt.as_mut() {
        *prompt = format!("{text}\n\n{prompt}");
    }
}

/// Empty ACP starts have no initial turn; carry the fragment with the first
/// follow-up, using the same take-once preamble mechanism as role prompts.
pub fn pending_preamble(
    config: &AgentLaunchConfig,
    lib: &ah_lib_loader::AhLib,
) -> anyhow::Result<Option<String>> {
    if config.prompt.is_none() && artifacts_dir(config).is_some() {
        return Ok(Some(lib.load_category_asset(
            "roles/fragments",
            "sub-session-reporting.md",
        )?));
    }
    Ok(None)
}

/// Only this session's artifact subtree is granted write access, never the
/// recording root or the ledger next to it.
pub fn artifacts_dir(config: &AgentLaunchConfig) -> Option<PathBuf> {
    config
        .env_vars
        .iter()
        .find(|(key, _)| key == ARTIFACTS_ENV)
        .map(|(_, value)| PathBuf::from(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn sub_session_reporting_delivery_contract_for_every_agent() {
        let text = include_str!("../../../ah-lib/roles/fragments/sub-session-reporting.md");
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/ah-report");
        std::fs::create_dir_all(&directory).unwrap();
        let log = directory.join(format!("delivery-contract-{}.log", uuid::Uuid::new_v4()));
        std::fs::write(
            &log,
            "Checking native vs first-user-turn delivery for every agent\n",
        )
        .unwrap();
        for &software in AgentSoftware::all() {
            for acp in [false, true] {
                let mut config = AgentLaunchConfig::new("unused").prompt("task");
                deliver(software, acp, text.into(), &mut config);
                if !acp && matches!(software, AgentSoftware::Claude | AgentSoftware::Codex) {
                    assert_eq!(
                        config.system_prompt.expect("native instruction channel").text,
                        text,
                        "log: {}",
                        log.display()
                    );
                    assert_eq!(config.prompt.as_deref(), Some("task"));
                } else {
                    assert!(config.system_prompt.is_none());
                    assert_eq!(config.prompt.unwrap(), format!("{text}\n\ntask"));
                }
            }
        }
    }
}
