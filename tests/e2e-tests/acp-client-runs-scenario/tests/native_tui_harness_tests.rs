// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Native TUI Harness Tests (M12)
//!
//! These tests verify the NativeTuiHarness implementation that executes
//! scenarios through the agent's native terminal interface using PTY.
//!
//! # Test Strategy
//!
//! Unlike the ACP client tests which communicate via ACP JSON-RPC,
//! these tests verify harness infrastructure that:
//! - Spawns agents in their native TUI mode (not ACP mode)
//! - Uses PTY for terminal emulation
//! - Captures events via session file watching
//!
//! # Limitations
//!
//! - Requires actual agent binaries to be available (opencode-local, etc.)
//! - Session file watching depends on agent writing to expected locations
//! - Some agents may require interactive input not easily automated
//!
//! # Architecture
//!
//! The NativeTuiHarness uses:
//! - portable-pty for PTY creation and input
//! - LLM API Proxy for scenario playback
//! - SessionFileWatcher for event capture
//! - Event conversion from SessionFileEvent to TestEvent

use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::native_tui_harness::{
    CLAUDE_NATIVE_SMOKE_MODEL, CODEX_NATIVE_SMOKE_MODEL, GEMINI_NATIVE_SMOKE_MODEL,
    NativeTuiHarnessBuilder,
};
use acp_client_runs_scenario::test_harness::{TestEvent, TestHarness};
use acp_client_runs_scenario::version_matrix::ResolvedAgentLaunch;
use ah_core::agent_paths::{goose_isolated_path_root, goose_sessions_db_path_under_path_root};
use ah_rest_api_contract::SessionEvent;
use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags};
use sha2::{Digest, Sha256};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tempfile::TempDir;
use tracing::info;
use uuid::Uuid;

const VERIFIED_CODEX_VERSION: &str = "0.144.1";
const VERIFIED_GEMINI_VERSION: &str = "0.40.1";
const VERIFIED_GEMINI_BINARY: &str =
    "/nix/store/81qvf2m11bq43sr1svid7gvwhnppxk6f-gemini-cli-0.40.1/bin/gemini";

struct PersistentTestLog {
    path: PathBuf,
}

#[derive(Debug, PartialEq)]
struct GooseDatabaseState {
    session_ids: Vec<String>,
    messages: Vec<(String, String, serde_json::Value)>,
}

#[derive(Debug, PartialEq)]
struct CopilotSessionState {
    events_path: PathBuf,
    event_count: usize,
    session_start: serde_json::Value,
    messages: Vec<(String, String)>,
}

#[derive(Debug)]
struct CodexRolloutState {
    path: PathBuf,
    session_meta: serde_json::Value,
    response_messages: Vec<(String, String)>,
    contents: String,
}

#[derive(Debug)]
struct ClaudeSessionState {
    path: PathBuf,
    session_id: String,
    version: String,
    semantic_messages: Vec<(String, String)>,
    bootstrap_record_types: Vec<String>,
    contents: String,
}

#[derive(Debug)]
struct GeminiSessionState {
    path: PathBuf,
    project_slug: String,
    project_marker: String,
    metadata: serde_json::Value,
    semantic_messages: Vec<(String, String)>,
    metadata_updates: Vec<serde_json::Value>,
    contents: String,
}

fn collect_claude_session_paths(directory: &Path, paths: &mut Vec<PathBuf>) -> Result<()> {
    let metadata = match std::fs::symlink_metadata(directory) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).context("inspect isolated Claude session directory"),
    };
    anyhow::ensure!(
        metadata.is_dir() && !metadata.file_type().is_symlink(),
        "Claude session search root is not a real directory: {}",
        directory.display()
    );
    for entry in std::fs::read_dir(directory)
        .with_context(|| format!("read Claude session directory {}", directory.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            collect_claude_session_paths(&path, paths)?;
        } else if file_type.is_file() && path.extension() == Some(std::ffi::OsStr::new("jsonl")) {
            paths.push(path);
        }
    }
    Ok(())
}

fn claude_message_text(message: &serde_json::Value) -> Result<String> {
    match message.get("content") {
        Some(serde_json::Value::String(content)) => Ok(content.clone()),
        Some(serde_json::Value::Array(parts)) => Ok(parts
            .iter()
            .filter(|part| part.get("type") == Some(&serde_json::json!("text")))
            .filter_map(|part| part.get("text"))
            .filter_map(serde_json::Value::as_str)
            .collect::<Vec<_>>()
            .join("\n")),
        _ => anyhow::bail!("Claude semantic message omitted string/text-array content"),
    }
}

fn read_claude_session_states(session_root: &Path) -> Result<Vec<ClaudeSessionState>> {
    let mut paths = Vec::new();
    collect_claude_session_paths(session_root, &mut paths)?;
    paths.sort();

    paths
        .into_iter()
        .map(|path| {
            let contents = std::fs::read_to_string(&path)
                .with_context(|| format!("read Claude transcript {}", path.display()))?;
            anyhow::ensure!(
                contents.ends_with('\n'),
                "Claude transcript has an incomplete trailing record: {}",
                path.display()
            );
            let expected_session_id = path
                .file_stem()
                .and_then(|name| name.to_str())
                .context("Claude transcript filename is not UTF-8")?
                .to_string();
            Uuid::parse_str(&expected_session_id)
                .context("Claude main transcript filename is not a session UUID")?;
            let mut version = None;
            let mut semantic_messages = Vec::new();
            let mut bootstrap_record_types = Vec::new();
            for (line_index, line) in contents.lines().enumerate() {
                let record: serde_json::Value = serde_json::from_str(line).with_context(|| {
                    format!(
                        "parse Claude transcript {}:{}",
                        path.display(),
                        line_index + 1
                    )
                })?;
                if let Some(session_id) =
                    record.get("sessionId").and_then(serde_json::Value::as_str)
                {
                    anyhow::ensure!(
                        session_id == expected_session_id,
                        "Claude transcript mixed session IDs in {}",
                        path.display()
                    );
                }
                if let Some(record_version) =
                    record.get("version").and_then(serde_json::Value::as_str)
                {
                    match &version {
                        Some(existing) => anyhow::ensure!(
                            existing == record_version,
                            "Claude transcript mixed client versions in {}",
                            path.display()
                        ),
                        None => version = Some(record_version.to_string()),
                    }
                }

                let record_type = record
                    .get("type")
                    .and_then(serde_json::Value::as_str)
                    .context("Claude transcript record omitted type")?;
                match record_type {
                    "user" | "assistant" => {
                        anyhow::ensure!(
                            record.get("isSidechain").and_then(serde_json::Value::as_bool)
                                == Some(false),
                            "Claude main transcript semantic record omitted an explicit false \
                             sidechain marker"
                        );
                        let message = record
                            .get("message")
                            .context("Claude semantic record omitted message")?;
                        let role = message
                            .get("role")
                            .and_then(serde_json::Value::as_str)
                            .context("Claude semantic message omitted role")?;
                        anyhow::ensure!(
                            role == record_type,
                            "Claude record/message role mismatch: type={record_type} role={role}"
                        );
                        let text = claude_message_text(message)?;
                        if !text.is_empty() {
                            semantic_messages.push((role.to_string(), text));
                        }
                    }
                    // These are current Claude bootstrap/control artifacts, not
                    // conversational messages. Keep their exact types as evidence
                    // and do not broadly discard unknown record shapes.
                    "mode"
                    | "permission-mode"
                    | "file-history-snapshot"
                    | "attachment"
                    | "ai-title"
                    | "system"
                    | "queue-operation" => {
                        bootstrap_record_types.push(record_type.to_string());
                    }
                    other => anyhow::bail!(
                        "unexpected Claude transcript record type {other:?} in {}",
                        path.display()
                    ),
                }
            }
            Ok(ClaudeSessionState {
                path,
                session_id: expected_session_id,
                version: version.context("Claude transcript omitted client version")?,
                semantic_messages,
                bootstrap_record_types,
                contents,
            })
        })
        .collect()
}

fn current_claude_flake_pin(log: &PersistentTestLog) -> Result<String> {
    let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .context("resolve workspace root from native-TUI test package")?
        .to_path_buf();
    let versions_path = workspace_root.join("nix/agent-versions.nix");
    let versions = std::fs::read_to_string(&versions_path)
        .with_context(|| format!("read Claude flake pin {}", versions_path.display()))?;
    let pins = versions
        .lines()
        .filter_map(|line| {
            let (name, value) = line.trim().split_once('=')?;
            (name.trim() == "claude-code-default")
                .then(|| value.trim().trim_end_matches(';').trim().trim_matches('"').to_string())
        })
        .collect::<Vec<_>>();
    anyhow::ensure!(
        pins.len() == 1 && !pins[0].is_empty(),
        "Claude flake pin was not unique: {pins:?}; {}",
        log.failure_hint()
    );
    let claude_path = which::which("claude").context("resolve packaged Claude from PATH")?;
    let canonical_claude_path = dunce::canonicalize(&claude_path).with_context(|| {
        format!(
            "canonicalize packaged Claude executable {}",
            claude_path.display()
        )
    })?;
    let expected_store_suffix = format!("-claude-code-{}/bin/claude", pins[0]);
    let canonical_claude_text = canonical_claude_path.to_string_lossy();
    anyhow::ensure!(
        canonical_claude_path.starts_with("/nix/store")
            && canonical_claude_text.contains(&expected_store_suffix),
        "Claude on PATH is not the uniquely pinned Nix package {}: {}; {}",
        pins[0],
        canonical_claude_path.display(),
        log.failure_hint()
    );
    let output = std::process::Command::new(&canonical_claude_path)
        .arg("--version")
        .output()
        .context("run packaged Claude --version")?;
    let installed_version = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    log.append(format!(
        "claude_version_pin_path={}\nclaude_version_pins={pins:?}\nclaude_path={}\n\
         canonical_claude_path={}\ninstalled_version={installed_version:?}",
        versions_path.display(),
        claude_path.display(),
        canonical_claude_path.display()
    ))?;
    anyhow::ensure!(
        output.status.success() && installed_version.split_whitespace().any(|word| word == pins[0]),
        "installed packaged Claude did not match unique flake pin {:?}; {}",
        pins[0],
        log.failure_hint()
    );
    Ok(pins.into_iter().next().expect("validated one Claude pin"))
}

fn assert_claude_messages_request(
    contents: &str,
    pinned_version: &str,
    log: &PersistentTestLog,
) -> Result<()> {
    let requests = contents
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(serde_json::from_str::<serde_json::Value>)
        .collect::<serde_json::Result<Vec<_>>>()?
        .into_iter()
        .filter(|record| record["type"] == "request")
        .collect::<Vec<_>>();
    let request_ids = requests
        .iter()
        .filter_map(|request| request["request_id"].as_str())
        .collect::<std::collections::BTreeSet<_>>();
    let mut requests_by_id = std::collections::BTreeMap::<&str, Vec<serde_json::Value>>::new();
    for request in &requests {
        let request_id = request["request_id"]
            .as_str()
            .context("Claude proxy request omitted request_id")?;
        let mut canonical = request.clone();
        canonical
            .as_object_mut()
            .context("Claude proxy request record was not an object")?
            .remove("timestamp")
            .context("Claude proxy request record omitted capture timestamp")?;
        requests_by_id.entry(request_id).or_default().push(canonical);
    }
    log.append(format!(
        "parsed_claude_proxy_requests={requests:#?}\nrequest_ids={request_ids:#?}\n\
         requests_by_id={requests_by_id:#?}"
    ))?;

    let common_contract = |request: &serde_json::Value| {
        request["method"] == "POST"
            && request["path"] == "/v1/messages"
            && request["client_format"] == "Anthropic"
            && request["agent"] == "claude-code"
            && request["version"] == pinned_version
            && request["wire"] == "chat"
            && request["api_key"] == "test-session"
            && request["body"]["model"] == CLAUDE_NATIVE_SMOKE_MODEL
            && request["body"]["max_tokens"] == 32_000
            && request["body"]["stream"] == true
    };
    let title_requests = requests
        .iter()
        .filter(|request| {
            request["body"]["output_config"]["format"]["type"] == "json_schema"
                && request["body"]["output_config"]["format"]["schema"]["required"]
                    .as_array()
                    .is_some_and(|required| required.len() == 1 && required[0] == "title")
                && request["body"]["tools"].as_array().is_some_and(Vec::is_empty)
                && request["body"]["messages"].as_array().is_some_and(|messages| {
                    messages.iter().any(|message| {
                        message["role"] == "user"
                            && message["content"].as_array().is_some_and(|parts| {
                                parts.iter().any(|part| {
                                    part["type"] == "text"
                                        && part["text"].as_str().is_some_and(|text| {
                                            text.contains("<session>\nWhat is 2+2?\n</session>")
                                                && text.contains("Write the title")
                                        })
                                })
                            })
                    })
                })
        })
        .collect::<Vec<_>>();
    let turn_requests = requests
        .iter()
        .filter(|request| {
            request["body"]["output_config"]["format"].is_null()
                && request["body"]["tools"].as_array().is_some_and(|tools| !tools.is_empty())
                && request["body"]["messages"].as_array().is_some_and(|messages| {
                    messages.iter().any(|message| {
                        message["role"] == "user"
                            && (message["content"] == "What is 2+2?"
                                || message["content"].as_array().is_some_and(|parts| {
                                    parts.iter().any(|part| {
                                        part["type"] == "text" && part["text"] == "What is 2+2?"
                                    })
                                }))
                    })
                })
        })
        .collect::<Vec<_>>();
    anyhow::ensure!(
        requests.len() == 4
            && request_ids.len() == 2
            && requests.iter().all(common_contract)
            && requests_by_id
                .values()
                .all(|pair| { pair.len() == 2 && pair.windows(2).all(|rows| rows[0] == rows[1]) })
            && title_requests.len() == 2
            && title_requests[0]["request_id"] == title_requests[1]["request_id"]
            && turn_requests.len() == 2
            && turn_requests[0]["request_id"] == turn_requests[1]["request_id"]
            && title_requests[0]["request_id"] != turn_requests[0]["request_id"],
        "packaged Claude did not send exactly one title bootstrap and one semantic Messages \
         request, each as one identical observation/playback pair with no retry IDs; {}",
        log.failure_hint()
    );
    Ok(())
}

