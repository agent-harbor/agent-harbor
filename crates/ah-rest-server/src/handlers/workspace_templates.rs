// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `GET /api/v1/extensions?category=workspace-template`: the Workspace Template
//! catalog the WebUI **New Workspace** template picker renders
//! (`specs/Workspace-Templates.md` "WebUI Surface", milestone M6).
//!
//! The server lists the same Extensions `ah workspace templates list` does
//! (`LayeredExtensionStore::list_by_category`: installed Extensions first, a
//! built-in shadowed by an installed one of its name never appears) and
//! projects each manifest's `[workspace_template]` table onto the wire types of
//! `ah_rest_api_contract::org`. Values are the manifest's own: a
//! `${options.<key>}` reference stays as written so a client can preview an
//! override. Nothing is written and no workspace is touched; applying a
//! template is `ah workspace init --template`, which works on a checkout.
//!
//! Only the `workspace-template` category is served here. The wider
//! `GET /api/v1/extensions` listing of `specs/REST-Service/API.md` (enablement
//! state across scopes) is a separate surface that does not exist yet; asking
//! for it, or for another category, is a `400` that says so rather than an
//! empty list that would read as "no extensions".

use ah_extensions::builtin::{CategorizedExtension, ExtensionSource, InstalledWithBuiltins};
use ah_extensions::schema::{ExtraManifest, ExtraOption, OptionValue, WORKSPACE_TEMPLATE_CATEGORY};
use ah_org_context::AutonomyMode;
use ah_rest_api_contract::org::{
    ExtensionCatalogSource, OrgAutonomyMode, TemplateDirectoryNode, TemplateEscalationNode,
    TemplateOptionNode, TemplateRoleNode, TemplateScheduleNode, TemplateTriggerNode,
    WorkspaceTemplateCatalogResponse, WorkspaceTemplateExtension,
};
use axum::Json;
use axum::extract::Query;
use serde::Deserialize;

use crate::error::{ServerError, ServerResult};

/// Query of `GET /api/v1/extensions`.
#[derive(Debug, Default, Deserialize)]
pub struct ExtensionsQuery {
    /// The Extension category to list. Only `workspace-template` is served.
    pub category: Option<String>,
}

fn option_default(value: &OptionValue) -> String {
    value.as_interpolation_string()
}

fn option_node(option: &ExtraOption) -> TemplateOptionNode {
    TemplateOptionNode {
        key: option.key.clone(),
        option_type: option.option_type.token().to_string(),
        label: option.label.clone(),
        description: option.description.clone(),
        default: option.default.as_ref().map(option_default),
        enum_values: option.enum_values.clone(),
        required: option.required,
    }
}

