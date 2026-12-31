// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **Per-task configuration resolution** (`specs/Configuration.md` § "Key
//! scopes" → "Per-task resolution").
//!
//! One daemon serves every workspace on the host, so a `task` key cannot be
//! read from the directory the daemon happens to run in: each task resolves
//! its configuration from its own inputs, and the daemon and the `ah agent
//! start` it launches resolve the same inputs with the same function,
//! [`resolve_task_configuration`].
//!
//! # The inputs
//!
//! [`TaskConfigInputs`] names them explicitly:
//!
//! - the task's **workspace root** (the session's workspace path), from which
//!   the workspace is detected and its selected configuration source read
//!   (`ah_core::workspace_source`), with the **enrolled source** the daemon's
//!   workspace catalog records for it, which decides the tier the loaded
//!   revision earns;
//! - the **repository root** found from the workspace root by Repository
//!   discovery (`config_core::paths::discover_repo_root`), whose repo and
//!   repo-user files are read;
//! - the **database layers** selected by the task's organization, team,
//!   workspace identity and catalog repository, exactly as the server's
//!   session resolution selects them
//!   ([`crate::config::assemble_db_injected_layers`]), carried as documents;
//! - the launch's own flags, passed to the resolver by the caller.
//!
//! The daemon's working directory is never an input. The daemon's environment
//! is not one either: the environment layer is the resolving process's own
//! (Configuration.md open question 6 leaves it so).
//!
//! # How the launched process gets them
//!
//! [`gather_task_config_inputs`] collects the inputs once per launch, the
//! executor writes them to an owner-only file in the session's private launch
//! directory ([`write_task_config_file`]) and names it to the launcher in
//! [`TASK_CONFIG_ENV`], one of the control-plane variables a launch carries and
//! scrubs before the agent runs. The launcher reads the file once and resolves
//! every configuration of the task from it, so both processes see the same
//! layers, and a running task keeps the resolution it launched with.
//!
//! The database layers travel as documents rather than as selectors: the
//! launched process does not open the daemon's database (a hosted server keeps
//! it in PostgreSQL, and a launch holds no descriptor on it), and documents
//! read once cannot change under a running task.

use std::path::{Path, PathBuf};

use ah_local_db::{CatalogWorkspace, Database, SessionConfigScope, WorkspaceCatalog};
use anyhow::Context as _;
use config_core::workspace_file::{EnrolledSource, SourceLocator, SourceRevision};
use config_core::{InjectedLayer, Scope};
use serde::{Deserialize, Serialize};
use serde_json::Value as J;

/// The environment variable naming the file of a launch's
/// [`TaskConfigInputs`], set by the executor on the launch and read by the
/// launcher (`ah agent start` and the direct launchers) before it scrubs it.
pub const TASK_CONFIG_ENV: &str = "AH_TASK_CONFIG";

/// The file name of a launch's inputs in its session's launch directory.
pub const TASK_CONFIG_FILE_NAME: &str = "task-config.json";

/// The format tag of [`TaskConfigInputs`], so a launcher of another version
/// refuses a file it does not understand instead of misreading it.
pub const TASK_CONFIG_FORMAT: &str = "ah.task-config-inputs.v1";

/// The inputs of one task's configuration resolution (module documentation).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskConfigInputs {
    /// [`TASK_CONFIG_FORMAT`].
    pub format: String,
    /// The task's workspace root (the session's workspace path). `None` for a
    /// task with no workspace: only the host and database layers apply.
    pub workspace_root: Option<PathBuf>,
    /// The identity of the workspace detected at [`Self::workspace_root`]
    /// when the inputs were gathered. The enrolled source below is that
    /// workspace's, and is applied only to a workspace of the same identity.
    pub workspace_id: Option<String>,
    /// The enrolled source the workspace catalog records for that workspace,
    /// when its enrollment is in force and names a revision.
    pub enrolled_source: Option<TaskEnrolledSource>,
    /// The repository root found from the workspace root by Repository
    /// discovery (the workspace root itself when it is in no repository).
    pub repo_root: Option<PathBuf>,
    /// The database layers, lowest precedence first.
    pub db_layers: Vec<TaskDbLayer>,
}

/// An enrolled workspace-file source: the repository, the file's path in it
/// and the enrolled commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskEnrolledSource {
    pub repository: String,
    pub path: String,
    pub revision: String,
}