fn assert_current_claude_session(
    states: &[ClaudeSessionState],
    workspace: &Path,
    pinned_version: &str,
    log: &PersistentTestLog,
) -> Result<()> {
    log.append(format!(
        "claude_workspace={}\nclaude_session_states={states:#?}",
        workspace.display()
    ))?;
    anyhow::ensure!(
        states.len() == 1,
        "packaged Claude did not create exactly one isolated main transcript; {}",
        log.failure_hint()
    );
    let state = &states[0];
    let session_root = dunce::canonicalize(workspace)?.join(".claude/projects");
    anyhow::ensure!(
        state.path.starts_with(&session_root)
            && state.path.file_stem().and_then(|name| name.to_str())
                == Some(state.session_id.as_str())
            && state.version == pinned_version
            && state.semantic_messages
                == vec![
                    ("user".to_string(), "What is 2+2?".to_string()),
                    ("assistant".to_string(), "The answer is 4.".to_string()),
                ]
            && state.bootstrap_record_types.iter().any(|kind| kind == "mode")
            && state.bootstrap_record_types.iter().any(|kind| kind == "system"),
        "unexpected current Claude transcript identity, version, artifacts, or semantic turn; {}",
        log.failure_hint()
    );
    Ok(())
}

fn current_packaged_gemini(log: &PersistentTestLog) -> Result<PathBuf> {
    let resolved = which::which("gemini").context("resolve packaged Gemini from PATH")?;
    let canonical = dunce::canonicalize(&resolved)
        .with_context(|| format!("canonicalize packaged Gemini {}", resolved.display()))?;
    let output = std::process::Command::new(&canonical)
        .arg("--version")
        .output()
        .context("run packaged Gemini --version")?;
    let version_output = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    log.append(format!(
        "gemini_resolved={}\ngemini_canonical={}\nexpected_store_path={VERIFIED_GEMINI_BINARY:?}\n\
         gemini_version_status={}\ngemini_version_output={version_output:?}",
        resolved.display(),
        canonical.display(),
        output.status
    ))?;
    anyhow::ensure!(
        canonical == Path::new(VERIFIED_GEMINI_BINARY)
            && canonical.is_file()
            && output.status.success()
            && version_output.trim() == VERIFIED_GEMINI_VERSION,
        "Gemini on PATH was not the exact Nix-managed {VERIFIED_GEMINI_VERSION} package; {}",
        log.failure_hint()
    );
    Ok(canonical)
}

fn gemini_value_text(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Object(_) => value
            .get("text")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string(),
        serde_json::Value::Array(parts) => {
            parts.iter().map(gemini_value_text).collect::<Vec<_>>().join("")
        }
        _ => String::new(),
    }
}

fn read_current_gemini_session_states(workspace: &Path) -> Result<Vec<GeminiSessionState>> {
    let canonical_workspace = dunce::canonicalize(workspace)?;
    let gemini_dir = canonical_workspace.join(".gemini");
    let registry_path = gemini_dir.join("projects.json");
    let registry_metadata = std::fs::symlink_metadata(&registry_path).with_context(|| {
        format!(
            "inspect Gemini project registry {}",
            registry_path.display()
        )
    })?;
    anyhow::ensure!(
        registry_metadata.is_file() && !registry_metadata.file_type().is_symlink(),
        "Gemini project registry was not a real file: {}",
        registry_path.display()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        anyhow::ensure!(
            registry_metadata.nlink() == 1,
            "Gemini project registry was hard-linked: {}",
            registry_path.display()
        );
    }
    let registry: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&registry_path)?)?;
    let projects = registry
        .get("projects")
        .and_then(serde_json::Value::as_object)
        .context("Gemini project registry omitted projects object")?;
    let workspace_key = canonical_workspace
        .to_str()
        .context("canonical Gemini workspace was not UTF-8")?;
    let project_slug = projects
        .get(workspace_key)
        .and_then(serde_json::Value::as_str)
        .context("Gemini registry omitted the canonical workspace")?
        .to_string();
    anyhow::ensure!(
        projects.len() == 1
            && !project_slug.is_empty()
            && project_slug
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'),
        "Gemini registry did not own exactly one valid canonical project: {registry:#?}"
    );

    let project_dir = gemini_dir.join("tmp").join(&project_slug);
    let project_metadata = std::fs::symlink_metadata(&project_dir)?;
    anyhow::ensure!(
        project_metadata.is_dir()
            && !project_metadata.file_type().is_symlink()
            && dunce::canonicalize(&project_dir)? == project_dir,
        "Gemini project directory was not an owned real directory: {}",
        project_dir.display()
    );
    let marker_path = project_dir.join(".project_root");
    let marker_metadata = std::fs::symlink_metadata(&marker_path)?;
    anyhow::ensure!(
        marker_metadata.is_file() && !marker_metadata.file_type().is_symlink(),
        "Gemini project marker was not a real file: {}",
        marker_path.display()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        anyhow::ensure!(
            marker_metadata.nlink() == 1,
            "Gemini project marker was hard-linked: {}",
            marker_path.display()
        );
    }
    let project_marker = std::fs::read_to_string(&marker_path)?;
    anyhow::ensure!(
        project_marker.trim() == workspace_key,
        "Gemini project marker did not own the canonical workspace"
    );

    let chats = project_dir.join("chats");
    let chats_metadata = std::fs::symlink_metadata(&chats)?;
    anyhow::ensure!(
        chats_metadata.is_dir()
            && !chats_metadata.file_type().is_symlink()
            && dunce::canonicalize(&chats)? == chats,
        "Gemini chats directory was not an owned real directory: {}",
        chats.display()
    );
    let mut paths = Vec::new();
    for entry in std::fs::read_dir(&chats)? {
        let entry = entry?;
        let path = entry.path();
        let file_name = entry.file_name();
        let file_name = file_name.to_string_lossy();
        if file_name.starts_with("session-") && file_name.ends_with(".jsonl") {
            anyhow::ensure!(
                entry.file_type()?.is_file(),
                "Gemini session candidate was not a real file: {}",
                path.display()
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                anyhow::ensure!(
                    entry.metadata()?.nlink() == 1,
                    "Gemini session candidate was hard-linked: {}",
                    path.display()
                );
            }
            paths.push(path);
        }
    }
    paths.sort();

    paths
        .into_iter()
        .map(|path| {
            let contents = std::fs::read_to_string(&path)?;
            anyhow::ensure!(
                contents.ends_with('\n'),
                "Gemini transcript had an incomplete trailing record: {}",
                path.display()
            );
            let mut lines = contents.lines();
            let metadata: serde_json::Value =
                serde_json::from_str(lines.next().context("Gemini transcript omitted metadata")?)?;
            let mut semantic_messages = Vec::new();
            let mut metadata_updates = Vec::new();
            for (line_index, line) in lines.enumerate() {
                let record: serde_json::Value = serde_json::from_str(line).with_context(|| {
                    format!(
                        "parse Gemini transcript {}:{}",
                        path.display(),
                        line_index + 2
                    )
                })?;
                if let Some(update) = record.get("$set") {
                    metadata_updates.push(update.clone());
                    continue;
                }
                match record.get("type").and_then(serde_json::Value::as_str) {
                    Some(kind @ ("user" | "gemini")) => {
                        let text = record.get("content").map(gemini_value_text).unwrap_or_default();
                        if !text.is_empty() {
                            semantic_messages.push((kind.to_string(), text));
                        }
                    }
                    Some("info" | "warning" | "error") => {}
                    other => anyhow::bail!(
                        "unexpected Gemini transcript record type {other:?} in {}",
                        path.display()
                    ),
                }
            }
            Ok(GeminiSessionState {
                path,
                project_slug: project_slug.clone(),
                project_marker: project_marker.trim().to_string(),
                metadata,
                semantic_messages,
                metadata_updates,
                contents,
            })
        })
        .collect()
}

fn assert_current_gemini_session(
    states: &[GeminiSessionState],
    workspace: &Path,
    log: &PersistentTestLog,
) -> Result<()> {
    log.append(format!(
        "gemini_workspace={}\ngemini_session_states={states:#?}",
        workspace.display()
    ))?;
    anyhow::ensure!(
        states.len() == 1,
        "packaged Gemini did not create exactly one owned main transcript; {}",
        log.failure_hint()
    );
    let state = &states[0];
    let canonical_workspace = dunce::canonicalize(workspace)?;
    let workspace_text = canonical_workspace
        .to_str()
        .context("canonical Gemini workspace was not UTF-8")?;
    let expected_hash = format!("{:x}", Sha256::digest(workspace_text.as_bytes()));
    let session_id = state
        .metadata
        .get("sessionId")
        .and_then(serde_json::Value::as_str)
        .context("Gemini transcript metadata omitted sessionId")?;
    let session_uuid = Uuid::parse_str(session_id)?;
    let file_name = state
        .path
        .file_name()
        .and_then(|name| name.to_str())
        .context("Gemini transcript filename was not UTF-8")?;
    anyhow::ensure!(
        state.path.starts_with(canonical_workspace.join(".gemini/tmp"))
            && !state.project_slug.is_empty()
            && state.project_marker == workspace_text
            && state.metadata["projectHash"] == expected_hash
            && state.metadata["kind"] == "main"
            && file_name.starts_with("session-")
            && file_name.ends_with(&format!("-{}.jsonl", &session_uuid.to_string()[..8]))
            && state.semantic_messages
                == vec![
                    ("user".to_string(), "What is 2+2?".to_string()),
                    ("gemini".to_string(), "The answer is 4.".to_string()),
                ]
            && state.contents.ends_with('\n')
            && !state.metadata_updates.is_empty()
            && state.metadata_updates.iter().all(|update| update
                .get("lastUpdated")
                .and_then(serde_json::Value::as_str)
                .is_some()),
        "unexpected Gemini registry, marker, session identity, or semantic turn; {}",
        log.failure_hint()
    );
    Ok(())
}

