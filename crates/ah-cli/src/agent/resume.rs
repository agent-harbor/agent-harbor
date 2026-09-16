// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use ah_domain_types::AgentSoftware;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use clap::Args;
use serde::{Deserialize, Serialize};
use tokio::process::Command;

use super::native_supervisor::native_resume_args;

#[derive(Debug, Clone, Args)]
pub struct AgentResumeArgs {
    /// Native agent family to resume.
    #[arg(long, value_enum)]
    pub agent: AgentSoftware,

    /// AH credential account that owns the native session.
    #[arg(long)]
    pub account: Option<String>,

    /// Working directory override for the resumed native process.
    #[arg(long, value_name = "PATH")]
    pub cwd: Option<PathBuf>,

    /// Native session id printed by the agent.
    pub session_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NativeSessionLineageRecord {
    pub agent: AgentSoftware,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ah_session_id: Option<String>,
    pub original_session_id: String,
    pub latest_session_id: String,
    pub source_account: String,
    pub source_home: PathBuf,
    pub source_transcript: PathBuf,
    pub target_account: Option<String>,
    pub target_home: Option<PathBuf>,
    pub target_transcript: Option<PathBuf>,
    pub working_dir: Option<PathBuf>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NativeSessionLineageStore {
    pub records: Vec<NativeSessionLineageRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeResumeTarget {
    pub agent: AgentSoftware,
    pub account: String,
    pub home: PathBuf,
    pub session_id: String,
    pub transcript: Option<PathBuf>,
    pub working_dir: Option<PathBuf>,
}

impl AgentResumeArgs {
    pub async fn run(&self) -> Result<()> {
        let target = resolve_resume_target(self.agent, self.account.as_deref(), &self.session_id)
            .await
            .with_context(|| {
                format!(
                    "failed to resolve {} session {}",
                    self.agent.cli_arg(),
                    self.session_id
                )
            })?;

        let cwd = self
            .cwd
            .clone()
            .or_else(|| target.working_dir.clone())
            .unwrap_or(std::env::current_dir().context("failed to read current directory")?);

        let binary = native_binary_for_agent(target.agent)?;
        let args = native_resume_args(target.agent, &target.session_id, None)
            .ok_or_else(|| anyhow::anyhow!("{} does not support native resume", target.agent))?;

        let mut command = Command::new(binary);
        command.args(args);
        command.env("HOME", &target.home);
        if target.agent == AgentSoftware::Claude {
            let native_bin = target.home.join(".local/bin");
            let path = prepend_path_dir(&native_bin, std::env::var_os("PATH"));
            command.env("PATH", path);
        }
        command.current_dir(cwd);
        command
            .stdin(std::process::Stdio::inherit())
            .stdout(std::process::Stdio::inherit())
            .stderr(std::process::Stdio::inherit());

        let status = command.status().await.context("failed to run native resume command")?;
        if !status.success() {
            let code = status.code().map_or_else(|| "signal".to_string(), |code| code.to_string());
            anyhow::bail!("native resume command exited with status {code}");
        }

        Ok(())
    }
}

pub fn ah_home() -> PathBuf {
    std::env::var_os("AH_HOME").map(PathBuf::from).unwrap_or_else(|| {
        dirs::home_dir().unwrap_or_else(|| PathBuf::from("/tmp")).join(".agent-harbor")
    })
}

pub fn account_home(agent: AgentSoftware, account: &str) -> Result<PathBuf> {
    Ok(agent_home(agent)?.join("accounts").join(sanitize_account_component(account)?))
}

pub fn agent_home(agent: AgentSoftware) -> Result<PathBuf> {
    let agent_name = match agent {
        AgentSoftware::Claude => "claude",
        AgentSoftware::Codex => "codex",
        AgentSoftware::CursorCli => "cursor-cli",
        AgentSoftware::Copilot => "copilot",
        AgentSoftware::Gemini => "gemini",
        AgentSoftware::Acp => "acp",
        AgentSoftware::Opencode => "opencode",
        _ => anyhow::bail!("{} does not support AH-managed native resume", agent),
    };
    Ok(ah_home().join("agents").join(agent_name))
}

pub fn lineage_store_path() -> PathBuf {
    ah_home().join("native-session-lineage.json")
}

pub async fn load_lineage_store() -> Result<NativeSessionLineageStore> {
    let path = lineage_store_path();
    match tokio::fs::read_to_string(&path).await {
        Ok(content) => serde_json::from_str(&content)
            .with_context(|| format!("failed to parse {}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(NativeSessionLineageStore::default())
        }
        Err(error) => Err(error).with_context(|| format!("failed to read {}", path.display())),
    }
}

pub async fn save_lineage_store(store: &NativeSessionLineageStore) -> Result<()> {
    let path = lineage_store_path();
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }
    let content = serde_json::to_string_pretty(store)?;
    tokio::fs::write(&path, content)
        .await
        .with_context(|| format!("failed to write {}", path.display()))
}

pub async fn record_initial_lineage(
    agent: AgentSoftware,
    account: &str,
    home: &Path,
    session_id: &str,
    transcript: &Path,
    working_dir: Option<&Path>,
    ah_session_id: Option<&str>,
) -> Result<()> {
    let mut store = load_lineage_store().await?;
    let now = Utc::now();
    if let Some(record) = store.records.iter_mut().find(|record| {
        record.agent == agent
            && record.original_session_id == session_id
            && record.source_account == account
    }) {
        record.latest_session_id = session_id.to_string();
        record.source_home = home.to_path_buf();
        record.source_transcript = transcript.to_path_buf();
        record.working_dir = working_dir.map(Path::to_path_buf);
        record.ah_session_id = ah_session_id.map(str::to_string);
        record.updated_at = now;
    } else {
        store.records.push(NativeSessionLineageRecord {
            agent,
            ah_session_id: ah_session_id.map(str::to_string),
            original_session_id: session_id.to_string(),
            latest_session_id: session_id.to_string(),
            source_account: account.to_string(),
            source_home: home.to_path_buf(),
            source_transcript: transcript.to_path_buf(),
            target_account: None,
            target_home: None,
            target_transcript: None,
            working_dir: working_dir.map(Path::to_path_buf),
            updated_at: now,
        });
    }
    save_lineage_store(&store).await
}

pub async fn latest_resume_hint(
    agent: AgentSoftware,
    account: Option<&str>,
) -> Result<Option<String>> {
    let store = load_lineage_store().await?;
    let Some(record) = store
        .records
        .iter()
        .filter(|record| record.agent == agent)
        .filter(|record| {
            account.is_none_or(|wanted| {
                record.target_account.as_deref().unwrap_or(&record.source_account) == wanted
            })
        })
        .max_by_key(|record| record.updated_at)
    else {
        return Ok(None);
    };

    let account_name = record.target_account.as_deref().unwrap_or(&record.source_account);
    Ok(Some(format!(
        "ah agent resume --agent {} --account {} {}",
        agent.cli_arg(),
        account_name,
        record.ah_session_id.as_deref().unwrap_or(&record.original_session_id)
    )))
}

pub async fn record_failover_lineage(
    agent: AgentSoftware,
    target_account: &str,
    target_home: &Path,
    copied_paths: &[PathBuf],
) -> Result<()> {
    let mut store = load_lineage_store().await?;
    let now = Utc::now();
    for copied_path in copied_paths {
        if let Some(session_id) = infer_session_id_from_path(agent, copied_path) {
            let record = store
                .records
                .iter_mut()
                .filter(|record| {
                    record.agent == agent
                        && record.source_account != target_account
                        && (record.original_session_id == session_id
                            || record.latest_session_id == session_id)
                })
                .max_by_key(|record| record.updated_at);

            if let Some(record) = record {
                record.latest_session_id = session_id;
                record.target_account = Some(target_account.to_string());
                record.target_home = Some(target_home.to_path_buf());
                record.target_transcript = Some(copied_path.clone());
                record.updated_at = now;
            }
        }
    }
    save_lineage_store(&store).await
}

pub async fn resolve_resume_target(
    agent: AgentSoftware,
    account: Option<&str>,
    session_id: &str,
) -> Result<NativeResumeTarget> {
    let store = load_lineage_store().await?;
    let mut matches = lineage_matches(&store, agent, account, session_id);

    if matches.is_empty() {
        matches = filesystem_matches(agent, account, session_id).await?;
    }

    if matches.is_empty() {
        anyhow::bail!(
            "No {} session found for id {} in AH-managed account homes",
            agent.cli_arg(),
            session_id
        );
    }

    let mut by_account = BTreeMap::new();
    for target in matches {
        by_account.insert(target.account.clone(), target);
    }
    if by_account.len() > 1 && account.is_none() {
        let accounts = by_account.keys().cloned().collect::<Vec<_>>().join(", ");
        anyhow::bail!(
            "Session {} is ambiguous for {}; pass --account. Matching accounts: {}",
            session_id,
            agent.cli_arg(),
            accounts
        );
    }

    by_account
        .into_values()
        .next()
        .ok_or_else(|| anyhow::anyhow!("resume target disappeared"))
}

fn lineage_matches(
    store: &NativeSessionLineageStore,
    agent: AgentSoftware,
    account: Option<&str>,
    session_id: &str,
) -> Vec<NativeResumeTarget> {
    let mut records = store
        .records
        .iter()
        .filter(|record| {
            record.agent == agent
                && (record.original_session_id == session_id
                    || record.latest_session_id == session_id
                    || record.ah_session_id.as_deref() == Some(session_id))
        })
        .collect::<Vec<_>>();
    records.sort_by_key(|record| record.updated_at);
    records
        .into_iter()
        .rev()
        .filter_map(|record| {
            let account_name = record.target_account.as_ref().unwrap_or(&record.source_account);
            if account.is_some_and(|wanted| wanted != account_name) {
                return None;
            }
            Some(NativeResumeTarget {
                agent,
                account: account_name.clone(),
                home: record.target_home.clone().unwrap_or_else(|| record.source_home.clone()),
                session_id: record.latest_session_id.clone(),
                transcript: record
                    .target_transcript
                    .clone()
                    .or_else(|| Some(record.source_transcript.clone())),
                working_dir: record.working_dir.clone(),
            })
        })
        .collect()
}

async fn filesystem_matches(
    agent: AgentSoftware,
    account: Option<&str>,
    session_id: &str,
) -> Result<Vec<NativeResumeTarget>> {
    let account_homes = if let Some(account) = account {
        vec![(account.to_string(), account_home(agent, account)?)]
    } else {
        discover_account_homes(agent).await?
    };

    let mut matches = Vec::new();
    for (account, home) in account_homes {
        if let Some(transcript) = find_native_transcript(agent, &home, session_id).await? {
            matches.push(NativeResumeTarget {
                agent,
                account,
                home,
                session_id: session_id.to_string(),
                transcript: Some(transcript),
                working_dir: None,
            });
        }
    }
    Ok(matches)
}

async fn discover_account_homes(agent: AgentSoftware) -> Result<Vec<(String, PathBuf)>> {
    let accounts_dir = agent_home(agent)?.join("accounts");
    let mut entries = match tokio::fs::read_dir(&accounts_dir).await {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("failed to read {}", accounts_dir.display()));
        }
    };

    let mut homes = Vec::new();
    while let Some(entry) = entries.next_entry().await? {
        if entry.file_type().await?.is_dir() {
            homes.push((
                entry.file_name().to_string_lossy().to_string(),
                entry.path(),
            ));
        }
    }
    Ok(homes)
}

async fn find_native_transcript(
    agent: AgentSoftware,
    home: &Path,
    session_id: &str,
) -> Result<Option<PathBuf>> {
    let root = match agent {
        AgentSoftware::Claude => home.join(".claude").join("projects"),
        AgentSoftware::Codex => home.join(".codex").join("sessions"),
        _ => anyhow::bail!("{} does not support AH-managed native resume", agent),
    };
    find_transcript_under(agent, &root, session_id).await
}

async fn find_transcript_under(
    agent: AgentSoftware,
    root: &Path,
    session_id: &str,
) -> Result<Option<PathBuf>> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let mut entries = match tokio::fs::read_dir(&dir).await {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("failed to read {}", dir.display()));
            }
        };
        while let Some(entry) = entries.next_entry().await? {
            let path = entry.path();
            let file_type = entry.file_type().await?;
            if file_type.is_dir() {
                stack.push(path);
            } else if file_type.is_file() && transcript_matches(agent, &path, session_id) {
                return Ok(Some(path));
            }
        }
    }
    Ok(None)
}

