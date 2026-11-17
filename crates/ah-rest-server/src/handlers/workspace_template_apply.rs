// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Server-side Workspace Template apply: the trust rules and the call into the
//! shared planner for `POST /api/v1/workspaces/{id}/template`
//! (`specs/Workspace-Templates.md` §"Server-Side Template Apply", milestone M7).
//!
//! The HTTP handler (`workspaces::apply_workspace_template`) authenticates the
//! caller, scopes the workspace to the caller's team and reads the pins of the
//! workspace's resolved configuration; this module decides **where on the host**
//! the template may be written and **what the caller may learn** from the
//! answer. It adds no planner of its own: planning and writing are
//! [`ah_workspace_template::plan_and_apply`], the function `ah workspace init
//! --template` runs, so the endpoint and the CLI cannot disagree.
//!
//! # Path trust
//!
//! The request carries no path. A catalog workspace has no host path of its own,
//! so the only checkout the server may write is the one **it hosts**: in a
//! single-user deployment, [`crate::config::ServerConfig::workspace_root`], and
//! only when the `ws_<ULID>` identity in that checkout's `.ah-workspace` is the
//! catalog workspace the caller addressed. Everything else fails closed:
//!
//! - a multi-tenant deployment hosts no checkouts;
//! - an unset `workspace_root` is not defaulted to the process's working
//!   directory (the legacy behaviour of other consumers), because that would let
//!   a catalog row select an arbitrary directory;
//! - a root that is missing, not a directory, or whose marker is absent, carries
//!   no identity, carries another identity, is unreadable or is a symlink that
//!   leaves the workspace is refused as "not hosted".
//!
//! The template step then applies the same symlink rules as the CLI to
//! `.agents`, `.agents/workspace.toml`, `.ah-workspace` and every template
//! directory, and the path of the root itself is canonicalized before use.
//!
//! # What the caller may learn
//!
//! The plan is returned as `ah workspace init --json` prints it, minus the host
//! paths: `root` and `configuration.path` are rewritten workspace-relative, and
//! every refusal message has the root path replaced by `<workspace>` before it is
//! sent (the full error is logged).

use std::path::{Path, PathBuf};

use ah_extensions::builtin::InstalledWithBuiltins;
use ah_rest_api_contract::org::{ApplyWorkspaceTemplateRequest, ApplyWorkspaceTemplateResponse};
use ah_workspace_template::{
    Anchor, PlanContext, TemplateRequest, UnavailableCredentialProbe, plan_and_apply,
    read_marker_identity,
};
use config_core::provenance::Provenance;
use config_core::workspace_file::WORKSPACE_FILE_PATH;

use crate::config::{DeploymentMode, ServerConfig};
use crate::error::{ServerError, ServerResult};

/// The directory of the checkout this server hosts for catalog workspace `uid`,
/// canonicalized, or a `409` saying the workspace is not hosted here.
///
/// See the module documentation ("Path trust") for every refusal. The reasons
/// name no host path.
pub(crate) fn hosted_workspace_root(config: &ServerConfig, uid: &str) -> ServerResult<PathBuf> {
    let not_hosted = |reason: &str| {
        ServerError::Conflict(format!(
            "workspace {uid} is not hosted by this server ({reason}); apply the template from \
             its checkout with `ah workspace init --template`"
        ))
    };
    if matches!(config.deployment_mode, DeploymentMode::MultiTenant) {
        return Err(not_hosted(
            "a multi-tenant deployment hosts no workspace checkouts",
        ));
    }
    let Some(configured) = config.workspace_root.as_deref() else {
        return Err(not_hosted(
            "the server has no hosted workspace root configured",
        ));
    };
    let root = std::fs::canonicalize(configured)
        .map_err(|_| not_hosted("the hosted workspace root does not exist"))?;
    if !root.is_dir() {
        return Err(not_hosted("the hosted workspace root is not a directory"));
    }
    match read_marker_identity(&root) {
        Ok(Some(identity)) if identity == uid => Ok(root),
        Ok(Some(_)) => Err(not_hosted(
            "the hosted checkout carries another workspace identity",
        )),
        Ok(None) => Err(not_hosted(
            "the hosted checkout has no workspace identity; enroll it with `ah workspace enroll`",
        )),
        Err(error) => {
            tracing::warn!(
                workspace = uid,
                error = %format!("{error:#}"),
                "the hosted workspace marker could not be trusted"
            );
            Err(not_hosted(
                "the hosted checkout's .ah-workspace is not trustworthy",
            ))
        }
    }
}