/// The database scope a [`TaskDbLayer`] is merged at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TaskDbScope {
    Org,
    Team,
    Workspace,
    Repo,
}

impl TaskDbScope {
    fn from_scope(scope: Scope) -> Option<Self> {
        match scope {
            Scope::DbOrg => Some(Self::Org),
            Scope::DbTeam => Some(Self::Team),
            Scope::DbWorkspace => Some(Self::Workspace),
            Scope::DbRepo => Some(Self::Repo),
            _ => None,
        }
    }

    fn scope(self) -> Scope {
        match self {
            Self::Org => Scope::DbOrg,
            Self::Team => Scope::DbTeam,
            Self::Workspace => Scope::DbWorkspace,
            Self::Repo => Scope::DbRepo,
        }
    }
}

/// One database layer: one named fragment's document (with its `enforced`
/// pins) at its scope.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskDbLayer {
    pub scope: TaskDbScope,
    pub document: J,
    pub fragment: Option<String>,
}

impl TaskDbLayer {
    fn injected(&self) -> InjectedLayer {
        InjectedLayer {
            scope: self.scope.scope(),
            json: self.document.clone(),
            fragment: self.fragment.clone(),
        }
    }
}

impl TaskConfigInputs {
    /// Inputs naming no workspace and no database layer: a resolution of the
    /// host layers and the launch's flags alone.
    pub fn empty() -> Self {
        Self {
            format: TASK_CONFIG_FORMAT.to_string(),
            workspace_root: None,
            workspace_id: None,
            enrolled_source: None,
            repo_root: None,
            db_layers: Vec::new(),
        }
    }

    /// The enrolled source as `config_core` judges it. A revision that does
    /// not parse is no enrolled source: an unknown answer costs trust.
    fn enrolled(&self) -> Option<EnrolledSource> {
        let source = self.enrolled_source.as_ref()?;
        Some(EnrolledSource {
            locator: SourceLocator {
                repository: source.repository.clone(),
                path: source.path.clone(),
            },
            revision: SourceRevision::parse(&source.revision).ok()?,
        })
    }
}

/// One task's resolution: the merged configuration and what it was resolved
/// from.
#[derive(Debug)]
pub struct TaskResolution {
    /// The merged configuration with its provenance.
    pub resolved: config_core::Resolved,
    /// The file layers' paths (the repository's, at the inputs' repository
    /// root).
    pub paths: config_core::paths::Paths,
    /// The workspace detected at the inputs' workspace root.
    pub workspace: Option<ah_core::workspace::Workspace>,
    /// Its selected configuration source and what came of reading it.
    pub source: Option<ah_core::workspace_source::WorkspaceSource>,
}

/// Resolve a task's configuration from `inputs`: the host files, the selected
/// source's workspace file at the tier its loaded revision earns, the
/// repository's files at the inputs' repository root, the database layers,
/// the resolving process's environment, the launch's `--config` file
/// (`cli_config`) and its flags (`flags`), with `extra` caller-built layers
/// (the built-in Extensions' default enablement) merged at their own scopes.
///
/// The one resolver of a task's configuration: the daemon's executor and the
/// launched `ah agent start` both call it, with the same inputs. It reads
/// files and may run `git` to read a pinned workspace-file revision, so an
/// async caller runs it on the blocking pool.
///
/// # Errors
///
/// As [`config_core::load_all_with_workspace_file`] under
/// [`config_core::FileLayerPolicy::IgnoreInvalid`]: a layer that does not load
/// is recorded in [`config_core::Resolved::layer_errors`], not returned.
pub fn resolve_task_configuration(
    inputs: &TaskConfigInputs,
    flags: Option<&J>,
    cli_config: Option<&Path>,
    extra: &[InjectedLayer],
) -> anyhow::Result<TaskResolution> {
    anyhow::ensure!(
        inputs.format == TASK_CONFIG_FORMAT,
        "the task configuration inputs are in format {:?}; this version reads {TASK_CONFIG_FORMAT:?}",
        inputs.format
    );
    let workspace = inputs.workspace_root.as_deref().and_then(ah_core::workspace::detect_workspace);
    // The enrolled source the daemon read belongs to the workspace it
    // detected; a different workspace at the same path earns nothing from it.
    let enrolled = workspace
        .as_ref()
        .filter(|workspace| inputs.workspace_id.as_deref() == Some(workspace.id.as_str()))
        .and_then(|_| inputs.enrolled());
    let source = workspace.as_ref().map(|workspace| {
        ah_core::workspace_source::resolve_workspace_source(workspace, enrolled.as_ref())
    });
    let mut paths = config_core::paths::discover_paths(inputs.repo_root.as_deref());
    paths.cli_config = cli_config.map(Path::to_path_buf);
    let mut injected: Vec<InjectedLayer> =
        inputs.db_layers.iter().map(TaskDbLayer::injected).collect();
    injected.extend_from_slice(extra);
    let resolved = config_core::load_all_with_workspace_file(
        &paths,
        flags,
        &injected,
        source.as_ref().and_then(|source| source.layer()),
        config_core::FileLayerPolicy::IgnoreInvalid,
    )?;
    Ok(TaskResolution {
        resolved,
        paths,
        workspace,
        source,
    })
}