fn transcript_matches(agent: AgentSoftware, path: &Path, session_id: &str) -> bool {
    match agent {
        AgentSoftware::Claude => {
            path.file_name().and_then(|name| name.to_str()) == Some(&format!("{session_id}.jsonl"))
        }
        AgentSoftware::Codex => path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.contains(session_id) && name.ends_with(".jsonl")),
        _ => false,
    }
}

fn infer_session_id_from_path(agent: AgentSoftware, path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    match agent {
        AgentSoftware::Claude => name.strip_suffix(".jsonl").map(str::to_string),
        AgentSoftware::Codex => name
            .strip_suffix(".jsonl")?
            .rsplit_once('-')
            .map(|(_, session)| session.to_string()),
        _ => None,
    }
}

fn native_binary_for_agent(agent: AgentSoftware) -> Result<String> {
    match agent {
        AgentSoftware::Claude => Ok(std::env::var("AH_CLAUDE_BINARY")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| "claude".to_string())),
        AgentSoftware::Codex => Ok(std::env::var("AH_CODEX_BINARY")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| "codex".to_string())),
        _ => anyhow::bail!("{} does not support native resume", agent),
    }
}

fn prepend_path_dir(dir: &Path, existing: Option<std::ffi::OsString>) -> std::ffi::OsString {
    let mut paths = vec![dir.to_path_buf()];
    if let Some(existing) = existing {
        paths.extend(std::env::split_paths(&existing));
    }
    std::env::join_paths(paths).unwrap_or_else(|_| dir.as_os_str().to_os_string())
}