/// Replace every occurrence of `root` in `message` so a refusal never names a
/// host path.
fn without_host_path(message: &str, root: &Path) -> String {
    let needle = root.display().to_string();
    if needle.is_empty() {
        return message.to_string();
    }
    message.replace(&needle, "<workspace>")
}

/// Rewrite the host paths of a serialized `WorkspaceTemplatePlan` to
/// workspace-relative ones.
fn redact_plan(mut plan: serde_json::Value) -> serde_json::Value {
    if let Some(root) = plan.get_mut("root") {
        *root = serde_json::Value::String(".".into());
    }
    if let Some(path) = plan.pointer_mut("/configuration/path") {
        *path = serde_json::Value::String(WORKSPACE_FILE_PATH.into());
    }
    plan
}

/// Plan and, unless the request is a dry run, apply the template to the hosted
/// checkout at `root`. Blocking (it reads the ah-lib chain and the disk): call
/// it from `spawn_blocking`.
///
/// `pins` are those of the workspace's resolved database configuration, so a key
/// an admin enforced at the organization or team layer is refused here exactly
/// as `ah config set` refuses it.
pub(crate) fn apply_hosted_template(
    root: &Path,
    request: &ApplyWorkspaceTemplateRequest,
    pins: &Provenance,
    store: &InstalledWithBuiltins,
) -> ServerResult<ApplyWorkspaceTemplateResponse> {
    // The same `KEY=VALUE` strings `--set` takes, so the planner's parsing and
    // validation is the CLI's. A key holding `=` would be split in the wrong
    // place, so it is refused here rather than silently re-keyed.
    if let Some(bad) = request.overrides.keys().find(|key| key.is_empty() || key.contains('=')) {
        return Err(ServerError::BadRequest(format!(
            "override key {bad:?} must be non-empty and must not contain '='"
        )));
    }
    let template_request = TemplateRequest {
        template: request.template.clone(),
        overrides: request.overrides.iter().map(|(key, value)| format!("{key}={value}")).collect(),
        connectors: request.connectors.clone(),
        name: None,
    };
    let context = PlanContext {
        store,
        credentials: &UnavailableCredentialProbe,
        pins,
    };
    // The hosted checkout must already exist: this path never creates the root.
    let (plan, applied) = plan_and_apply(
        &context,
        root,
        &template_request,
        request.dry_run,
        Anchor::MustExist,
    )
    .map_err(|error| {
        tracing::warn!(error = %format!("{error:#}"), "workspace template apply refused");
        ServerError::UnprocessableEntity(without_host_path(&format!("{error:#}"), root))
    })?;
    let plan = serde_json::to_value(&plan)
        .map_err(|error| ServerError::Internal(format!("cannot serialize the plan: {error}")))?;
    let applied = applied
        .map(|report| serde_json::to_value(&report))
        .transpose()
        .map_err(|error| ServerError::Internal(format!("cannot serialize the report: {error}")))?;
    Ok(ApplyWorkspaceTemplateResponse {
        dry_run: request.dry_run,
        plan: redact_plan(plan),
        applied,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_core::workspace::{WorkspaceConfig, WorkspaceUid, write_workspace_config};

    fn marker(root: &Path, id: Option<&WorkspaceUid>) {
        let config = WorkspaceConfig {
            id: id.cloned(),
            ..WorkspaceConfig::default()
        };
        write_workspace_config(root, &config).expect("write marker");
    }

    fn config_with(root: Option<&Path>, mode: DeploymentMode) -> ServerConfig {
        ServerConfig {
            workspace_root: root.map(Path::to_path_buf),
            deployment_mode: mode,
            ..Default::default()
        }
    }

    fn refusal(result: ServerResult<PathBuf>) -> String {
        match result {
            Err(ServerError::Conflict(message)) => message,
            other => panic!("expected a not-hosted conflict, got {other:?}"),
        }
    }

    /// Every way a catalog identity can fail to select the hosted checkout is a
    /// `409`, and only a root whose marker carries exactly that identity is
    /// returned (canonicalized).
    #[test]
    fn only_a_checkout_carrying_the_identity_is_hosted() {
        let uid = WorkspaceUid::generate();
        let other = WorkspaceUid::generate();
        let dir = tempfile::tempdir().unwrap();

        // Unset root: not defaulted to the working directory.
        let message = refusal(hosted_workspace_root(
            &config_with(None, DeploymentMode::SingleUser),
            uid.as_str(),
        ));
        assert!(
            message.contains("no hosted workspace root configured"),
            "{message}"
        );

        // A multi-tenant deployment hosts nothing, even for a matching marker.
        marker(dir.path(), Some(&uid));
        let message = refusal(hosted_workspace_root(
            &config_with(Some(dir.path()), DeploymentMode::MultiTenant),
            uid.as_str(),
        ));
        assert!(message.contains("multi-tenant"), "{message}");

        // A root that does not exist.
        let missing = dir.path().join("missing");
        let message = refusal(hosted_workspace_root(
            &config_with(Some(&missing), DeploymentMode::SingleUser),
            uid.as_str(),
        ));
        assert!(message.contains("does not exist"), "{message}");

        let single = config_with(Some(dir.path()), DeploymentMode::SingleUser);
        // Another identity, no identity, an invalid marker.
        let message = refusal(hosted_workspace_root(&single, other.as_str()));
        assert!(message.contains("another workspace identity"), "{message}");
        marker(dir.path(), None);
        let message = refusal(hosted_workspace_root(&single, uid.as_str()));
        assert!(message.contains("no workspace identity"), "{message}");
        std::fs::write(dir.path().join(".ah-workspace"), "id = [not toml").unwrap();
        let message = refusal(hosted_workspace_root(&single, uid.as_str()));
        assert!(message.contains("not trustworthy"), "{message}");

        // The matching marker selects the canonical root.
        marker(dir.path(), None);
        std::fs::remove_file(dir.path().join(".ah-workspace")).unwrap();
        marker(dir.path(), Some(&uid));
        let root = hosted_workspace_root(&single, uid.as_str()).expect("hosted");
        assert_eq!(root, std::fs::canonicalize(dir.path()).unwrap());

        // No refusal names a host path.
        let message = refusal(hosted_workspace_root(&single, other.as_str()));
        assert!(!message.contains(dir.path().to_str().unwrap()), "{message}");
    }

    /// A marker that is a symlink leaving the workspace cannot lend its identity.
    #[cfg(unix)]
    #[test]
    fn a_symlinked_marker_is_not_hosted() {
        let uid = WorkspaceUid::generate();
        let cell = tempfile::tempdir().unwrap();
        let hosted = cell.path().join("hosted");
        let elsewhere = cell.path().join("elsewhere");
        std::fs::create_dir_all(&hosted).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        marker(&elsewhere, Some(&uid));
        std::os::unix::fs::symlink(
            elsewhere.join(".ah-workspace"),
            hosted.join(".ah-workspace"),
        )
        .unwrap();
        let message = refusal(hosted_workspace_root(
            &config_with(Some(&hosted), DeploymentMode::SingleUser),
            uid.as_str(),
        ));
        assert!(message.contains("not trustworthy"), "{message}");
    }

    /// An override key holding `=` would be re-keyed by `KEY=VALUE` splitting.
    #[test]
    fn override_keys_that_would_be_split_wrongly_are_refused() {
        let store = InstalledWithBuiltins::with_default_ah_lib(Vec::new());
        let request = ApplyWorkspaceTemplateRequest {
            template: "solo-full-company".into(),
            overrides: [("a=b".to_string(), "c".to_string())].into(),
            connectors: Vec::new(),
            dry_run: true,
        };
        let error = apply_hosted_template(
            Path::new("/nonexistent"),
            &request,
            &Provenance::default(),
            &store,
        )
        .expect_err("refused");
        assert!(matches!(error, ServerError::BadRequest(_)), "{error:?}");
    }

    /// The redaction rewrites exactly the two host paths a plan carries and
    /// leaves everything else alone.
    #[test]
    fn redact_plan_makes_the_two_host_paths_relative() {
        let plan = serde_json::json!({
            "root": "/srv/hosted/ws",
            "configuration": { "path": "/srv/hosted/ws/.agents/workspace.toml", "exists": true },
            "hints": ["keep me"],
        });
        let redacted = redact_plan(plan);
        assert_eq!(redacted["root"], ".");
        assert_eq!(redacted["configuration"]["path"], ".agents/workspace.toml");
        assert_eq!(redacted["configuration"]["exists"], true);
        assert_eq!(redacted["hints"][0], "keep me");
    }

    /// A refusal that quotes the root has it replaced.
    #[test]
    fn refusals_do_not_name_the_host_path() {
        let root = Path::new("/srv/hosted/ws");
        let message = without_host_path("/srv/hosted/ws/.agents is a symlink", root);
        assert_eq!(message, "<workspace>/.agents is a symlink");
    }
}