fn assert_gemini_normalized_provider_request(
    contents: &str,
    log: &PersistentTestLog,
) -> Result<()> {
    let requests = contents
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(serde_json::from_str::<serde_json::Value>)
        .collect::<serde_json::Result<Vec<_>>>()?
        .into_iter()
        .filter(|record| record["type"] == "request")
        .collect::<Vec<_>>();
    let request_ids = requests
        .iter()
        .filter_map(|request| request["request_id"].as_str())
        .collect::<std::collections::BTreeSet<_>>();
    let canonical_requests = requests
        .iter()
        .cloned()
        .map(|mut request| {
            request
                .as_object_mut()
                .context("Gemini request record was not an object")?
                .remove("timestamp")
                .context("Gemini request record omitted capture timestamp")?;
            Ok(request)
        })
        .collect::<Result<Vec<_>>>()?;
    log.append(format!(
        "parsed_gemini_proxy_requests={requests:#?}\nrequest_ids={request_ids:#?}\n\
         canonical_gemini_requests={canonical_requests:#?}"
    ))?;
    anyhow::ensure!(
        requests.len() == 2
            && request_ids.len() == 1
            && canonical_requests[0] == canonical_requests[1]
            && requests.iter().all(|request| {
                let body = &request["body"];
                request["agent"] == "gemini-cli"
                    && request["version"] == VERIFIED_GEMINI_VERSION
                    && request["wire"] == "chat"
                    && request["method"] == "POST"
                    && request["path"] == "/v1/chat/completions"
                    && request["client_format"] == "OpenAI"
                    && request["scenario"] == "unknown"
                    && request["api_key"] == "test-session"
                    && body["model"] == GEMINI_NATIVE_SMOKE_MODEL
                    && body.as_object().is_some_and(|body| {
                        let keys = body
                            .keys()
                            .map(String::as_str)
                            .collect::<std::collections::BTreeSet<_>>();
                        keys == std::collections::BTreeSet::from(["messages", "model", "tools"])
                    })
                    && body["messages"].as_array().is_some_and(|messages| {
                        messages.len() == 3
                            && messages[0]["role"] == "system"
                            && messages[1]["role"] == "user"
                            && messages[2]
                                == serde_json::json!({
                                    "role": "user",
                                    "content": "What is 2+2?"
                                })
                    })
                    && body["tools"].as_array().is_some_and(|tools| {
                        !tools.is_empty()
                            && tools.iter().all(|tool| {
                                tool["type"] == "function"
                                    && tool["function"]["name"]
                                        .as_str()
                                        .is_some_and(|name| !name.is_empty())
                            })
                    })
                    && request["tools"] == body["tools"]
            }),
        "packaged Gemini did not produce exactly one duplicated normalized playback request with the exact local contract; {}",
        log.failure_hint()
    );
    Ok(())
}

fn assert_gemini_native_provider_route(contents: &str, log: &PersistentTestLog) -> Result<()> {
    let native_generate_content_requests = contents
        .lines()
        .filter(|line| line.contains("Received Gemini GenerateContent request"))
        .count();
    log.append(format!(
        "gemini_proxy_process_log={contents:?}\n\
         native_generate_content_requests={native_generate_content_requests}"
    ))?;
    anyhow::ensure!(
        native_generate_content_requests == 1,
        "packaged Gemini did not reach exactly one native GenerateContent handler; {}",
        log.failure_hint()
    );
    Ok(())
}

fn collect_codex_rollout_paths(directory: &Path, paths: &mut Vec<PathBuf>) -> Result<()> {
    if !directory.is_dir() {
        return Ok(());
    }

    for entry in std::fs::read_dir(directory)
        .with_context(|| format!("read Codex session directory {}", directory.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            collect_codex_rollout_paths(&path, paths)?;
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        let file_name = entry.file_name();
        let file_name = file_name.to_string_lossy();
        if file_name.starts_with("rollout-") && file_name.ends_with(".jsonl") {
            paths.push(path);
        }
    }
    Ok(())
}

fn read_codex_rollout_states(session_root: &Path) -> Result<Vec<CodexRolloutState>> {
    let mut paths = Vec::new();
    collect_codex_rollout_paths(session_root, &mut paths)?;
    paths.sort();

    paths
        .into_iter()
        .map(|path| {
            let contents = std::fs::read_to_string(&path)
                .with_context(|| format!("read Codex rollout {}", path.display()))?;
            anyhow::ensure!(
                contents.ends_with('\n'),
                "Codex rollout has an incomplete trailing record: {}",
                path.display()
            );
            let mut session_meta = None;
            let mut response_messages = Vec::new();
            for (line_index, line) in contents.lines().enumerate() {
                if line.trim().is_empty() {
                    continue;
                }
                let record: serde_json::Value = serde_json::from_str(line).with_context(|| {
                    format!("parse Codex rollout {}:{}", path.display(), line_index + 1)
                })?;
                match record.get("type").and_then(serde_json::Value::as_str) {
                    Some("session_meta") => {
                        anyhow::ensure!(
                            session_meta.is_none(),
                            "duplicate session_meta in {}",
                            path.display()
                        );
                        session_meta = record.get("payload").cloned();
                    }
                    Some("response_item")
                        if record
                            .get("payload")
                            .and_then(|payload| payload.get("type"))
                            .and_then(serde_json::Value::as_str)
                            == Some("message") =>
                    {
                        let payload = &record["payload"];
                        let role = payload
                            .get("role")
                            .and_then(serde_json::Value::as_str)
                            .context("Codex response-item message omitted role")?;
                        let text = payload
                            .get("content")
                            .and_then(serde_json::Value::as_array)
                            .context("Codex response-item message omitted content array")?
                            .iter()
                            .filter_map(|item| item.get("text"))
                            .filter_map(serde_json::Value::as_str)
                            .collect::<Vec<_>>()
                            .join("\n");
                        if !text.is_empty() {
                            response_messages.push((role.to_string(), text));
                        }
                    }
                    _ => {}
                }
            }

            Ok(CodexRolloutState {
                path: path.clone(),
                session_meta: session_meta.with_context(|| {
                    format!("Codex rollout omitted session_meta: {}", path.display())
                })?,
                response_messages,
                contents,
            })
        })
        .collect()
}

fn is_codex_terminal_environment_context(content: &str) -> bool {
    const OPEN: &str = "<environment_context>";
    const CLOSE: &str = "</environment_context>";

    let content = content.trim_start();
    let starts_with_marker = content
        .get(..OPEN.len())
        .is_some_and(|candidate| candidate.eq_ignore_ascii_case(OPEN));
    let content = content.trim_end();
    let ends_with_marker = content
        .get(content.len().saturating_sub(CLOSE.len())..)
        .is_some_and(|candidate| candidate.eq_ignore_ascii_case(CLOSE));
    starts_with_marker && ends_with_marker
}

fn codex_semantic_messages(state: &CodexRolloutState) -> Vec<(&str, &str)> {
    state
        .response_messages
        .iter()
        .filter_map(|(role, content)| match role.as_str() {
            "user" if is_codex_terminal_environment_context(content) => None,
            "user" | "assistant" => Some((role.as_str(), content.as_str())),
            _ => None,
        })
        .collect()
}

fn assert_codex_responses_request(contents: &str, log: &PersistentTestLog) -> Result<()> {
    assert_codex_version_matches_flake_pin(log)?;
    let requests = contents
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(serde_json::from_str::<serde_json::Value>)
        .collect::<serde_json::Result<Vec<_>>>()?
        .into_iter()
        .filter(|record| record["type"] == "request")
        .collect::<Vec<_>>();
    let request_ids = requests
        .iter()
        .filter_map(|request| request["request_id"].as_str())
        .collect::<std::collections::BTreeSet<_>>();
    log.append(format!(
        "parsed_codex_proxy_requests={requests:#?}\nrequest_ids={request_ids:#?}"
    ))?;

    // The scenario proxy currently records the same generating request at its
    // observation and playback boundaries. Both rows must be byte-equivalent
    // after removing their independent capture timestamps, and must carry one
    // shared proxy request ID. This proves one logical request without silently
    // accepting arbitrary duplicate or retry traffic.
    let canonical_requests = requests
        .iter()
        .cloned()
        .map(|mut request| {
            request
                .as_object_mut()
                .context("Codex proxy request record was not an object")?
                .remove("timestamp")
                .context("Codex proxy request record omitted capture timestamp")?;
            Ok(request)
        })
        .collect::<Result<Vec<_>>>()?;
    let duplicates_are_one_logical_request =
        canonical_requests.windows(2).all(|pair| pair[0] == pair[1]);
    anyhow::ensure!(
        requests.len() == 2
            && request_ids.len() == 1
            && duplicates_are_one_logical_request
            && requests.iter().all(|request| {
                request["request_id"].as_str().is_some()
                    && request["method"] == "POST"
                    && request["path"] == "/v1/responses"
                    && request["client_format"] == "OpenAIResponses"
                    && request["agent"] == "codex"
                    && request["version"] == VERIFIED_CODEX_VERSION
                    && request["wire"] == "chat"
                    && request["api_key"] == "test-session"
                    && request["body"]["model"] == CODEX_NATIVE_SMOKE_MODEL
                    && request["body"]["stream"] == true
                    && request["body"]["input"].as_array().is_some_and(|items| {
                        items.iter().any(|item| {
                            item["role"] == "user"
                                && item["content"].as_array().is_some_and(|content| {
                                    content.iter().any(|part| {
                                        part["type"] == "input_text"
                                            && part["text"] == "What is 2+2?"
                                    })
                                })
                        })
                    })
            }),
        "packaged Codex did not send exactly one logical current Responses request to the mock \
         proxy as the expected identical observation/playback trace pair; {}",
        log.failure_hint()
    );
    Ok(())
}

fn assert_codex_version_matches_flake_pin(log: &PersistentTestLog) -> Result<()> {
    let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .context("resolve workspace root from native-TUI test package")?
        .to_path_buf();
    let versions_path = workspace_root.join("nix/agent-versions.nix");
    let versions = std::fs::read_to_string(&versions_path)
        .with_context(|| format!("read Codex flake pin {}", versions_path.display()))?;
    let pins = versions
        .lines()
        .filter_map(|line| {
            let (name, value) = line.trim().split_once('=')?;
            (name.trim() == "codex-default")
                .then(|| value.trim().trim_end_matches(';').trim().trim_matches('"').to_string())
        })
        .collect::<Vec<_>>();
    log.append(format!(
        "codex_version_pin_path={}\ncodex_version_pins={pins:?}\nverified_version={VERIFIED_CODEX_VERSION}",
        versions_path.display()
    ))?;
    anyhow::ensure!(
        pins == [VERIFIED_CODEX_VERSION],
        "live Codex assertion version drifted from the unique flake pin: {pins:?}; {}",
        log.failure_hint()
    );
    Ok(())
}

fn assert_current_codex_rollout(
    states: &[CodexRolloutState],
    workspace: &Path,
    log: &PersistentTestLog,
) -> Result<()> {
    log.append(format!(
        "rollout_workspace={}\nrollout_states={states:#?}",
        workspace.display()
    ))?;
    anyhow::ensure!(
        states.len() == 1,
        "packaged Codex did not create exactly one isolated rollout; {}",
        log.failure_hint()
    );
    let state = &states[0];
    let session_root = workspace.join(".codex/sessions");
    anyhow::ensure!(
        state.path.starts_with(&session_root),
        "Codex rollout escaped isolated CODEX_HOME: {}; {}",
        state.path.display(),
        log.failure_hint()
    );
    let relative = state.path.strip_prefix(&session_root).with_context(|| {
        format!(
            "strip isolated Codex session root from {}; {}",
            state.path.display(),
            log.failure_hint()
        )
    })?;
    let components = relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    anyhow::ensure!(
        components.len() == 4
            && components[0].len() == 4
            && components[1].len() == 2
            && components[2].len() == 2
            && components[3].starts_with("rollout-")
            && components[3].ends_with(".jsonl"),
        "Codex rollout did not use current sessions/YYYY/MM/DD/rollout-*.jsonl layout: {}; {}",
        state.path.display(),
        log.failure_hint()
    );
    let canonical_workspace = workspace.canonicalize().unwrap_or_else(|_| workspace.to_path_buf());
    anyhow::ensure!(
        state.session_meta["cwd"] == canonical_workspace.to_string_lossy().as_ref()
            && state.session_meta["originator"] == "codex-tui"
            && state.session_meta["cli_version"] == VERIFIED_CODEX_VERSION
            && state.session_meta["model_provider"] == "agent_harbor",
        "unexpected packaged Codex {VERIFIED_CODEX_VERSION} session metadata; {}",
        log.failure_hint()
    );
    anyhow::ensure!(
        state.response_messages.iter().any(|(role, _)| role == "developer")
            && state
                .response_messages
                .iter()
                .any(|(role, content)| role == "user"
                    && is_codex_terminal_environment_context(content)),
        "Codex rollout no longer contains the current synthesized context records; {}",
        log.failure_hint()
    );
    let semantic_messages = codex_semantic_messages(state);
    anyhow::ensure!(
        semantic_messages == vec![("user", "What is 2+2?"), ("assistant", "The answer is 4."),],
        "Codex rollout did not contain the exact ordered semantic turn; {}",
        log.failure_hint()
    );
    Ok(())
}

fn read_goose_database_state(database: &std::path::Path) -> Result<Option<GooseDatabaseState>> {
    if !database.is_file() {
        return Ok(None);
    }

    let connection = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("open Goose database {}", database.display()))?;
    let mut session_statement = connection
        .prepare("SELECT id FROM sessions ORDER BY created_at, id")
        .context("prepare Goose session query")?;
    let session_ids = session_statement
        .query_map([], |row| row.get::<_, String>(0))
        .context("query Goose sessions")?
        .collect::<rusqlite::Result<Vec<_>>>()
        .context("read Goose session rows")?;
    drop(session_statement);

    let mut message_statement = connection
        .prepare(
            "SELECT session_id, role, content_json FROM messages \
             ORDER BY created_timestamp, id",
        )
        .context("prepare Goose message query")?;
    let stored_messages = message_statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .context("query Goose messages")?
        .collect::<rusqlite::Result<Vec<_>>>()
        .context("read Goose message rows")?;
    let messages = stored_messages
        .into_iter()
        .map(|(session_id, role, content_json)| {
            let content = serde_json::from_str(&content_json)
                .with_context(|| format!("parse Goose {role} message content_json"))?;
            Ok((session_id, role, content))
        })
        .collect::<Result<Vec<_>>>()?;

    Ok(Some(GooseDatabaseState {
        session_ids,
        messages,
    }))
}

