// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The grants the core checks a hosted plugin's intent against
//! (`specs/Intents.md` § Capabilities, "Whose grant"; M9d).
//!
//! A plugin is linked to the Extension the plugin's organization installed it
//! with: the organization's install record names the plugin's `ah-plugin.json`
//! id ([`ah_extensions::ui_plugin_link`]). The grant is that Extension's
//! effective grant, projected by the runtime grant broker over the
//! organization's owner grants record (the owner layer) and its `extensions`
//! configuration fragment (the administrator ceiling), both read when the
//! intent arrives, so an approval revoked a moment ago refuses the next intent.

use std::sync::Arc;

use ah_extensions::capability::{CapabilityAccess, PartType};
use ah_extensions::update_policy::PartKey;
use ah_extensions::{
    GrantLayer, GrantState, RuntimeGrantBroker, RuntimeGrantError, RuntimeSupport,
};
use ah_local_db::Database;
use config_core::Scope;
use serde_json::Value as J;

use crate::plugin_frames::DEFAULT_TENANT;
use crate::plugin_frames::plugin_frame_hub;
use crate::plugin_intents::{IntentGrants, LinkedExtension};

/// One tenant's grant state, read once for one intent.
pub struct TenantIntentGrants {
    owner: J,
    admin: J,
}

impl TenantIntentGrants {
    /// Read the grant state of the organization a plugin `tenant` acts for.
    pub async fn load(db: &Database, tenant: &str) -> Result<Self, String> {
        let org = crate::plugin_sessions::org_of_tenant(tenant);
        let owner = crate::extension_install::owner_document(db, org)
            .await
            .map_err(|error| error.to_string())?;
        let admin = crate::extension_install::admin_document(db, org)
            .await
            .map_err(|error| error.to_string())?;
        Ok(Self { owner, admin })
    }

    /// Grant state built from documents, for tests.
    pub fn from_documents(owner: J, admin: J) -> Self {
        Self { owner, admin }
    }
}

/// The broker's view of one tenant: its two documents, and a runtime that
/// confines exactly the one use being decided. The core itself brokers every
/// intent, so it can confine any intent atom of a UI plugin part.
struct DocumentState<'a> {
    owner: &'a J,
    admin: &'a J,
    runtime: RuntimeSupport,
}

impl GrantState for DocumentState<'_> {
    fn owner_fragment(&self) -> Result<J, RuntimeGrantError> {
        Ok(self.owner.clone())
    }

    fn admin_fragment(&self) -> Result<J, RuntimeGrantError> {
        Ok(self.admin.clone())
    }

    fn runtime_support(&self) -> Result<RuntimeSupport, RuntimeGrantError> {
        Ok(self.runtime.clone())
    }

    fn owner_layer(&self) -> GrantLayer {
        GrantLayer::OrgOwnerRecord
    }

    fn admin_layer(&self) -> GrantLayer {
        GrantLayer::Config(Scope::DbOrg)
    }
}

impl IntentGrants for TenantIntentGrants {
    fn extension_of(&self, _tenant: &str, plugin: &str) -> Option<LinkedExtension> {
        ah_extensions::ui_plugin_link(&self.owner, plugin).map(|link| LinkedExtension {
            extension: link.extension,
            part_id: link.part_id,
            publisher: link.publisher,
        })
    }

    fn authorize(&self, linked: &LinkedExtension, access: &CapabilityAccess) -> Result<(), String> {
        let part = PartKey {
            part_type: PartType::UiPlugin,
            part_id: linked.part_id.clone(),
        };
        // The part's recorded row names every atom the install resolved for
        // it, required ones included; the core confines all of them for a UI
        // plugin. Declaring only the one use would leave a required atom
        // unconfinable and the part blocked.
        let row =
            &self.owner["extensions"][&linked.extension]["parts"]["ui-plugin"][&linked.part_id];
        let recorded = ["effective", "required", "missing-required"]
            .iter()
            .flat_map(|key| row.get(*key).and_then(J::as_array).cloned().unwrap_or_default())
            .filter_map(|atom| serde_json::from_value::<CapabilityAccess>(atom).ok());
        let broker = RuntimeGrantBroker::new(DocumentState {
            owner: &self.owner,
            admin: &self.admin,
            runtime: RuntimeSupport::none().declare(part.clone(), recorded.chain([access.clone()])),
        });
        broker
            .authorize(&linked.extension, &part, access)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn viewer_session(&self, tenant: &str, plugin: &str, viewer: &str) -> Option<String> {
        let widget = format!("{plugin}:");
        plugin_frame_hub()
            .kept_opens()
            .into_iter()
            .find(|open| {
                open.viewer == viewer
                    && open.contribution_id.starts_with(&widget)
                    && open.tenant.as_deref().unwrap_or(DEFAULT_TENANT) == tenant
            })
            .map(|open| open.session)
    }
}

/// Decide one `intent/run` with the grant state of its tenant, read from
/// `db` when the server has one registered; without it nothing is linked.
pub async fn decide_with_grants(
    db: Option<Arc<Database>>,
    scope: Option<&str>,
    tenant: Option<&str>,
    params: &J,
) -> crate::plugin_intents::IntentLine {
    let grants = match (db, tenant) {
        (Some(db), Some(tenant)) if scope != Some("shared") => {
            match TenantIntentGrants::load(&db, tenant).await {
                Ok(grants) => Some(grants),
                Err(error) => {
                    tracing::warn!(%error, tenant, "intent grants unreadable; refusing");
                    None
                }
            }
        }
        _ => None,
    };
    match &grants {
        Some(grants) => crate::plugin_intents::decide(scope, tenant, params, grants),
        None => {
            crate::plugin_intents::decide(scope, tenant, params, &crate::plugin_intents::NoLinks)
        }
    }
}