/// The enrolled source recorded in a workspace catalog row, for the
/// workspace-file trust decision: `None` — untrusted — for a revoked
/// enrollment, or one with no revision (a `db-only` source, or a root source
/// that had no committed file).
pub fn enrolled_source(record: &CatalogWorkspace) -> Option<EnrolledSource> {
    let source = record.enrollment.active_source()?;
    let (Some(repository), Some(path), Some(revision)) =
        (&source.repository, &source.path, &source.revision)
    else {
        return None;
    };
    Some(EnrolledSource {
        locator: SourceLocator {
            repository: repository.clone(),
            path: path.clone(),
        },
        revision: SourceRevision::parse(revision).ok()?,
    })
}

/// Gather the inputs of a task of `scope` whose workspace is `workspace_root`:
/// the workspace detected there and the enrolled source `db`'s catalog
/// records for it (in the task's organization), the repository root
/// discovered from it, and the database layers `scope` selects.
///
/// A workspace root that is not a directory contributes nothing: the task
/// resolves its host and database layers.
///
/// # Errors
///
/// The database layers or the catalog cannot be read. Configuration decides
/// what a task may do, so a task whose layers cannot be read is not resolved
/// without them.
pub async fn gather_task_config_inputs(
    db: &Database,
    scope: &SessionConfigScope,
    workspace_root: Option<&Path>,
) -> anyhow::Result<TaskConfigInputs> {
    let selectors = crate::config::DbLayerSelectors::for_session(scope);
    let db_layers = crate::config::assemble_db_injected_layers(db, &selectors)
        .await
        .map_err(|error| anyhow::anyhow!("failed to assemble database config layers: {error}"))?
        .into_iter()
        .filter_map(|layer| {
            Some(TaskDbLayer {
                scope: TaskDbScope::from_scope(layer.scope)?,
                document: layer.json,
                fragment: layer.fragment,
            })
        })
        .collect();
    let mut inputs = TaskConfigInputs {
        db_layers,
        ..TaskConfigInputs::empty()
    };
    let Some(root) = workspace_root.filter(|root| root.is_dir()) else {
        return Ok(inputs);
    };
    inputs.workspace_root = Some(root.to_path_buf());
    inputs.repo_root =
        Some(config_core::paths::discover_repo_root(root).unwrap_or_else(|| root.to_path_buf()));
    let Some(workspace) = ah_core::workspace::detect_workspace(root) else {
        return Ok(inputs);
    };
    if workspace.id_kind == ah_core::workspace::WorkspaceIdKind::Enrolled {
        let mut tx = db.begin_tenant_tx(&scope.org_id).await?;
        let record = WorkspaceCatalog::get(tx.as_mut(), &scope.org_id, &workspace.id)
            .await
            .with_context(|| format!("read the catalog record of workspace {}", workspace.id))?;
        tx.commit().await?;
        inputs.enrolled_source =
            record.as_ref().and_then(enrolled_source).map(|source| TaskEnrolledSource {
                repository: source.locator.repository,
                path: source.locator.path,
                revision: source.revision.as_str().to_string(),
            });
    }
    inputs.workspace_id = Some(workspace.id);
    Ok(inputs)
}

