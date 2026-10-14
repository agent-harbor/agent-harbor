// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Resolve reporting at launch, before environment scrubbing or sandbox entry.
//! Contract: specs/Sub-Session-Reporting.md.

use ah_agents::AgentLaunchConfig;
use ah_domain_types::AgentSoftware;
use ah_local_db::{Database, SessionStore, SpawnParentage, TenantContext};
use std::path::PathBuf;

pub const ARTIFACTS_ENV: &str = "AH_SESSION_ARTIFACTS_DIR";
pub const REPORT_ENV: &str = "AH_SESSION_REPORT_FILE";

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
    let supervisor = std::env::var("AH_SUPERVISOR_SESSION_ID").ok();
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
    // Ordinary top-level config assembly must not create a ledger.
    if recipient.is_none()
        && recorded_parents.is_empty()
        && (session_id.is_none() || !db_path.exists())
    {
        return Ok(());
    }
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let db = Database::open_sqlite_path(&db_path, &Default::default()).await?;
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
        return Ok(());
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
        if Some(parent.session_id.as_str()) != session_id && !parents.contains(&parent.session_id) {
            parents.push(parent.session_id);
        }
    }
    if parents.is_empty() {
        return Ok(());
    }
    let id = session_id
        .filter(|id| !parents.iter().any(|parent| parent == id))
        .map(str::to_owned)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let mut row = existing
        .filter(|row| row.id == id)
        .unwrap_or_else(|| crate::run_sessions::blank_record(&id));
    SpawnParentage::from_ids(&parents).record_on(&mut row);
    row.workspace_path = Some(config.working_dir.to_string_lossy().into_owned());
    let artifacts = crate::agent_launchers::compute_ahr_path(Some(&id))
        .ok_or_else(|| anyhow::anyhow!("cannot create recording directory for {id}"))?
        .parent()
        .expect("recording has a directory")
        .join("artifacts");
    std::fs::create_dir_all(&artifacts)?;
    let artifacts = artifacts.canonicalize()?;
    let report = artifacts.join("report.md");
    // Never truncate an account already written by the agent on a retry.
    std::fs::OpenOptions::new().create(true).append(true).open(&report)?;
    let mut runtime: serde_json::Value = row
        .runtime_config
        .as_deref()
        .map(serde_json::from_str)
        .transpose()?
        .unwrap_or_else(|| serde_json::json!({}));
    anyhow::ensure!(
        runtime.is_object(),
        "session runtime_config must be an object"
    );
    runtime["sub_session_reporting"] = serde_json::json!({
        "artifacts_dir": artifacts, "report_file": report,
    });
    // Session projections may rewrite runtime_config when status changes. Keep
    // the launch contract beside the recording as well, outside the agent's
    // writable artifact subtree, so report ingestion never depends on that.
    std::fs::write(
        artifacts
            .parent()
            .expect("session directory")
            .join("sub-session-reporting.json"),
        serde_json::to_vec(&runtime["sub_session_reporting"])?,
    )?;
    row.runtime_config = Some(serde_json::to_string(&runtime)?);
    if store.get(&id).await?.is_some() {
        store.update(&row).await?;
    } else {
        store.insert(&row).await?;
    }
    // The base builder may already carry the enclosing session id. Replace it
    // rather than relying on adapters to agree about first/last-value wins.
    config
        .env_vars
        .retain(|(key, _)| !["AH_SESSION_ID", ARTIFACTS_ENV, REPORT_ENV].contains(&key.as_str()));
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