fn read_copilot_session_states(session_root: &std::path::Path) -> Result<Vec<CopilotSessionState>> {
    if !session_root.is_dir() {
        return Ok(Vec::new());
    }

    let mut states = Vec::new();
    for entry in std::fs::read_dir(session_root)
        .with_context(|| format!("read Copilot session root {}", session_root.display()))?
    {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let session_directory = entry.path();
        let events_path = session_directory.join("events.jsonl");
        if !events_path.is_file() {
            continue;
        }
        let session_id = session_directory
            .file_name()
            .and_then(|name| name.to_str())
            .context("Copilot session directory has no UTF-8 name")?;
        Uuid::parse_str(session_id)
            .with_context(|| format!("invalid Copilot session UUID directory {session_id:?}"))?;

        let contents = std::fs::read_to_string(&events_path)
            .with_context(|| format!("read Copilot event log {}", events_path.display()))?;
        anyhow::ensure!(
            contents.ends_with('\n'),
            "Copilot event log has an incomplete trailing record: {}",
            events_path.display()
        );
        let mut session_start = None;
        let mut messages = Vec::new();
        let mut event_count = 0;
        for (line_index, line) in contents.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            event_count += 1;
            let event: serde_json::Value = serde_json::from_str(line).with_context(|| {
                format!(
                    "parse Copilot event {}:{}",
                    events_path.display(),
                    line_index + 1
                )
            })?;
            let event_type = event.get("type").and_then(serde_json::Value::as_str);
            match event_type {
                Some("session.start") => {
                    anyhow::ensure!(
                        session_start.is_none(),
                        "duplicate session.start in {}",
                        events_path.display()
                    );
                    session_start = event.get("data").cloned();
                }
                Some(event_type @ ("user.message" | "assistant.message")) => {
                    let content = event
                        .get("data")
                        .and_then(|data| data.get("content"))
                        .and_then(serde_json::Value::as_str)
                        .with_context(|| {
                            format!(
                                "missing semantic content in {}:{}",
                                events_path.display(),
                                line_index + 1
                            )
                        })?;
                    if !content.is_empty() {
                        messages.push((event_type.to_string(), content.to_string()));
                    }
                }
                _ => {}
            }
        }
        states.push(CopilotSessionState {
            events_path,
            event_count,
            session_start: session_start.with_context(|| {
                format!(
                    "missing session.start in {}",
                    session_directory.join("events.jsonl").display()
                )
            })?,
            messages,
        });
    }
    states.sort_by(|left, right| left.events_path.cmp(&right.events_path));
    Ok(states)
}

impl PersistentTestLog {
    fn new(test_name: &str) -> Result<Self> {
        let directory =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/native-tui-live");
        std::fs::create_dir_all(&directory)
            .with_context(|| format!("create test log directory {}", directory.display()))?;
        let path = directory.join(format!(
            "{test_name}-{}-{}.log",
            std::process::id(),
            Uuid::new_v4()
        ));
        std::fs::write(&path, format!("test={test_name}\n"))
            .with_context(|| format!("initialize test log {}", path.display()))?;
        Ok(Self { path })
    }

    fn append(&self, content: impl AsRef<str>) -> Result<()> {
        let mut file = OpenOptions::new()
            .append(true)
            .open(&self.path)
            .with_context(|| format!("open test log {}", self.path.display()))?;
        writeln!(file, "{}", content.as_ref())
            .with_context(|| format!("append test log {}", self.path.display()))
    }

    fn failure_hint(&self) -> String {
        let size = std::fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
        format!("log={} ({size} bytes)", self.path.display())
    }
}

impl Drop for PersistentTestLog {
    #[allow(clippy::disallowed_methods)] // Test output reports the full-log path and size.
    fn drop(&mut self) {
        println!("test log: {}", self.failure_hint());
    }
}

/// Initialize logging for tests
fn init_logging() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("debug")),
        )
        .with_test_writer()
        .try_init();
}

/// Get the path to test scenarios
fn scenarios_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tests")
        .join("scenarios")
}

/// Test: NativeTuiHarness can be created with a scenario file
///
/// This test verifies basic harness construction without attempting
/// to actually launch agents (which requires agent binaries).
#[tokio::test]
async fn test_native_tui_harness_creation() -> Result<()> {
    init_logging();
    info!("Test: test_native_tui_harness_creation");

    let temp_dir = TempDir::new()?;
    let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

    assert!(
        scenario_path.exists(),
        "Test scenario file not found: {}",
        scenario_path.display()
    );

    let harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::OpenCode)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(10))
        .idle_timeout(Duration::from_secs(2))
        .build()
        .await?;

    info!("Harness created successfully");

    // Verify harness was created with correct configuration
    assert!(harness.last_stop_reason().is_none());

    info!("Test completed successfully");
    Ok(())
}

/// Test: NativeTuiHarness cleanup() succeeds
///
/// This test verifies that cleanup can be called multiple times without error.
#[tokio::test]
async fn test_native_tui_harness_cleanup() -> Result<()> {
    init_logging();
    info!("Test: test_native_tui_harness_cleanup");

    let temp_dir = TempDir::new()?;
    let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

    assert!(
        scenario_path.exists(),
        "Test scenario file not found: {}",
        scenario_path.display()
    );

    let mut harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::OpenCode)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(10))
        .build()
        .await?;

    // Cleanup should succeed even if nothing was launched
    harness.cleanup().await?;

    // Cleanup should be idempotent
    harness.cleanup().await?;

    info!("Test completed successfully");
    Ok(())
}

/// Test: NativeTuiHarness last_stop_reason() tracking
///
/// This test verifies that last_stop_reason() correctly tracks state.
#[tokio::test]
async fn test_native_tui_harness_stop_reason_tracking() -> Result<()> {
    init_logging();
    info!("Test: test_native_tui_harness_stop_reason_tracking");

    let temp_dir = TempDir::new()?;
    let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

    assert!(
        scenario_path.exists(),
        "Test scenario file not found: {}",
        scenario_path.display()
    );

    let harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::OpenCode)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(10))
        .build()
        .await?;

    // Before any operations, stop reason should be None
    assert!(harness.last_stop_reason().is_none());

    info!("Test completed successfully");
    Ok(())
}

/// Test: NativeTuiHarness rejects MockAgent
///
/// MockAgent does not have a native TUI mode, so the harness should reject it.
#[tokio::test]
async fn test_native_tui_harness_rejects_mock_agent() -> Result<()> {
    init_logging();
    info!("Test: test_native_tui_harness_rejects_mock_agent");

    let temp_dir = TempDir::new()?;
    let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

    assert!(
        scenario_path.exists(),
        "Test scenario file not found: {}",
        scenario_path.display()
    );

    let result = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::MockAgent)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(10))
        .build()
        .await;

    assert!(
        result.is_err(),
        "MockAgent should not support native TUI mode"
    );

    let err_msg = match result {
        Ok(_) => unreachable!("result was asserted to be Err"),
        Err(error) => error.to_string(),
    };
    assert!(
        err_msg.contains("MockAgent") || err_msg.contains("native TUI"),
        "Error should mention MockAgent: {}",
        err_msg
    );

    info!("Test completed successfully");
    Ok(())
}

/// Test: NativeTuiHarnessBuilder configuration
///
/// This test verifies that the builder correctly sets all configuration options.
#[tokio::test]
async fn test_native_tui_harness_builder_configuration() -> Result<()> {
    init_logging();
    info!("Test: test_native_tui_harness_builder_configuration");

    let temp_dir = TempDir::new()?;
    let scenario_path = scenarios_dir().join("e2e").join("simple_text.yaml");

    assert!(
        scenario_path.exists(),
        "Test scenario file not found: {}",
        scenario_path.display()
    );

    // Test with all builder options
    let harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::Codex)
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(120))
        .idle_timeout(Duration::from_secs(10))
        .proxy_port(19999)
        .build()
        .await?;

    // Verify harness was created (harness is immutable for this check)
    assert!(harness.last_stop_reason().is_none());

    info!("Test completed successfully");
    Ok(())
}

/// Drive the exact installed Nix Gemini package through two independent direct
/// PTYs. Each fresh launch must preserve the punctuation-bearing prompt,
/// perform one local GenerateContent turn, own one canonical session, and
/// project the exact assistant response through the production watcher.
#[tokio::test(flavor = "multi_thread")]
async fn live_gemini_direct_pty_projects_owned_session_twice() -> Result<()> {
    let log = PersistentTestLog::new("live-gemini-direct-pty-owned-session-twice")?;
    let packaged_gemini = current_packaged_gemini(&log)?;
    let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");
    anyhow::ensure!(
        scenario_path.is_file(),
        "live Gemini scenario is missing; {}",
        log.failure_hint()
    );

    for attempt in 1..=2 {
        let temp = TempDir::new().context("create isolated direct-PTY Gemini workspace")?;
        log.append(format!(
            "attempt={attempt}\nworkspace={}\nscenario={}\npackaged_gemini={}",
            temp.path().display(),
            scenario_path.display(),
            packaged_gemini.display()
        ))?;
        let mut harness = NativeTuiHarnessBuilder::new(scenario_path.clone())
            .agent_type(AgentType::Gemini)
            .working_dir(temp.path().to_path_buf())
            .timeout(Duration::from_secs(60))
            .idle_timeout(Duration::from_secs(8))
            .capture_terminal_output(true)
            .agent_launch_override(ResolvedAgentLaunch::native(packaged_gemini.clone()))
            .build()
            .await
            .with_context(|| {
                format!(
                    "build direct-PTY Gemini harness attempt {attempt}; {}",
                    log.failure_hint()
                )
            })?;
        anyhow::ensure!(
            !harness.is_using_recorder(),
            "Gemini direct regression unexpectedly selected recorder mode; {}",
            log.failure_hint()
        );

        let drive_result =
            tokio::time::timeout(Duration::from_secs(90), harness.send_prompt("What is 2+2?"))
                .await;
        let cleanup_result = harness.cleanup().await;
        let terminal_output = harness.get_captured_output();
        let session_states = read_current_gemini_session_states(temp.path());
        let request_log_path = temp.path().join("llm-api-proxy-requests.jsonl");
        let request_log = std::fs::read_to_string(&request_log_path);
        let proxy_process_log_path = temp.path().join("llm-api-proxy-process.log");
        let proxy_process_log = std::fs::read_to_string(&proxy_process_log_path);
        log.append(format!(
            "attempt={attempt}\ndrive_result={drive_result:#?}\n\
             cleanup_result={cleanup_result:#?}\nterminal_output={terminal_output:#?}\n\
             session_states={session_states:#?}\nrequest_log_path={}\nrequest_log={request_log:#?}\n\
             proxy_process_log_path={}\nproxy_process_log={proxy_process_log:#?}",
            request_log_path.display(),
            proxy_process_log_path.display()
        ))?;

        let events = drive_result
            .with_context(|| {
                format!(
                    "direct-PTY Gemini attempt {attempt} exceeded 90s; {}",
                    log.failure_hint()
                )
            })?
            .with_context(|| {
                format!(
                    "direct-PTY Gemini attempt {attempt} failed; {}",
                    log.failure_hint()
                )
            })?;
        cleanup_result.with_context(|| {
            format!(
                "clean up direct-PTY Gemini attempt {attempt}; {}",
                log.failure_hint()
            )
        })?;
        let session_states = session_states.with_context(|| {
            format!(
                "inspect direct-PTY Gemini session attempt {attempt}; {}",
                log.failure_hint()
            )
        })?;
        let request_log = request_log.with_context(|| {
            format!(
                "read direct-PTY Gemini request attempt {attempt}; {}",
                log.failure_hint()
            )
        })?;
        let proxy_process_log = proxy_process_log.with_context(|| {
            format!(
                "read direct-PTY Gemini proxy process log attempt {attempt}; {}",
                log.failure_hint()
            )
        })?;
        assert_gemini_normalized_provider_request(&request_log, &log)?;
        assert_gemini_native_provider_route(&proxy_process_log, &log)?;
        assert_current_gemini_session(&session_states, temp.path(), &log)?;
        anyhow::ensure!(
            matches!(
                events.as_slice(),
                [TestEvent::Text { content, .. }] if content == "The answer is 4."
            ) && terminal_output.iter().any(|line| line.contains("What is 2+2?"))
                && terminal_output.iter().any(|line| line.contains("The answer is 4.")),
            "direct-PTY Gemini attempt {attempt} did not preserve/project the exact turn; {}",
            log.failure_hint()
        );
        log.append(format!("attempt={attempt}\nevents={events:#?}\nresult=ok"))?;
    }
    Ok(())
}