/// The wire entry for a template Extension, or `None` when the manifest has no
/// `[workspace_template]` table (a category without the table is refused by
/// manifest validation, so this is a defence, not an expected branch).
pub fn template_extension(
    name: &str,
    manifest: &ExtraManifest,
    source: &ExtensionSource,
) -> Option<WorkspaceTemplateExtension> {
    let spec = manifest.workspace_template.as_ref()?;
    Some(WorkspaceTemplateExtension {
        name: name.to_string(),
        title: manifest.title.clone(),
        version: manifest.version.clone(),
        description: manifest.description.clone(),
        categories: manifest.categories.clone(),
        source: match source {
            ExtensionSource::Installed(_) => ExtensionCatalogSource::Installed,
            ExtensionSource::Builtin(_) => ExtensionCatalogSource::BuiltIn,
        },
        autonomy_mode: match spec.autonomy_mode {
            AutonomyMode::DepartmentOwner => OrgAutonomyMode::DepartmentOwner,
            AutonomyMode::ZeroHuman => OrgAutonomyMode::ZeroHuman,
        },
        enabled_practices: spec.enabled_practices.clone(),
        recommended_connectors: spec.recommended_connectors.clone(),
        options: manifest.options.iter().map(option_node).collect(),
        directories: spec
            .directories
            .iter()
            .map(|directory| TemplateDirectoryNode {
                path: directory.path.clone(),
                has_readme: directory.readme.is_some(),
            })
            .collect(),
        roles: spec
            .roles
            .iter()
            .map(|role| TemplateRoleNode {
                id: role.id.clone(),
                title: role.title.clone(),
                department: role.department.clone(),
                grants: role.grants.clone(),
                monthly_spend_usd: role.monthly_spend_usd.as_ref().map(option_default),
            })
            .collect(),
        escalation: spec
            .escalation
            .iter()
            .map(|(category, roles)| TemplateEscalationNode {
                category: category.clone(),
                roles: roles.clone(),
            })
            .collect(),
        schedules: spec
            .schedules
            .iter()
            .map(|schedule| TemplateScheduleNode {
                id: schedule.id.clone(),
                title: schedule.title.clone(),
                department: schedule.department.clone(),
                cron: schedule.cron.clone(),
                target: schedule.target.clone(),
                owner_role: schedule.owner_role.clone(),
            })
            .collect(),
        triggers: spec
            .triggers
            .iter()
            .map(|trigger| TemplateTriggerNode {
                id: trigger.id.clone(),
                title: trigger.title.clone(),
                source: trigger.source.clone(),
                mode: trigger.mode.clone(),
                target: trigger.target.clone(),
                owner_role: trigger.owner_role.clone(),
            })
            .collect(),
    })
}

/// The catalog of every workspace template reachable from `store`.
pub fn template_catalog(store: &InstalledWithBuiltins) -> WorkspaceTemplateCatalogResponse {
    let listing = store.layered().list_by_category(WORKSPACE_TEMPLATE_CATEGORY);
    let mut problems = listing.problems;
    let mut extensions = Vec::new();
    for CategorizedExtension {
        name,
        manifest,
        source,
    } in &listing.entries
    {
        match template_extension(name, manifest, source) {
            Some(entry) => extensions.push(entry),
            None => problems.push(format!(
                "Extension {name} carries the '{WORKSPACE_TEMPLATE_CATEGORY}' category but declares no [workspace_template]"
            )),
        }
    }
    WorkspaceTemplateCatalogResponse {
        extensions,
        problems,
    }
}

/// List the Extensions of one category. Only `category=workspace-template` is
/// served; see the module documentation.
#[utoipa::path(
    get,
    path = "/api/v1/extensions",
    params(("category" = String, Query, description = "The Extension category; only `workspace-template` is served")),
    responses(
        (status = 200, description = "The installed and built-in Workspace Templates", body = WorkspaceTemplateCatalogResponse),
        (status = 400, description = "No category, or a category other than `workspace-template`")
    ),
    tag = "extras"
)]
pub async fn list_extensions(
    Query(query): Query<ExtensionsQuery>,
) -> ServerResult<Json<WorkspaceTemplateCatalogResponse>> {
    match query.category.as_deref() {
        Some(WORKSPACE_TEMPLATE_CATEGORY) => {}
        Some(other) => {
            return Err(ServerError::BadRequest(format!(
                "category '{other}' is not served: only category={WORKSPACE_TEMPLATE_CATEGORY} is implemented"
            )));
        }
        None => {
            return Err(ServerError::BadRequest(format!(
                "the category query parameter is required: only category={WORKSPACE_TEMPLATE_CATEGORY} is implemented"
            )));
        }
    }
    // Discovering the built-ins reads the ah-lib chain: blocking work.
    let catalog = tokio::task::spawn_blocking(|| {
        let store = InstalledWithBuiltins::with_default_ah_lib(
            crate::ah_extras::store::extras_store_roots(),
        );
        template_catalog(&store)
    })
    .await
    .map_err(|error| {
        ServerError::Internal(format!("listing workspace templates failed: {error}"))
    })?;
    Ok(Json(catalog))
}