/// Write `inputs` into the session's private launch directory `dir` as
/// [`TASK_CONFIG_FILE_NAME`], owner-only, and answer its path for
/// [`TASK_CONFIG_ENV`]. A file a previous launch of the session left is
/// replaced.
///
/// # Errors
///
/// The directory cannot be prepared or the file cannot be written.
pub fn write_task_config_file(dir: &Path, inputs: &TaskConfigInputs) -> anyhow::Result<PathBuf> {
    std::fs::create_dir_all(dir)
        .with_context(|| format!("prepare {} for the task configuration", dir.display()))?;
    let path = dir.join(TASK_CONFIG_FILE_NAME);
    let bytes = serde_json::to_vec(inputs).context("serialize the task configuration inputs")?;
    // Replace rather than overwrite in place: an existing file keeps its mode,
    // and a planted symlink would be followed by an open for writing.
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| format!("replace {}", path.display()));
        }
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(&path).with_context(|| format!("create {}", path.display()))?;
    std::io::Write::write_all(&mut file, &bytes)
        .with_context(|| format!("write {}", path.display()))?;
    Ok(path)
}

/// Read the inputs a launch was handed in `path`.
///
/// # Errors
///
/// The file cannot be read, is not [`TaskConfigInputs`], or is in another
/// format.
pub fn read_task_config_file(path: &Path) -> anyhow::Result<TaskConfigInputs> {
    let bytes = std::fs::read(path)
        .with_context(|| format!("read the task configuration inputs {}", path.display()))?;
    let inputs: TaskConfigInputs = serde_json::from_slice(&bytes)
        .with_context(|| format!("parse the task configuration inputs {}", path.display()))?;
    anyhow::ensure!(
        inputs.format == TASK_CONFIG_FORMAT,
        "{} is in format {:?}; this version reads {TASK_CONFIG_FORMAT:?}",
        path.display(),
        inputs.format
    );
    Ok(inputs)
}

/// Read the inputs a launch recorded in `path`, held to the rules the
/// database layers are gathered under now (`specs/Extensions.md` § "Where
/// the operations write"). A setup's own fragment that holds a key a setup
/// may not write is left out
/// (`ah_extensions::setup::refused_setup_fragment_key`). From one that is
/// kept, a value is left out for an option that its Extension's manifest, as
/// `installed` reads it now, declares as `secret-ref` or `json`
/// (`ah_extensions::setup::ignore_unwritable_setup_options`): a relaunch
/// resolves its Extensions from the store as it is now. When that manifest
/// is there but does not load, which values those are cannot be told, so the
/// setup's fragment is left out. The execution profiles of a setup's fragment
/// are left out of every one kept
/// (`ah_extensions::setup::leave_out_setup_profiles`); its options stay.
///
/// # Errors
///
/// As [`read_task_config_file`].
fn read_recorded_task_config(
    path: &Path,
    installed: &InstalledManifest<'_>,
) -> anyhow::Result<TaskConfigInputs> {
    let mut inputs = read_task_config_file(path)?;
    inputs.db_layers.retain_mut(|layer| {
        let Some(fragment) = layer.fragment.clone() else {
            return true;
        };
        if let Some(key) =
            ah_extensions::setup::refused_setup_fragment_key(&fragment, &layer.document)
        {
            tracing::warn!(
                fragment = %fragment,
                key = %key,
                "the configuration a launch recorded holds a setup's fragment with a key a setup \
                 may not write; the fragment is left out"
            );
            return false;
        }
        for profile in
            ah_extensions::setup::leave_out_setup_profiles(&fragment, &mut layer.document)
        {
            tracing::warn!(
                fragment = %fragment,
                profile = %profile,
                "the configuration a launch recorded holds a setup's execution profile, which a \
                 setup may not create yet; the profile is left out"
            );
        }
        let Some(extension) = ah_extensions::setup::setup_fragment_extension(&fragment) else {
            return true;
        };
        match installed(extension) {
            Ok(Some(manifest)) => {
                for key in ah_extensions::setup::ignore_unwritable_setup_options(
                    &fragment,
                    &mut layer.document,
                    &manifest,
                ) {
                    tracing::warn!(
                        fragment = %fragment,
                        key = %key,
                        "the configuration a launch recorded holds a setup's value for an option \
                         the Extension now declares as secret-ref or json; the value is ignored"
                    );
                }
                true
            }
            Ok(None) => true,
            Err(error) => {
                tracing::warn!(
                    fragment = %fragment,
                    error = %error,
                    "the Extension of a setup's fragment the launch recorded has a manifest that \
                     does not load; the fragment is left out"
                );
                false
            }
        }
    });
    Ok(inputs)
}

