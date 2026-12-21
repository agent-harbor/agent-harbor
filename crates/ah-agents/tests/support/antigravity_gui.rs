// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Antigravity GUI helpers only the SAC-M9 tests use: a workspace registered
//! as a project and the deep link that opens it, the language-server calls
//! the signed-in run reads ([`SignedInCalls`]), and what the tests check
//! before and after a run (running instances of the bundle, a staged
//! update). The application's launcher never uses them, so they live with
//! the tests that do (`tests/agent_config_sac_m9.rs`, and their own tests in
//! `tests/antigravity_gui.rs`). The start on an operator's profile
//! (`IsolatedInstance::start_on_profile`, with `ExistingProfile`) stays in
//! the library, because it carries the update-switch check.
// Each test binary that includes this module uses only part of it.
#![allow(dead_code)]

use std::path::{Path, PathBuf};

use ah_agents::antigravity_gui::{AntigravityPaths, LanguageServerClient, workspace_request};
use ah_agents::traits::AgentError;

/// The URL scheme the application registers for its deep links
/// (`protocolSchemeFor(app.getName())` in 2.41.x's `dist/main.js`).
pub const URL_SCHEME: &str = "antigravity";

/// The deep link that opens the application's home page on the project
/// `project_id`, with an empty composer: `antigravity://open?project=<id>`.
/// Antigravity 2.41.3's window reads `project` from an `open` link (its
/// deep-link listener, for a signed-in user) and selects that project for
/// the next conversation; given on the command line, the link is read once
/// the window is up. `None` for an id that is not a UUID-like token
/// (letters, digits, `-`), which no link carries.
pub fn open_project_link(project_id: &str) -> Option<String> {
    let valid =
        !project_id.is_empty() && project_id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    valid.then(|| format!("{URL_SCHEME}://open?project={project_id}"))
}

/// A project of the application for one workspace folder, registered in a
/// home's `.gemini/config/projects/<id>.json` in the form the language
/// server reads (`exa.project_pb.Project` as JSON: `id`, `name`,
/// `projectResources.resources[].folderUri`; read back by `ReadProjects` on
/// 2.41.3 when the file exists at start). A conversation started in it runs
/// in that folder, so the folder's `.agents/skills` and `.agents/rules` are
/// loaded. The registration is the caller's: remove it with
/// [`LanguageServerClient::delete_project`] while the application runs, or
/// [`Self::remove`] after it quit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceProject {
    /// The project's id (a fresh UUID).
    pub id: String,
    /// Its file.
    pub path: PathBuf,
}

impl WorkspaceProject {
    /// Register `workspace` (an absolute directory) as the project `name`
    /// in `home`. The file is created new; an existing one is never
    /// replaced.
    pub fn register(home: &Path, workspace: &Path, name: &str) -> std::io::Result<Self> {
        use std::io::Write as _;
        let folder_uri = url::Url::from_directory_path(workspace)
            .map_err(|()| {
                std::io::Error::other(format!(
                    "{} is not an absolute directory",
                    workspace.display()
                ))
            })?
            .as_str()
            .trim_end_matches('/')
            .to_string();
        let id = uuid::Uuid::new_v4().to_string();
        let dir = AntigravityPaths::new(home).projects_config_dir();
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{id}.json"));
        let project = serde_json::json!({
            "id": id,
            "name": name,
            "projectResources": { "resources": [ { "folderUri": folder_uri } ] },
        });
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path)?;
        file.write_all(
            serde_json::to_string_pretty(&project)
                .map_err(std::io::Error::other)?
                .as_bytes(),
        )?;
        Ok(Self { id, path })
    }

    /// Remove the project's file; `false` when it was already gone.
    pub fn remove(&self) -> std::io::Result<bool> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }
}

/// The application bundle `ah antigravity` reaches.
pub const APP_BUNDLE: &str = "/Applications/Antigravity.app";

/// The lines of a `ps -axo pid=,command=` listing whose command runs from
/// inside `bundle` (the application, its Chromium helpers, its language
/// server): any of them means an instance is running.
pub fn bundle_processes(ps_listing: &str, bundle: &Path) -> Vec<String> {
    let inside = format!("{}/", bundle.display());
    ps_listing
        .lines()
        .filter(|line| {
            line.trim_start()
                .split_once(char::is_whitespace)
                .is_some_and(|(_, command)| command.trim_start().starts_with(&inside))
        })
        .map(|line| line.trim().to_string())
        .collect()
}