/// Run the same installed Gemini package behind `ah agent record`. The recorder
/// must launch the identical argv/environment contract, retain the terminal
/// stream, ingest the owned native session, and encode the exact ordered
/// UserInput/Thought semantic pair in the AHR.
#[tokio::test(flavor = "multi_thread")]
async fn live_gemini_owned_session_is_captured_in_ahr() -> Result<()> {
    let log = PersistentTestLog::new("live-gemini-owned-session-captured-in-ahr")?;
    let packaged_gemini = current_packaged_gemini(&log)?;
    let temp = TempDir::new().context("create isolated recorder-backed Gemini workspace")?;
    let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");
    let ahr_path = temp.path().join("gemini-live.ahr");
    log.append(format!(
        "workspace={}\nscenario={}\npackaged_gemini={}\nahr={}",
        temp.path().display(),
        scenario_path.display(),
        packaged_gemini.display(),
        ahr_path.display()
    ))?;
    anyhow::ensure!(
        scenario_path.is_file(),
        "live Gemini scenario is missing; {}",
        log.failure_hint()
    );

    let mut harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::Gemini)
        .working_dir(temp.path().to_path_buf())
        .timeout(Duration::from_secs(60))
        .idle_timeout(Duration::from_secs(8))
        .use_recorder(true)
        .ahr_output_file(&ahr_path)
        .agent_launch_override(ResolvedAgentLaunch::native(packaged_gemini))
        .build()
        .await
        .with_context(|| {
            format!(
                "build recorder-backed Gemini harness; {}",
                log.failure_hint()
            )
        })?;
    anyhow::ensure!(
        harness.is_using_recorder(),
        "Gemini recorder regression did not select recorder mode; {}",
        log.failure_hint()
    );
    let drive_result =
        tokio::time::timeout(Duration::from_secs(90), harness.send_prompt("What is 2+2?")).await;
    let cleanup_result = harness.cleanup().await;
    let session_states = read_current_gemini_session_states(temp.path());
    let request_log_path = temp.path().join("llm-api-proxy-requests.jsonl");
    let request_log = std::fs::read_to_string(&request_log_path);
    let proxy_process_log_path = temp.path().join("llm-api-proxy-process.log");
    let proxy_process_log = std::fs::read_to_string(&proxy_process_log_path);
    let ahr_result = ah_recorder::AhrReader::new(&ahr_path)
        .with_context(|| format!("open live Gemini AHR; {}", log.failure_hint()))
        .and_then(|mut reader| {
            reader
                .read_all_events()
                .with_context(|| format!("read live Gemini AHR; {}", log.failure_hint()))
        });
    log.append(format!(
        "drive_result={drive_result:#?}\ncleanup_result={cleanup_result:#?}\n\
         session_states={session_states:#?}\nrequest_log_path={}\nrequest_log={request_log:#?}\n\
         proxy_process_log_path={}\nproxy_process_log={proxy_process_log:#?}\n\
         ahr_result={ahr_result:#?}",
        request_log_path.display(),
        proxy_process_log_path.display()
    ))?;

    let events = drive_result
        .with_context(|| {
            format!(
                "recorder-backed Gemini drive exceeded 90s; {}",
                log.failure_hint()
            )
        })?
        .with_context(|| {
            format!(
                "recorder-backed Gemini drive failed; {}",
                log.failure_hint()
            )
        })?;
    cleanup_result
        .with_context(|| format!("clean up recorder-backed Gemini; {}", log.failure_hint()))?;
    let session_states = session_states.with_context(|| {
        format!(
            "inspect recorder-backed Gemini session; {}",
            log.failure_hint()
        )
    })?;
    let request_log = request_log.with_context(|| {
        format!(
            "read recorder-backed Gemini request; {}",
            log.failure_hint()
        )
    })?;
    let proxy_process_log = proxy_process_log.with_context(|| {
        format!(
            "read recorder-backed Gemini proxy process log; {}",
            log.failure_hint()
        )
    })?;
    let ahr_events = ahr_result?;
    assert_gemini_normalized_provider_request(&request_log, &log)?;
    assert_gemini_native_provider_route(&proxy_process_log, &log)?;
    assert_current_gemini_session(&session_states, temp.path(), &log)?;
    anyhow::ensure!(
        matches!(
            events.as_slice(),
            [TestEvent::Text { content, .. }] if content == "The answer is 4."
        ),
        "recorder-backed Gemini projected incorrect events; {}",
        log.failure_hint()
    );

    let mut recorded_session_events = Vec::new();
    let mut terminal_data = Vec::new();
    for event in &ahr_events {
        match event {
            ah_recorder::AhrEvent::AgentEvent { payload, .. } => {
                recorded_session_events.push(
                    serde_json::from_slice::<SessionEvent>(payload).with_context(|| {
                        format!("parse live Gemini AHR agent event; {}", log.failure_hint())
                    })?,
                );
            }
            ah_recorder::AhrEvent::Data { data, .. } => terminal_data.extend_from_slice(data),
            _ => {}
        }
    }
    let terminal_text = String::from_utf8_lossy(&terminal_data);
    let recorded_agent_events = recorded_session_events
        .iter()
        .filter(|event| !matches!(event, SessionEvent::Orchestration(_)))
        .collect::<Vec<_>>();
    let ahr_size = std::fs::metadata(&ahr_path)?.len();
    log.append(format!(
        "events={events:#?}\nahr_size={ahr_size}\nterminal_data_bytes={}\n\
         recorded_session_events={recorded_session_events:#?}\n\
         recorded_agent_events={recorded_agent_events:#?}\n\
         terminal_has_prompt={}\nterminal_has_answer={}",
        terminal_data.len(),
        terminal_text.contains("What is 2+2?"),
        terminal_text.contains("The answer is 4.")
    ))?;
    anyhow::ensure!(
        ahr_size > 64
            && !terminal_data.is_empty()
            && terminal_text.contains("What is 2+2?")
            && terminal_text.contains("The answer is 4.")
            && recorded_agent_events.len() == 2
            && matches!(
                recorded_agent_events[0],
                SessionEvent::UserInput(input) if input.content == b"What is 2+2?"
            )
            && matches!(
                recorded_agent_events[1],
                SessionEvent::Thought(entry)
                    if entry.thought == b"The answer is 4." && entry.reasoning.is_none()
            ),
        "Gemini AHR did not contain the exact terminal and ordered UserInput/Thought evidence; {}",
        log.failure_hint()
    );
    log.append("result=ok")?;
    Ok(())
}

/// Drive the installed Codex 0.144.1 TUI through the aggregate-default direct
/// PTY path twice. Each attempt must submit with terminal Enter, call the local
/// Responses proxy, persist the current isolated rollout shape, and project the
/// exact assistant response through the production Codex session watcher.
#[tokio::test(flavor = "multi_thread")]
async fn live_codex_direct_pty_projects_current_rollout_twice() -> Result<()> {
    let log = PersistentTestLog::new("live-codex-direct-pty-current-rollout-twice")?;
    let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");
    anyhow::ensure!(
        scenario_path.is_file(),
        "live Codex scenario is missing; {}",
        log.failure_hint()
    );

    for attempt in 1..=2 {
        let temp = TempDir::new().context("create isolated direct-PTY Codex workspace")?;
        let session_root = temp.path().join(".codex/sessions");
        log.append(format!(
            "attempt={attempt}\nworkspace={}\nscenario={}\nsession_root={}",
            temp.path().display(),
            scenario_path.display(),
            session_root.display()
        ))?;

        // Keep aggregate defaults so Unix exercises the real PTY writer. The
        // existing Windows fallback remains recorder-backed by design.
        let mut harness = NativeTuiHarnessBuilder::new(scenario_path.clone())
            .agent_type(AgentType::Codex)
            .working_dir(temp.path().to_path_buf())
            .timeout(Duration::from_secs(60))
            .idle_timeout(Duration::from_secs(8))
            .build()
            .await
            .with_context(|| {
                format!(
                    "build direct-PTY Codex harness attempt {attempt}; {}",
                    log.failure_hint()
                )
            })?;
        anyhow::ensure!(
            harness.is_using_recorder() == cfg!(windows),
            "aggregate-default Codex routing changed: recorder={}, windows={}; {}",
            harness.is_using_recorder(),
            cfg!(windows),
            log.failure_hint()
        );

        let drive_result =
            tokio::time::timeout(Duration::from_secs(90), harness.send_prompt("What is 2+2?"))
                .await;
        // Hold every fallible result until cleanup has attempted to stop the
        // watcher, native Codex child, and mock proxy.
        let rollout_states_before_cleanup = read_codex_rollout_states(&session_root);
        let captured_terminal_output = harness.get_captured_output();
        let proxy_request_log =
            std::fs::read_to_string(temp.path().join("llm-api-proxy-requests.jsonl"));
        let rollout_log = match &rollout_states_before_cleanup {
            Ok(states) => states
                .iter()
                .map(|state| format!("rollout={}\n{}", state.path.display(), state.contents))
                .collect::<Vec<_>>()
                .join("\n"),
            Err(error) => format!("rollout_read_error={error:#}"),
        };
        let evidence_log_result = log.append(format!(
            "attempt={attempt}\ndrive_result={drive_result:#?}\n\
             captured_terminal_output={captured_terminal_output:#?}\n\
             proxy_request_log={proxy_request_log:#?}\n{rollout_log}"
        ));
        let cleanup_result = harness.cleanup().await;
        let cleanup_log_result = log.append(format!(
            "attempt={attempt}\ncleanup_result={cleanup_result:#?}"
        ));
        evidence_log_result?;
        cleanup_log_result?;

        let events = drive_result
            .with_context(|| {
                format!(
                    "direct-PTY Codex attempt {attempt} exceeded 90s; {}",
                    log.failure_hint()
                )
            })?
            .with_context(|| {
                format!(
                    "direct-PTY Codex attempt {attempt} failed; {}",
                    log.failure_hint()
                )
            })?;
        cleanup_result.with_context(|| {
            format!(
                "clean up direct-PTY Codex attempt {attempt}; {}",
                log.failure_hint()
            )
        })?;
        let rollout_states_before_cleanup = rollout_states_before_cleanup.with_context(|| {
            format!(
                "inspect direct-PTY Codex rollout attempt {attempt}; {}",
                log.failure_hint()
            )
        })?;
        let proxy_request_log = proxy_request_log.with_context(|| {
            format!(
                "read direct-PTY Codex Responses request attempt {attempt}; {}",
                log.failure_hint()
            )
        })?;
        assert_codex_responses_request(&proxy_request_log, &log)?;
        assert_current_codex_rollout(&rollout_states_before_cleanup, temp.path(), &log)?;
        anyhow::ensure!(
            matches!(
                events.as_slice(),
                [TestEvent::Text { content, .. }] if content == "The answer is 4."
            ),
            "direct-PTY Codex attempt {attempt} returned incorrect projected events; {}",
            log.failure_hint()
        );
        log.append(format!("attempt={attempt}\nevents={events:#?}\nresult=ok"))?;
    }

    Ok(())
}