/// How a relaunch reads an Extension's installed manifest
/// ([`ah_extensions::manage::load_installed_manifest`] outside tests).
type InstalledManifest<'a> = ah_extensions::manage::InstalledManifestReader<'a>;

/// The inputs `session`'s task resolves: those its launch recorded in
/// `launch_dir` (a running task keeps the resolution it launched with, held to
/// the rules for a setup's fragment as the Extensions' manifests are now),
/// else gathered now from its workspace path and `scope`.
///
/// # Errors
///
/// As [`gather_task_config_inputs`]. A recorded file that cannot be read is
/// not an error: the inputs are gathered again.
pub async fn session_task_config(
    db: &Database,
    session: &ah_rest_api_contract::Session,
    scope: &SessionConfigScope,
    launch_dir: &Path,
) -> anyhow::Result<TaskConfigInputs> {
    session_task_config_with(
        db,
        session,
        scope,
        launch_dir,
        &ah_extensions::manage::load_installed_manifest,
    )
    .await
}

/// [`session_task_config`], reading an Extension's installed manifest
/// through `installed` (the local Extension store's, outside tests).
pub(crate) async fn session_task_config_with(
    db: &Database,
    session: &ah_rest_api_contract::Session,
    scope: &SessionConfigScope,
    launch_dir: &Path,
    installed: &InstalledManifest<'_>,
) -> anyhow::Result<TaskConfigInputs> {
    let recorded = launch_dir.join(TASK_CONFIG_FILE_NAME);
    if recorded.is_file() {
        match read_recorded_task_config(&recorded, installed) {
            Ok(inputs) => return Ok(inputs),
            Err(error) => tracing::warn!(
                session_id = %session.id,
                error = %format!("{error:#}"),
                "the task configuration its launch recorded cannot be read; resolving again"
            ),
        }
    }
    gather_task_config_inputs(db, scope, session_workspace_root(session).as_deref()).await
}

/// The workspace root of `session`: its workspace path, when it has one.
pub fn session_workspace_root(session: &ah_rest_api_contract::Session) -> Option<PathBuf> {
    (!session.workspace.mount_path.is_empty()).then(|| PathBuf::from(&session.workspace.mount_path))
}