/// An update the application's updater staged in `home` (the `HOME` it runs
/// with): electron-updater's download (`Library/Caches/com.google.antigravity/pending`)
/// or Squirrel.Mac's state and unpacked copy for `ShipIt`
/// (`Library/Caches/com.google.antigravity.ShipIt/ShipItState.plist`,
/// `update.*`), the places the 2.39.0 update used. `ShipIt` installs it over
/// the bundle when the application quits.
pub fn staged_update(home: &Path) -> Option<PathBuf> {
    let caches = home.join("Library/Caches");
    let pending = caches.join("com.google.antigravity/pending");
    if pending.exists() {
        return Some(pending);
    }
    let shipit = caches.join("com.google.antigravity.ShipIt");
    let state = shipit.join("ShipItState.plist");
    if state.exists() {
        return Some(state);
    }
    std::fs::read_dir(&shipit)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("update."))
        })
}

/// The language-server calls the signed-in run reads, on a
/// [`LanguageServerClient`].
pub(crate) trait SignedInCalls {
    /// Remove the project `id` (`DeleteProject`; 2.41.3 deletes its file
    /// under `~/.gemini/config/projects`).
    async fn delete_project(&self, id: &str) -> Result<(), AgentError>;

    /// Whether the application trusts the project `id`'s folders
    /// (`GetProjectTrustStatus`), when it says.
    async fn project_trusted(&self, id: &str) -> Result<Option<bool>, AgentError>;

    /// The ids of the conversations the server holds
    /// (`GetAllCascadeTrajectories`).
    async fn conversation_ids(&self) -> Result<std::collections::BTreeSet<String>, AgentError>;

    /// One conversation, its steps included (`GetCascadeTrajectory`).
    async fn conversation(&self, id: &str) -> Result<serde_json::Value, AgentError>;

    /// The slash commands the chat box offers for `workspace`
    /// (`GetSlashCommands`), in the conversation `conversation` when given
    /// (the server resolves the model from it; without one it needs a
    /// model, which needs a sign-in).
    async fn slash_commands(
        &self,
        workspace: &Path,
        conversation: Option<&str>,
    ) -> Result<serde_json::Value, AgentError>;

    /// The signed-in user's status (`GetUserStatus`). It names the account:
    /// a caller uses it to redact, never to log.
    async fn user_status(&self) -> Result<serde_json::Value, AgentError>;
}

impl SignedInCalls for LanguageServerClient {
    async fn delete_project(&self, id: &str) -> Result<(), AgentError> {
        self.call("DeleteProject", serde_json::json!({ "id": id })).await.map(|_| ())
    }

    async fn project_trusted(&self, id: &str) -> Result<Option<bool>, AgentError> {
        let value = self
            .call(
                "GetProjectTrustStatus",
                serde_json::json!({ "projectId": id }),
            )
            .await?;
        Ok(value.pointer("/status/isProjectTrusted").and_then(|v| v.as_bool()))
    }

    async fn conversation_ids(&self) -> Result<std::collections::BTreeSet<String>, AgentError> {
        let value = self.call("GetAllCascadeTrajectories", serde_json::json!({})).await?;
        Ok(conversation_ids_in(&value))
    }

    async fn conversation(&self, id: &str) -> Result<serde_json::Value, AgentError> {
        self.call(
            "GetCascadeTrajectory",
            serde_json::json!({ "cascadeId": id }),
        )
        .await
    }

    async fn slash_commands(
        &self,
        workspace: &Path,
        conversation: Option<&str>,
    ) -> Result<serde_json::Value, AgentError> {
        let mut request = workspace_request(workspace);
        if let Some(id) = conversation {
            request["cascadeId"] = serde_json::Value::from(id);
        }
        self.call("GetSlashCommands", request).await
    }

    async fn user_status(&self) -> Result<serde_json::Value, AgentError> {
        self.call("GetUserStatus", serde_json::json!({})).await
    }
}

/// The conversation ids in a `GetAllCascadeTrajectories` answer: the keys
/// of its `trajectorySummaries` map (2.41.x), and every UUID-shaped
/// `cascadeId`/`trajectoryId` value, so a change of shape still yields them.
pub fn conversation_ids_in(answer: &serde_json::Value) -> std::collections::BTreeSet<String> {
    fn is_uuid(text: &str) -> bool {
        uuid::Uuid::parse_str(text).is_ok()
    }
    fn visit(value: &serde_json::Value, out: &mut std::collections::BTreeSet<String>) {
        match value {
            serde_json::Value::Object(map) => {
                for (key, inner) in map {
                    if (key == "cascadeId" || key == "trajectoryId")
                        && inner.as_str().is_some_and(is_uuid)
                    {
                        out.insert(inner.as_str().unwrap_or_default().to_string());
                    }
                    visit(inner, out);
                }
            }
            serde_json::Value::Array(items) => {
                for inner in items {
                    visit(inner, out);
                }
            }
            _ => {}
        }
    }
    let mut out = std::collections::BTreeSet::new();
    if let Some(summaries) = answer.get("trajectorySummaries").and_then(|s| s.as_object()) {
        out.extend(summaries.keys().filter(|k| is_uuid(k)).cloned());
    }
    visit(answer, &mut out);
    out
}