/// Run the installed Codex TUI behind `ah agent record`. This proves that
/// production recorder discovery follows the explicit isolated `CODEX_HOME`,
/// recognizes the current rollout path/format, and records only the exact
/// semantic UserInput/Thought pair in order.
#[tokio::test(flavor = "multi_thread")]
async fn live_codex_current_rollout_is_captured_in_ahr() -> Result<()> {
    let log = PersistentTestLog::new("live-codex-current-rollout-captured-in-ahr")?;
    let temp = TempDir::new().context("create isolated recorder-backed Codex workspace")?;
    let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");
    let session_root = temp.path().join(".codex/sessions");
    let ahr_path = temp.path().join("codex-live.ahr");
    log.append(format!(
        "workspace={}\nscenario={}\nsession_root={}\nahr={}",
        temp.path().display(),
        scenario_path.display(),
        session_root.display(),
        ahr_path.display()
    ))?;
    anyhow::ensure!(
        scenario_path.is_file(),
        "live Codex scenario is missing; {}",
        log.failure_hint()
    );

    let mut harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::Codex)
        .working_dir(temp.path().to_path_buf())
        .timeout(Duration::from_secs(60))
        .idle_timeout(Duration::from_secs(8))
        .use_recorder(true)
        .ahr_output_file(&ahr_path)
        .build()
        .await
        .with_context(|| {
            format!(
                "build recorder-backed Codex harness; {}",
                log.failure_hint()
            )
        })?;
    anyhow::ensure!(
        harness.is_using_recorder(),
        "Codex recorder regression did not select recorder mode; {}",
        log.failure_hint()
    );

    let drive_result =
        tokio::time::timeout(Duration::from_secs(90), harness.send_prompt("What is 2+2?")).await;
    let rollout_states_before_cleanup = read_codex_rollout_states(&session_root);
    let proxy_request_log =
        std::fs::read_to_string(temp.path().join("llm-api-proxy-requests.jsonl"));
    let rollout_log = match &rollout_states_before_cleanup {
        Ok(states) => states
            .iter()
            .map(|state| format!("rollout={}\n{}", state.path.display(), state.contents))
            .collect::<Vec<_>>()
            .join("\n"),
        Err(error) => format!("rollout_read_error={error:#}"),
    };
    let evidence_log_result = log.append(format!(
        "drive_result={drive_result:#?}\nproxy_request_log={proxy_request_log:#?}\n{rollout_log}"
    ));
    let cleanup_result = harness.cleanup().await;
    let cleanup_log_result = log.append(format!("cleanup_result={cleanup_result:#?}"));
    evidence_log_result?;
    cleanup_log_result?;

    let events = drive_result
        .with_context(|| {
            format!(
                "recorder-backed Codex drive exceeded 90s; {}",
                log.failure_hint()
            )
        })?
        .with_context(|| format!("recorder-backed Codex drive failed; {}", log.failure_hint()))?;
    cleanup_result
        .with_context(|| format!("clean up recorder-backed Codex; {}", log.failure_hint()))?;
    let rollout_states_before_cleanup = rollout_states_before_cleanup.with_context(|| {
        format!(
            "inspect recorder-backed Codex rollout; {}",
            log.failure_hint()
        )
    })?;
    let proxy_request_log = proxy_request_log.with_context(|| {
        format!(
            "read recorder-backed Codex Responses request; {}",
            log.failure_hint()
        )
    })?;
    assert_codex_responses_request(&proxy_request_log, &log)?;
    assert_current_codex_rollout(&rollout_states_before_cleanup, temp.path(), &log)?;
    anyhow::ensure!(
        matches!(
            events.as_slice(),
            [TestEvent::Text { content, .. }] if content == "The answer is 4."
        ),
        "recorder-backed Codex returned incorrect projected events; {}",
        log.failure_hint()
    );

    let mut reader = ah_recorder::AhrReader::new(&ahr_path)
        .with_context(|| format!("open live Codex AHR; {}", log.failure_hint()))?;
    let ahr_events = reader
        .read_all_events()
        .with_context(|| format!("read live Codex AHR; {}", log.failure_hint()))?;
    let mut recorded_session_events = Vec::new();
    for event in &ahr_events {
        if let ah_recorder::AhrEvent::AgentEvent { payload, .. } = event {
            recorded_session_events.push(
                serde_json::from_slice::<SessionEvent>(payload).with_context(|| {
                    format!("parse live Codex AHR agent event; {}", log.failure_hint())
                })?,
            );
        }
    }
    let recorded_agent_events = recorded_session_events
        .iter()
        .filter(|event| !matches!(event, SessionEvent::Orchestration(_)))
        .collect::<Vec<_>>();
    log.append(format!(
        "events={events:#?}\nahr_events={ahr_events:#?}\n\
         recorded_session_events={recorded_session_events:#?}\n\
         recorded_agent_events={recorded_agent_events:#?}"
    ))?;
    anyhow::ensure!(
        recorded_agent_events.len() == 2
            && matches!(
                recorded_agent_events[0],
                SessionEvent::UserInput(input) if input.content == b"What is 2+2?"
            )
            && matches!(
                recorded_agent_events[1],
                SessionEvent::Thought(entry)
                    if entry.thought == b"The answer is 4." && entry.reasoning.is_none()
            ),
        "Codex AHR native events were not the exact ordered UserInput/Thought pair; {}",
        log.failure_hint()
    );
    log.append("result=ok")?;
    Ok(())
}

/// Drive the uniquely pinned packaged Claude TUI twice through the same direct
/// PTY path used by the aggregate. Each run must start fresh, wait for the real
/// composer, submit with terminal Enter, and own exactly one isolated session.
#[tokio::test(flavor = "multi_thread")]
async fn live_claude_direct_pty_projects_current_session_twice() -> Result<()> {
    let log = PersistentTestLog::new("live-claude-direct-pty-current-session-twice")?;
    let pinned_version = current_claude_flake_pin(&log)?;
    let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");
    anyhow::ensure!(
        scenario_path.is_file(),
        "live Claude scenario is missing; {}",
        log.failure_hint()
    );

    for attempt in 1..=2 {
        let temp = TempDir::new().context("create isolated direct-PTY Claude workspace")?;
        let session_root = dunce::canonicalize(temp.path())?.join(".claude/projects");
        log.append(format!(
            "attempt={attempt}\nworkspace={}\nscenario={}\nsession_root={}",
            temp.path().display(),
            scenario_path.display(),
            session_root.display()
        ))?;
        let mut harness = NativeTuiHarnessBuilder::new(scenario_path.clone())
            .agent_type(AgentType::ClaudeCode)
            .working_dir(temp.path().to_path_buf())
            .timeout(Duration::from_secs(60))
            .idle_timeout(Duration::from_secs(8))
            .build()
            .await
            .with_context(|| {
                format!(
                    "build direct-PTY Claude harness attempt {attempt}; {}",
                    log.failure_hint()
                )
            })?;
        anyhow::ensure!(
            harness.is_using_recorder() == cfg!(windows),
            "aggregate-default Claude routing changed: recorder={}, windows={}; {}",
            harness.is_using_recorder(),
            cfg!(windows),
            log.failure_hint()
        );

        let drive_result =
            tokio::time::timeout(Duration::from_secs(90), harness.send_prompt("What is 2+2?"))
                .await;
        let states_before_cleanup = read_claude_session_states(&session_root);
        let captured_terminal_output = harness.get_captured_output();
        let proxy_request_log =
            std::fs::read_to_string(temp.path().join("llm-api-proxy-requests.jsonl"));
        let transcript_log = match &states_before_cleanup {
            Ok(states) => states
                .iter()
                .map(|state| format!("transcript={}\n{}", state.path.display(), state.contents))
                .collect::<Vec<_>>()
                .join("\n"),
            Err(error) => format!("transcript_read_error={error:#}"),
        };
        let evidence_log_result = log.append(format!(
            "attempt={attempt}\ndrive_result={drive_result:#?}\n\
             captured_terminal_output={captured_terminal_output:#?}\n\
             proxy_request_log={proxy_request_log:#?}\n{transcript_log}"
        ));
        let cleanup_result = harness.cleanup().await;
        let cleanup_log_result = log.append(format!(
            "attempt={attempt}\ncleanup_result={cleanup_result:#?}"
        ));
        evidence_log_result?;
        cleanup_log_result?;

        let events = drive_result
            .with_context(|| {
                format!(
                    "direct-PTY Claude attempt {attempt} exceeded 90s; {}",
                    log.failure_hint()
                )
            })?
            .with_context(|| {
                format!(
                    "direct-PTY Claude attempt {attempt} failed; {}",
                    log.failure_hint()
                )
            })?;
        cleanup_result.with_context(|| {
            format!(
                "clean up direct-PTY Claude attempt {attempt}; {}",
                log.failure_hint()
            )
        })?;
        let states_before_cleanup = states_before_cleanup.with_context(|| {
            format!(
                "inspect direct-PTY Claude transcript attempt {attempt}; {}",
                log.failure_hint()
            )
        })?;
        let proxy_request_log = proxy_request_log.with_context(|| {
            format!(
                "read direct-PTY Claude Messages request attempt {attempt}; {}",
                log.failure_hint()
            )
        })?;
        assert_claude_messages_request(&proxy_request_log, &pinned_version, &log)?;
        assert_current_claude_session(&states_before_cleanup, temp.path(), &pinned_version, &log)?;
        anyhow::ensure!(
            matches!(
                events.as_slice(),
                [TestEvent::Text { content, .. }] if content == "The answer is 4."
            ),
            "direct-PTY Claude attempt {attempt} returned incorrect projected events; {}",
            log.failure_hint()
        );
        log.append(format!("attempt={attempt}\nevents={events:#?}\nresult=ok"))?;
    }
    Ok(())
}