fn sanitize_account_component(account_name: &str) -> Result<String> {
    let trimmed = account_name.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        anyhow::bail!("Credential account name cannot be used as a native HOME component");
    }
    let sanitized: String = trimmed
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    if sanitized.is_empty() || sanitized == "." || sanitized == ".." {
        anyhow::bail!("Credential account name cannot be used as a native HOME component");
    }
    Ok(sanitized)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_resume_prefers_failover_target_lineage() {
        let store = NativeSessionLineageStore {
            records: vec![NativeSessionLineageRecord {
                agent: AgentSoftware::Claude,
                original_session_id: "sid-1".to_string(),
                ah_session_id: None,
                latest_session_id: "sid-1".to_string(),
                source_account: "personal".to_string(),
                source_home: PathBuf::from("/ah/agents/claude/accounts/personal"),
                source_transcript: PathBuf::from(
                    "/ah/agents/claude/accounts/personal/.claude/projects/x/sid-1.jsonl",
                ),
                target_account: Some("work".to_string()),
                target_home: Some(PathBuf::from("/ah/agents/claude/accounts/work")),
                target_transcript: Some(PathBuf::from(
                    "/ah/agents/claude/accounts/work/.claude/projects/x/sid-1.jsonl",
                )),
                working_dir: Some(PathBuf::from("/repo")),
                updated_at: Utc::now(),
            }],
        };

        let matches = lineage_matches(&store, AgentSoftware::Claude, None, "sid-1");

        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].account, "work");
        assert_eq!(
            matches[0].home,
            PathBuf::from("/ah/agents/claude/accounts/work")
        );
        assert_eq!(matches[0].working_dir, Some(PathBuf::from("/repo")));
    }

    #[test]
    fn transcript_matching_is_agent_specific() {
        assert!(transcript_matches(
            AgentSoftware::Claude,
            Path::new("sid-1.jsonl"),
            "sid-1"
        ));
        assert!(transcript_matches(
            AgentSoftware::Codex,
            Path::new("rollout-2026-04-30T00-00-00-sid-2.jsonl"),
            "sid-2"
        ));
        assert!(!transcript_matches(
            AgentSoftware::Claude,
            Path::new("rollout-2026-04-30T00-00-00-sid-2.jsonl"),
            "sid-2"
        ));
    }
}