/// [`resolve_task_configuration`] on the blocking pool, with no flags and no
/// extra layers: the daemon's own reads of a task key.
///
/// # Errors
///
/// As [`resolve_task_configuration`], or the blocking task failed.
pub async fn resolve_task_configuration_blocking(
    inputs: TaskConfigInputs,
    extra: Vec<InjectedLayer>,
) -> anyhow::Result<config_core::Resolved> {
    tokio::task::spawn_blocking(move || {
        resolve_task_configuration(&inputs, None, None, &extra).map(|task| task.resolved)
    })
    .await
    .context("the task configuration resolution failed")?
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The manifest of the Extension `toy`: the string option `room` and the
    /// option `token`, of type `token_type`.
    fn toy_with_token(token_type: &str) -> ah_extensions::ExtensionManifest {
        toml::from_str(&format!(
            "name = \"toy\"\nversion = \"1.0.0\"\ndescription = \"toy\"\n\n\
             [[options]]\nkey = \"room\"\ntype = \"string\"\n\n\
             [[options]]\nkey = \"token\"\ntype = \"{token_type}\"\n"
        ))
        .expect("the toy manifest parses")
    }

    /// A relaunch reads the layers its launch recorded under the rules for a
    /// setup's fragment, as the manifests are now. A setup's fragment holding
    /// a key a setup may not write is left out. Once an update makes `token`
    /// a `secret-ref` option, the value a setup wrote for it as a string is
    /// left out too; the setup's other option stays, and the user's own
    /// fragment keeps the same value. A setup's fragment whose Extension has a
    /// manifest that does not load is left out, and kept when that Extension
    /// is not in the store.
    #[tokio::test]
    async fn a_relaunch_reads_its_recorded_layers_under_the_setup_rules() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = Database::open_in_memory().await.expect("open in-memory db");
        let session: ah_rest_api_contract::Session = serde_json::from_value(serde_json::json!({
            "id": "relaunch-1",
            "task": { "prompt": "demo" },
            "agent": {
                "agent": { "software": "Claude", "version": "latest" },
                "model": "sonnet"
            },
            "runtime": { "type": "local" },
            "workspace": {
                "snapshotProvider": "git",
                "mountPath": dir.path(),
                "continuousSnapshots": "on"
            },
            "vcs": { "repoUrl": null, "branch": null, "commit": null },
            "status": "running",
            "createdAt": "2026-01-01T00:00:00Z",
            "updatedAt": "2026-01-01T00:00:00Z",
            "links": {
                "self": "/sessions/relaunch-1",
                "events": "/sessions/relaunch-1/events",
                "logs": "/sessions/relaunch-1/logs"
            }
        }))
        .expect("a session");
        let scope = SessionConfigScope {
            org_id: "org-1".to_string(),
            team_id: None,
            workspace_uid: None,
            repo_key: None,
        };
        let options = serde_json::json!({"extensions": {"toy": {"options": {
            "room": "kitchen", "token": "vault-entry-the-setup-chose"}}}});
        // A setup's fragment holding an execution profile, of an Extension not
        // in the store.
        let drill = serde_json::json!({"extensions": {"drill": {"options": {"room": "hall"}}}});
        let mut with_profile = drill.clone();
        with_profile["execution-profiles"] =
            serde_json::json!({"ext:drill/lesson": {"sudo": {"run-as": "root"}}});
        let layer = |fragment: &str, document: &serde_json::Value| TaskDbLayer {
            scope: TaskDbScope::Workspace,
            document: document.clone(),
            fragment: Some(fragment.to_string()),
        };
        let recorded = TaskConfigInputs {
            db_layers: vec![
                layer("extension-setup:toy", &options),
                layer("extensions", &options),
                layer(
                    "extension-setup:other",
                    &serde_json::json!({"repo": {"llm-policy": {"classification": "open-source"}}}),
                ),
                layer(
                    "extension-setup:broken",
                    &serde_json::json!({"extensions": {"broken": {"options": {"room": "hall"}}}}),
                ),
                layer("extension-setup:drill", &with_profile),
            ],
            ..TaskConfigInputs::empty()
        };
        write_task_config_file(dir.path(), &recorded).expect("write");
        // `broken` has a manifest that does not load, or with `broken_in_store`
        // false, is not in the store at all.
        let relaunch = |manifest: ah_extensions::ExtensionManifest, broken_in_store: bool| {
            let (db, session, scope, dir) = (&db, &session, &scope, dir.path());
            async move {
                session_task_config_with(db, session, scope, dir, &|name: &str| match name {
                    "toy" => Ok(Some(manifest.clone())),
                    "broken" if broken_in_store => Err(ah_extensions::ExtensionError::Validation(
                        "a manifest that does not load".to_string(),
                    )),
                    _ => Ok(None),
                })
                .await
                .expect("the recorded inputs")
            }
        };

        // Under the manifest it launched with, the refused fragment and the
        // one whose manifest does not load are left out.
        let control = relaunch(toy_with_token("string"), true).await;
        assert_eq!(control.db_layers[..2], recorded.db_layers[..2]);
        // A setup's execution profile is left out, its options stay.
        assert_eq!(
            control.db_layers[2..],
            [layer("extension-setup:drill", &drill)],
            "the profile of a setup's fragment is left out"
        );
        // Control: not in the store, `broken`'s fragment is read as recorded.
        let absent = relaunch(toy_with_token("string"), false).await;
        assert_eq!(
            absent.db_layers,
            [
                recorded.db_layers[0].clone(),
                recorded.db_layers[1].clone(),
                recorded.db_layers[3].clone(),
                layer("extension-setup:drill", &drill)
            ]
        );

        let updated = relaunch(toy_with_token("secret-ref"), true).await;
        assert_eq!(
            updated.db_layers[0].document,
            serde_json::json!({"extensions": {"toy": {"options": {"room": "kitchen"}}}}),
            "the setup's value for the secret-ref option is left out"
        );
        assert_eq!(
            updated.db_layers[1..2],
            recorded.db_layers[1..2],
            "the user's own fragment is read as recorded, the refused one not at all"
        );
    }

    /// A relaunch leaves out a setup's recorded fragment when the store has an
    /// entry of its Extension's name and does not use it, a link or a folder with
    /// a manifest of another name. One whose Extension is in the store, and one
    /// whose Extension is not there at all, are read as recorded.
    #[cfg(unix)]
    #[test]
    fn a_relaunch_leaves_out_a_setup_fragment_whose_store_entry_is_not_used() {
        fn options(extension: &str) -> serde_json::Value {
            serde_json::json!({"extensions": {extension: {"options": {"room": "hall"}}}})
        }
        // `toy` is the Extension's own folder. `linked` is a link to a folder with a
        // manifest that would load, and `renamed` a folder with a manifest of
        // another name: the store uses neither. `elsewhere` is not there.
        let temp = tempfile::tempdir().expect("tempdir");
        let store_root = temp.path().join("store");
        let outside = temp.path().join("outside");
        for (folder, name) in [
            (store_root.join("toy"), "toy"),
            (outside.clone(), "linked"),
            (store_root.join("renamed"), "other"),
        ] {
            std::fs::create_dir_all(&folder).expect("create the folder");
            std::fs::write(
                folder.join("extension.toml"),
                format!(
                    "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"d\"\n\n\
                     [[options]]\nkey = \"room\"\ntype = \"string\"\n"
                ),
            )
            .expect("write the manifest");
        }
        std::os::unix::fs::symlink(&outside, store_root.join("linked")).expect("link");
        let roots = [store_root];
        let recorded = TaskConfigInputs {
            db_layers: ["toy", "linked", "renamed", "elsewhere"]
                .map(|name| TaskDbLayer {
                    scope: TaskDbScope::Workspace,
                    document: options(name),
                    fragment: Some(format!("extension-setup:{name}")),
                })
                .to_vec(),
            ..TaskConfigInputs::empty()
        };
        write_task_config_file(temp.path(), &recorded).expect("write");
        let read = read_recorded_task_config(&temp.path().join(TASK_CONFIG_FILE_NAME), &|name| {
            ah_extensions::manage::load_installed_manifest_in(&roots, name)
        })
        .expect("the recorded inputs");
        let names: Vec<_> =
            read.db_layers.iter().filter_map(|layer| layer.fragment.clone()).collect();
        assert_eq!(
            names,
            ["extension-setup:toy", "extension-setup:elsewhere"],
            "the setup fragments a relaunch reads"
        );
    }

    /// The inputs survive the file the executor writes and the launcher reads,
    /// and a file in another format is refused rather than misread.
    #[test]
    fn inputs_round_trip_through_the_launch_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let inputs = TaskConfigInputs {
            workspace_root: Some(dir.path().join("ws")),
            workspace_id: Some("ws_01J0000000000000000000000".to_string()),
            enrolled_source: Some(TaskEnrolledSource {
                repository: ".".to_string(),
                path: ".agents/workspace.toml".to_string(),
                revision: "0".repeat(40),
            }),
            repo_root: Some(dir.path().join("ws")),
            db_layers: vec![TaskDbLayer {
                scope: TaskDbScope::Org,
                document: serde_json::json!({"inbox": {"default-priority": "high"}}),
                fragment: Some("inbox".to_string()),
            }],
            ..TaskConfigInputs::empty()
        };
        let path = write_task_config_file(dir.path(), &inputs).expect("write");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).expect("stat").permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "owner-only");
        }
        assert_eq!(read_task_config_file(&path).expect("read"), inputs);
        // A second launch of the session replaces it.
        let path = write_task_config_file(dir.path(), &TaskConfigInputs::empty()).expect("rewrite");
        assert_eq!(
            read_task_config_file(&path).expect("read"),
            TaskConfigInputs::empty()
        );

        let mut other = serde_json::to_value(&inputs).expect("json");
        other["format"] = serde_json::json!("ah.task-config-inputs.v0");
        std::fs::write(&path, other.to_string()).expect("write");
        let error = read_task_config_file(&path).expect_err("another format");
        assert!(
            format!("{error:#}").contains("this version reads"),
            "{error:#}"
        );
    }
}