/// Run the packaged Claude TUI through the production `ah agent record` path.
/// The recorder must discover only the explicit canonical config root and fuse
/// exactly the semantic request/response pair into the AHR.
#[tokio::test(flavor = "multi_thread")]
async fn live_claude_current_session_is_captured_in_ahr() -> Result<()> {
    let log = PersistentTestLog::new("live-claude-current-session-captured-in-ahr")?;
    let pinned_version = current_claude_flake_pin(&log)?;
    let temp = TempDir::new().context("create isolated recorder-backed Claude workspace")?;
    let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");
    let session_root = dunce::canonicalize(temp.path())?.join(".claude/projects");
    let ahr_path = temp.path().join("claude-live.ahr");
    log.append(format!(
        "workspace={}\nscenario={}\nsession_root={}\nahr={}",
        temp.path().display(),
        scenario_path.display(),
        session_root.display(),
        ahr_path.display()
    ))?;
    anyhow::ensure!(
        scenario_path.is_file(),
        "live Claude scenario is missing; {}",
        log.failure_hint()
    );

    let mut harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::ClaudeCode)
        .working_dir(temp.path().to_path_buf())
        .timeout(Duration::from_secs(60))
        .idle_timeout(Duration::from_secs(8))
        .use_recorder(true)
        .ahr_output_file(&ahr_path)
        .build()
        .await
        .with_context(|| {
            format!(
                "build recorder-backed Claude harness; {}",
                log.failure_hint()
            )
        })?;
    anyhow::ensure!(
        harness.is_using_recorder(),
        "Claude recorder regression did not select recorder mode; {}",
        log.failure_hint()
    );

    let drive_result =
        tokio::time::timeout(Duration::from_secs(90), harness.send_prompt("What is 2+2?")).await;
    let states_before_cleanup = read_claude_session_states(&session_root);
    let proxy_request_log =
        std::fs::read_to_string(temp.path().join("llm-api-proxy-requests.jsonl"));
    let transcript_log = match &states_before_cleanup {
        Ok(states) => states
            .iter()
            .map(|state| format!("transcript={}\n{}", state.path.display(), state.contents))
            .collect::<Vec<_>>()
            .join("\n"),
        Err(error) => format!("transcript_read_error={error:#}"),
    };
    let evidence_log_result = log.append(format!(
        "drive_result={drive_result:#?}\nproxy_request_log={proxy_request_log:#?}\n{transcript_log}"
    ));
    let cleanup_result = harness.cleanup().await;
    let cleanup_log_result = log.append(format!("cleanup_result={cleanup_result:#?}"));
    evidence_log_result?;
    cleanup_log_result?;

    let events = drive_result
        .with_context(|| {
            format!(
                "recorder-backed Claude drive exceeded 90s; {}",
                log.failure_hint()
            )
        })?
        .with_context(|| {
            format!(
                "recorder-backed Claude drive failed; {}",
                log.failure_hint()
            )
        })?;
    cleanup_result
        .with_context(|| format!("clean up recorder-backed Claude; {}", log.failure_hint()))?;
    let states_before_cleanup = states_before_cleanup.with_context(|| {
        format!(
            "inspect recorder-backed Claude transcript; {}",
            log.failure_hint()
        )
    })?;
    let proxy_request_log = proxy_request_log.with_context(|| {
        format!(
            "read recorder-backed Claude Messages request; {}",
            log.failure_hint()
        )
    })?;
    assert_claude_messages_request(&proxy_request_log, &pinned_version, &log)?;
    assert_current_claude_session(&states_before_cleanup, temp.path(), &pinned_version, &log)?;
    anyhow::ensure!(
        matches!(
            events.as_slice(),
            [TestEvent::Text { content, .. }] if content == "The answer is 4."
        ),
        "recorder-backed Claude returned incorrect projected events; {}",
        log.failure_hint()
    );

    let mut reader = ah_recorder::AhrReader::new(&ahr_path)
        .with_context(|| format!("open live Claude AHR; {}", log.failure_hint()))?;
    let ahr_events = reader
        .read_all_events()
        .with_context(|| format!("read live Claude AHR; {}", log.failure_hint()))?;
    let mut recorded_session_events = Vec::new();
    for event in &ahr_events {
        if let ah_recorder::AhrEvent::AgentEvent { payload, .. } = event {
            recorded_session_events.push(
                serde_json::from_slice::<SessionEvent>(payload).with_context(|| {
                    format!("parse live Claude AHR agent event; {}", log.failure_hint())
                })?,
            );
        }
    }
    // Orchestration records are recorder control-plane events. Claude's mode,
    // permission, attachment, title, and turn-duration bootstrap records are
    // filtered by the native session projector; no conversational event may be
    // discarded here.
    let recorded_agent_events = recorded_session_events
        .iter()
        .filter(|event| !matches!(event, SessionEvent::Orchestration(_)))
        .collect::<Vec<_>>();
    log.append(format!(
        "events={events:#?}\nahr_events={ahr_events:#?}\n\
         recorded_session_events={recorded_session_events:#?}\n\
         recorded_agent_events={recorded_agent_events:#?}"
    ))?;
    anyhow::ensure!(
        recorded_agent_events.len() == 2
            && matches!(
                recorded_agent_events[0],
                SessionEvent::UserInput(input) if input.content == b"What is 2+2?"
            )
            && matches!(
                recorded_agent_events[1],
                SessionEvent::Thought(entry)
                    if entry.thought == b"The answer is 4." && entry.reasoning.is_none()
            ),
        "Claude AHR native events were not the exact ordered UserInput/Thought pair; {}",
        log.failure_hint()
    );
    log.append("result=ok")?;
    Ok(())
}

/// Exercise the same aggregate-default `NativeTuiHarness::send_prompt` route:
/// direct PTY on Unix and the required recorder fallback on Windows. A created
/// `sessions.db` is not enough: the real packaged Goose must accept the terminal
/// submission, persist both messages, and project its assistant message through
/// the live watcher.
#[tokio::test(flavor = "multi_thread")]
async fn live_goose_direct_pty_send_prompt_projects_session_events() -> Result<()> {
    let log = PersistentTestLog::new("live-goose-direct-pty-send-prompt-projects-events")?;
    let temp = TempDir::new().context("create isolated direct-PTY Goose workspace")?;
    let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");
    let database = goose_sessions_db_path_under_path_root(&goose_isolated_path_root(temp.path()));
    log.append(format!(
        "workspace={}\nscenario={}\ndatabase={}",
        temp.path().display(),
        scenario_path.display(),
        database.display()
    ))?;
    anyhow::ensure!(
        scenario_path.is_file(),
        "live Goose scenario is missing; {}",
        log.failure_hint()
    );

    // Deliberately retain the builder defaults for recorder/auto-answer. This
    // is the aggregate smoke path: a real PTY writer drives Goose directly on
    // Unix, while Windows takes the harness's required recorder fallback.
    // `send_prompt` returns only events projected by the session-file watcher.
    let mut harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::Goose)
        .working_dir(temp.path().to_path_buf())
        .timeout(Duration::from_secs(60))
        .idle_timeout(Duration::from_secs(8))
        .build()
        .await
        .with_context(|| format!("build direct-PTY Goose harness; {}", log.failure_hint()))?;
    anyhow::ensure!(
        harness.is_using_recorder() == cfg!(windows),
        "aggregate-default Goose routing changed: recorder={}, windows={}; {}",
        harness.is_using_recorder(),
        cfg!(windows),
        log.failure_hint()
    );

    let drive_result =
        tokio::time::timeout(Duration::from_secs(90), harness.send_prompt("What is 2+2?")).await;
    let database_state_before_cleanup = read_goose_database_state(&database);
    let evidence_log_result = log.append(format!(
        "database_state_before_cleanup={database_state_before_cleanup:#?}\n\
         drive_result={drive_result:#?}"
    ));
    let cleanup_result = harness.cleanup().await;
    let cleanup_log_result = log.append(format!("cleanup_result={cleanup_result:#?}"));
    evidence_log_result?;
    cleanup_log_result?;
    let events = drive_result
        .with_context(|| {
            format!(
                "direct-PTY Goose drive exceeded 90s; {}",
                log.failure_hint()
            )
        })?
        .with_context(|| format!("direct-PTY Goose drive failed; {}", log.failure_hint()))?;
    cleanup_result.with_context(|| format!("clean up direct-PTY Goose; {}", log.failure_hint()))?;
    let database_state_before_cleanup = database_state_before_cleanup
        .with_context(|| format!("inspect direct-PTY Goose database; {}", log.failure_hint()))?;

    let persisted_exact_pair = match database_state_before_cleanup.as_ref() {
        Some(state) if state.session_ids.len() == 1 => {
            let session_id = &state.session_ids[0];
            state.messages
                == vec![
                    (
                        session_id.clone(),
                        "user".to_string(),
                        serde_json::json!([{ "type": "text", "text": "What is 2+2?" }]),
                    ),
                    (
                        session_id.clone(),
                        "assistant".to_string(),
                        serde_json::json!([{ "type": "text", "text": "The answer is 4." }]),
                    ),
                ]
        }
        _ => false,
    };
    anyhow::ensure!(
        persisted_exact_pair,
        "packaged Goose did not persist exactly one session with the exact ordered \
         direct-PTY user/assistant pair: {database_state_before_cleanup:#?}; {}",
        log.failure_hint()
    );
    anyhow::ensure!(
        matches!(
            events.as_slice(),
            [TestEvent::Text { content, .. }] if content == "The answer is 4."
        ),
        "direct-PTY Goose returned incorrect projected session events: {events:#?}; {}",
        log.failure_hint()
    );
    log.append(format!("events={events:#?}\nresult=ok"))?;
    Ok(())
}

/// Exercise the aggregate-default packaged Copilot route: direct PTY on Unix
/// and the required recorder fallback on Windows. Success requires both the
/// exact authoritative `events.jsonl` conversation and the exact assistant
/// event projected by the reusable Copilot session watcher.
#[tokio::test(flavor = "multi_thread")]
async fn live_copilot_direct_pty_send_prompt_projects_session_events() -> Result<()> {
    let log = PersistentTestLog::new("live-copilot-direct-pty-send-prompt-projects-events")?;
    let temp = TempDir::new().context("create isolated direct-PTY Copilot workspace")?;
    let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");
    let session_root = temp.path().join(".copilot/session-state");
    log.append(format!(
        "workspace={}\nscenario={}\nsession_root={}",
        temp.path().display(),
        scenario_path.display(),
        session_root.display()
    ))?;
    anyhow::ensure!(
        scenario_path.is_file(),
        "live Copilot scenario is missing; {}",
        log.failure_hint()
    );

    // Retain the aggregate defaults. In particular, do not opt into the
    // recorder on Unix: this regression covers NativeTuiHarness's direct PTY
    // writer and send_prompt path, not a headless/prompt-mode substitute.
    let mut harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::Copilot)
        .working_dir(temp.path().to_path_buf())
        .timeout(Duration::from_secs(60))
        .idle_timeout(Duration::from_secs(8))
        .build()
        .await
        .with_context(|| format!("build direct-PTY Copilot harness; {}", log.failure_hint()))?;
    anyhow::ensure!(
        harness.is_using_recorder() == cfg!(windows),
        "aggregate-default Copilot routing changed: recorder={}, windows={}; {}",
        harness.is_using_recorder(),
        cfg!(windows),
        log.failure_hint()
    );

    let drive_result =
        tokio::time::timeout(Duration::from_secs(90), harness.send_prompt("What is 2+2?")).await;
    // Inspect the live state before cleanup terminates Copilot. Keep every
    // fallible result until after cleanup so failures cannot leak the real CLI
    // or mock proxy process.
    let session_states_before_cleanup = read_copilot_session_states(&session_root);
    let evidence_log_result = log.append(format!(
        "session_states_before_cleanup={session_states_before_cleanup:#?}\n\
         drive_result={drive_result:#?}"
    ));
    let cleanup_result = harness.cleanup().await;
    let cleanup_log_result = log.append(format!("cleanup_result={cleanup_result:#?}"));
    evidence_log_result?;
    cleanup_log_result?;

    let events = drive_result
        .with_context(|| {
            format!(
                "direct-PTY Copilot drive exceeded 90s; {}",
                log.failure_hint()
            )
        })?
        .with_context(|| format!("direct-PTY Copilot drive failed; {}", log.failure_hint()))?;
    cleanup_result
        .with_context(|| format!("clean up direct-PTY Copilot; {}", log.failure_hint()))?;
    let session_states_before_cleanup = session_states_before_cleanup.with_context(|| {
        format!(
            "inspect direct-PTY Copilot events.jsonl; {}",
            log.failure_hint()
        )
    })?;

    anyhow::ensure!(
        session_states_before_cleanup.len() == 1,
        "packaged Copilot did not persist exactly one isolated session: \
         {session_states_before_cleanup:#?}; {}",
        log.failure_hint()
    );
    let state = &session_states_before_cleanup[0];
    let ambient_session_root = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/nonexistent-ambient-home"))
        .join(".copilot/session-state");
    anyhow::ensure!(
        state.events_path.starts_with(&session_root)
            && !state.events_path.starts_with(&ambient_session_root),
        "Copilot state escaped the isolated test home: {}; {}",
        state.events_path.display(),
        log.failure_hint()
    );
    let persisted_session_id = state
        .events_path
        .parent()
        .and_then(std::path::Path::file_name)
        .and_then(|name| name.to_str())
        .context("persisted Copilot events.jsonl has no session UUID parent")?;
    anyhow::ensure!(
        state.event_count == 7
            && state.session_start["sessionId"] == persisted_session_id
            && state.session_start["producer"] == "copilot-agent"
            && state.session_start["copilotVersion"] == "1.0.40"
            && state.session_start["context"]["cwd"] == temp.path().to_string_lossy().as_ref(),
        "unexpected packaged Copilot session.start metadata: {:#?}; {}",
        state.session_start,
        log.failure_hint()
    );
    anyhow::ensure!(
        state.messages
            == vec![
                ("user.message".to_string(), "What is 2+2?".to_string()),
                (
                    "assistant.message".to_string(),
                    "The answer is 4.".to_string()
                ),
            ],
        "packaged Copilot did not persist the exact ordered direct-PTY \
         request/response pair: {state:#?}; {}",
        log.failure_hint()
    );
    anyhow::ensure!(
        matches!(
            events.as_slice(),
            [TestEvent::Text { content, .. }] if content == "The answer is 4."
        ),
        "direct-PTY Copilot returned incorrect projected session events: {events:#?}; {}",
        log.failure_hint()
    );
    log.append(format!("events={events:#?}\nresult=ok"))?;
    Ok(())
}

