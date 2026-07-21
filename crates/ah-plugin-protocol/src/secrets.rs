// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `secrets` capability: named secret access from the host secret store,
//! granted at install and denied without the grant (X2).
//!
//! Secrets are held by the host and handed to a plugin **only** when its manifest
//! declared, and its install granted, that named secret (Plugin-Framework.md
//! §"Host Capabilities" / §"Credential isolation"). A plugin without the grant
//! cannot read the secret even if it knows the name — the broker denies the call
//! at the capability boundary. Secrets are also tenant-scoped, so one tenant's
//! `github_token` is never handed to another tenant's plugin.

use crate::capabilities::{CallContext, Capability, CapabilityBroker, CapabilityError, TenantId};
use std::collections::BTreeMap;

/// The host secret store. Secrets are keyed by `(tenant, name)` so a secret is
/// never shared across tenants; the grant check gates *which* plugin may read it.
#[derive(Debug, Default, Clone)]
pub struct SecretStore {
    secrets: BTreeMap<(TenantId, String), String>,
}

impl SecretStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Store a named secret for a tenant.
    pub fn set(&mut self, tenant: TenantId, name: impl Into<String>, value: impl Into<String>) {
        self.secrets.insert((tenant, name.into()), value.into());
    }

    /// Read a named secret on behalf of a plugin. Denied with
    /// [`CapabilityError::NotGranted`] unless the plugin's install granted this
    /// exact secret name; `Ok(None)` when granted but the secret is unset.
    pub fn get(
        &self,
        broker: &CapabilityBroker,
        ctx: &CallContext,
        name: &str,
    ) -> Result<Option<&str>, CapabilityError> {
        broker.authorize(ctx, &Capability::Secret(name.to_string()))?;
        // `authorize` denies a shared context every tenant-scoped capability, so a
        // context that reaches here always carries a tenant. Secrets are inherently
        // tenant-scoped — there is no shared secret store.
        let Some(tenant) = ctx.tenant() else {
            return Ok(None);
        };
        Ok(self.secrets.get(&(tenant.clone(), name.to_string())).map(String::as_str))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn granted_secret_reads_denied_without_grant() {
        let mut broker = CapabilityBroker::new();
        broker.install_from_manifest(
            TenantId::new("t1"),
            "github",
            &json!({ "secrets": ["github_token"] }),
        );
        broker.install_from_manifest(TenantId::new("t1"), "nosecrets", &json!({}));

        let mut store = SecretStore::new();
        store.set(TenantId::new("t1"), "github_token", "ghp_xxx");

        let ok = CallContext::new(TenantId::new("t1"), "github");
        assert_eq!(
            store.get(&broker, &ok, "github_token").unwrap(),
            Some("ghp_xxx")
        );

        let denied = CallContext::new(TenantId::new("t1"), "nosecrets");
        assert!(store.get(&broker, &denied, "github_token").is_err());
    }
}