/// Run the packaged Copilot TUI behind the production recorder. This covers
/// recorder-side root discovery and AHR fusion independently of the harness's
/// direct session watcher.
#[tokio::test(flavor = "multi_thread")]
async fn live_copilot_events_jsonl_is_captured_in_ahr() -> Result<()> {
    let log = PersistentTestLog::new("live-copilot-events-jsonl-is-captured-in-ahr")?;
    let temp = TempDir::new().context("create isolated recorder-backed Copilot workspace")?;
    let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");
    let session_root = temp.path().join(".copilot/session-state");
    let ahr_path = temp.path().join("copilot-live.ahr");
    log.append(format!(
        "workspace={}\nscenario={}\nsession_root={}\nahr={}",
        temp.path().display(),
        scenario_path.display(),
        session_root.display(),
        ahr_path.display()
    ))?;
    anyhow::ensure!(
        scenario_path.is_file(),
        "live Copilot scenario is missing; {}",
        log.failure_hint()
    );

    let mut harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::Copilot)
        .working_dir(temp.path().to_path_buf())
        .timeout(Duration::from_secs(60))
        .idle_timeout(Duration::from_secs(8))
        .use_recorder(true)
        .ahr_output_file(&ahr_path)
        .build()
        .await
        .with_context(|| {
            format!(
                "build recorder-backed Copilot harness; {}",
                log.failure_hint()
            )
        })?;

    let drive_result =
        tokio::time::timeout(Duration::from_secs(90), harness.send_prompt("What is 2+2?")).await;
    let states_before_cleanup = read_copilot_session_states(&session_root);
    let evidence_log_result = log.append(format!(
        "states_before_cleanup={states_before_cleanup:#?}\ndrive_result={drive_result:#?}"
    ));
    let cleanup_result = harness.cleanup().await;
    let cleanup_log_result = log.append(format!("cleanup_result={cleanup_result:#?}"));
    evidence_log_result?;
    cleanup_log_result?;

    let events = drive_result
        .with_context(|| {
            format!(
                "recorder-backed Copilot drive exceeded 90s; {}",
                log.failure_hint()
            )
        })?
        .with_context(|| {
            format!(
                "recorder-backed Copilot drive failed; {}",
                log.failure_hint()
            )
        })?;
    cleanup_result
        .with_context(|| format!("clean up recorder-backed Copilot; {}", log.failure_hint()))?;
    let states_before_cleanup = states_before_cleanup.with_context(|| {
        format!(
            "inspect recorder-backed Copilot events.jsonl; {}",
            log.failure_hint()
        )
    })?;
    anyhow::ensure!(
        states_before_cleanup.len() == 1
            && states_before_cleanup[0].messages
                == vec![
                    ("user.message".to_string(), "What is 2+2?".to_string()),
                    (
                        "assistant.message".to_string(),
                        "The answer is 4.".to_string()
                    ),
                ],
        "recorder-backed Copilot did not persist the exact isolated turn: {states_before_cleanup:#?}; {}",
        log.failure_hint()
    );
    anyhow::ensure!(
        events.iter().any(|event| matches!(
            event,
            TestEvent::Text { content, .. } if content == "The answer is 4."
        )),
        "recorder-backed Copilot watcher did not project the exact answer: {events:#?}; {}",
        log.failure_hint()
    );

    let mut reader = ah_recorder::AhrReader::new(&ahr_path)
        .with_context(|| format!("open live Copilot AHR; {}", log.failure_hint()))?;
    let ahr_events = reader
        .read_all_events()
        .with_context(|| format!("read live Copilot AHR; {}", log.failure_hint()))?;
    let mut recorded_session_events = Vec::new();
    for event in &ahr_events {
        if let ah_recorder::AhrEvent::AgentEvent { payload, .. } = event {
            recorded_session_events.push(
                serde_json::from_slice::<SessionEvent>(payload).with_context(|| {
                    format!("parse live Copilot AHR agent event; {}", log.failure_hint())
                })?,
            );
        }
    }
    let recorded_agent_events = recorded_session_events
        .iter()
        .filter(|event| !matches!(event, SessionEvent::Orchestration(_)))
        .collect::<Vec<_>>();
    log.append(format!(
        "events={events:#?}\nahr_events={ahr_events:#?}\nrecorded_session_events={recorded_session_events:#?}\nrecorded_agent_events={recorded_agent_events:#?}"
    ))?;
    anyhow::ensure!(
        recorded_agent_events.len() == 2
            && matches!(
                recorded_agent_events[0],
                SessionEvent::UserInput(input) if input.content == b"What is 2+2?"
            )
            && matches!(
                recorded_agent_events[1],
                SessionEvent::Thought(entry)
                    if entry.thought == b"The answer is 4." && entry.reasoning.is_none()
            ),
        "Copilot AHR native events were not the exact ordered request/response pair: {recorded_agent_events:#?}; {}",
        log.failure_hint()
    );
    log.append("result=ok")?;
    Ok(())
}

/// Run the packaged Goose through its real native TUI and production recorder.
/// The test must obtain its response from the current SQLite store, while the
/// recorder independently discovers that same store and persists the user
/// request into the resulting AHR agent-event stream.
#[tokio::test(flavor = "multi_thread")]
async fn live_goose_sqlite_session_is_captured_in_ahr() -> Result<()> {
    let log = PersistentTestLog::new("live-goose-sqlite-session-is-captured-in-ahr")?;
    let temp = TempDir::new().context("create isolated live Goose workspace")?;
    let scenario_path = scenarios_dir().join("basic/simple_text_short.yaml");
    let ahr_path = temp.path().join("goose-live.ahr");
    let database = goose_sessions_db_path_under_path_root(&goose_isolated_path_root(temp.path()));
    let wal_path = database.with_file_name("sessions.db-wal");
    log.append(format!(
        "workspace={}\nscenario={}\ndatabase={}\nahr={}",
        temp.path().display(),
        scenario_path.display(),
        database.display(),
        ahr_path.display()
    ))?;
    anyhow::ensure!(
        scenario_path.is_file(),
        "live Goose scenario is missing; {}",
        log.failure_hint()
    );

    let mut harness = NativeTuiHarnessBuilder::new(scenario_path)
        .agent_type(AgentType::Goose)
        .working_dir(temp.path().to_path_buf())
        .timeout(Duration::from_secs(60))
        .idle_timeout(Duration::from_secs(8))
        .use_recorder(true)
        .ahr_output_file(&ahr_path)
        .build()
        .await
        .with_context(|| format!("build live Goose harness; {}", log.failure_hint()))?;

    let drive_result =
        tokio::time::timeout(Duration::from_secs(90), harness.send_prompt("What is 2+2?")).await;
    let database_present_before_cleanup = database.is_file();
    let wal_present_before_cleanup = wal_path.is_file();
    log.append(format!(
        "database_present_before_cleanup={database_present_before_cleanup}\n\
         wal_present_before_cleanup={wal_present_before_cleanup}\n\
         drive_result={drive_result:#?}"
    ))?;
    let cleanup_result = harness.cleanup().await;
    let events = drive_result
        .with_context(|| format!("live Goose drive exceeded 90s; {}", log.failure_hint()))?
        .with_context(|| format!("live Goose drive failed; {}", log.failure_hint()))?;
    cleanup_result.with_context(|| format!("clean up live Goose; {}", log.failure_hint()))?;

    anyhow::ensure!(
        database_present_before_cleanup && database.is_file(),
        "packaged Goose did not create isolated sessions.db; {}",
        log.failure_hint()
    );
    anyhow::ensure!(
        wal_present_before_cleanup,
        "packaged Goose never exposed its sessions.db WAL while live; {}",
        log.failure_hint()
    );
    anyhow::ensure!(
        events.iter().any(|event| matches!(
            event,
            TestEvent::Text { content, .. } if content == "The answer is 4."
        )),
        "native watcher did not capture Goose's exact assistant response; {}",
        log.failure_hint()
    );

    let connection = Connection::open_with_flags(&database, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("open packaged Goose sessions.db; {}", log.failure_hint()))?;
    let schema_version = connection
        .query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get::<_, i64>(0)
        })
        .with_context(|| format!("read Goose schema version; {}", log.failure_hint()))?;
    let session_count = connection
        .query_row("SELECT COUNT(*) FROM sessions", [], |row| {
            row.get::<_, i64>(0)
        })
        .with_context(|| format!("count Goose sessions; {}", log.failure_hint()))?;
    let message_count = connection
        .query_row("SELECT COUNT(*) FROM messages", [], |row| {
            row.get::<_, i64>(0)
        })
        .with_context(|| format!("count Goose messages; {}", log.failure_hint()))?;
    anyhow::ensure!(
        schema_version >= 8 && session_count == 1 && message_count >= 2,
        "unexpected packaged Goose SQLite state: schema={schema_version} sessions={session_count} messages={message_count}; {}",
        log.failure_hint()
    );

    let mut reader = ah_recorder::AhrReader::new(&ahr_path)
        .with_context(|| format!("open live Goose AHR; {}", log.failure_hint()))?;
    let ahr_events = reader
        .read_all_events()
        .with_context(|| format!("read live Goose AHR; {}", log.failure_hint()))?;
    let mut recorded_session_events = Vec::new();
    for event in &ahr_events {
        if let ah_recorder::AhrEvent::AgentEvent { payload, .. } = event {
            recorded_session_events.push(
                serde_json::from_slice::<SessionEvent>(payload).with_context(|| {
                    format!("parse live Goose AHR agent event; {}", log.failure_hint())
                })?,
            );
        }
    }
    // The recorder emits orchestration metadata through the same AHR envelope.
    // Exclude that control plane while requiring the native Goose projection to
    // contain exactly the request and response, with no extra agent events.
    let recorded_agent_events = recorded_session_events
        .iter()
        .filter(|event| !matches!(event, SessionEvent::Orchestration(_)))
        .collect::<Vec<_>>();
    log.append(format!(
        "schema_version={schema_version}\nsession_count={session_count}\n\
         message_count={message_count}\nevents={events:#?}\n\
         ahr_events={ahr_events:#?}\nrecorded_session_events={recorded_session_events:#?}\n\
         recorded_agent_events={recorded_agent_events:#?}"
    ))?;
    anyhow::ensure!(
        recorded_agent_events.len() == 2
            && matches!(
                recorded_agent_events[0],
                SessionEvent::UserInput(input) if input.content == b"What is 2+2?"
            )
            && matches!(
                recorded_agent_events[1],
                SessionEvent::Thought(entry)
                    if entry.thought == b"The answer is 4." && entry.reasoning.is_none()
            ),
        "Goose AHR native agent events were not the exact ordered request/response pair: {recorded_agent_events:#?}; {}",
        log.failure_hint()
    );
    log.append("result=ok")?;
    Ok(())
}

#[cfg(test)]
mod documentation_tests {
    use super::*;

    /// This test documents the NativeTuiHarness architecture without
    /// requiring any external dependencies to be available.
    #[tokio::test]
    async fn test_harness_architecture_documentation() {
        // NativeTuiHarness provides a TestHarness implementation that:
        //
        // 1. Creates a PTY using portable-pty
        // 2. Spawns the agent in native TUI mode (not ACP mode)
        // 3. Starts LLM API Proxy for scenario playback
        // 4. Monitors agent's session file using SessionFileWatcher
        // 5. Converts SessionFileEvent to TestEvent for unified assertions
        //
        // Key differences from ACP Client Harness:
        // - Agent runs in native TUI mode, not ACP mode
        // - Input is sent via PTY stdin, not ACP protocol
        // - Events come from session file watching, not ACP responses
        // - No direct ACP JSON-RPC communication
        //
        // Key differences from LocalTaskHarness:
        // - Uses PTY for terminal emulation
        // - Agent is spawned directly, not via TaskManager
        // - Session file watching instead of recording socket
        //
        // Architecture diagram:
        //
        // User Prompt -> PTY stdin -> Agent (Native TUI Mode)
        //                                  |
        //                                  +-- LLM API Proxy (scenario playback)
        //                                  |
        //                                  +-- Session File
        //                                         |
        //                                         v
        //                                  SessionFileWatcher
        //                                         |
        //                                         v
        //                                  SessionFileEvent -> TestEvent
        //
        // This architecture enables:
        // - Testing agent's native TUI behavior
        // - Verifying session file format compatibility
        // - Running scenarios without ACP infrastructure
        // - Comparing native TUI vs ACP mode behavior

        info!("NativeTuiHarness architecture documented");
    }
}
