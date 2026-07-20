// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared- vs tenant-tier **state partitioning** (X9b — the hybrid multi-tenant
//! execution/state model, `Plugin-Framework.md` §"Shared and Tenant Tiers").
//!
//! The X2 capability stores ([`crate::secrets`], [`crate::timeseries`],
//! [`crate::host_data`]) hold **tenant-tier** state, keyed by `(tenant, plugin,
//! …)`. This module adds the complementary **shared tier**: a plugin-namespaced
//! key/value store partitioned by [`StateNamespace`], so that
//!
//! - a **shared-scope** contribution/service runs **once** (in a shared execution
//!   with no tenant) and writes its output under [`StateNamespace::Shared`], where
//!   it is common to — and reusable by — every tenant; and
//! - a **tenant-scope** contribution runs per tenant and writes under
//!   [`StateNamespace::Tenant`], where tenant A's state is structurally invisible
//!   to tenant B (the isolation is in the key, not a filter that could be
//!   forgotten — the same property X2 established).
//!
//! The namespace is derived from the [`CallContext`] ([`CallContext::namespace`]),
//! so a shared context can only ever address the shared namespace and a tenant
//! context its own tenant namespace: there is no way for one to name the other's
//! key.

use crate::capabilities::{CallContext, PluginId, StateNamespace, TenantId};
use serde_json::Value;
use std::collections::BTreeMap;

/// The key a shared/tenant state entry is stored under: `(namespace, plugin, key)`.
type StateKey = (StateNamespace, PluginId, String);

/// A host-owned, tier-partitioned key/value store for plugin state.
///
/// This is the state home for the shared/tenant execution model: shared-tier work
/// writes under the one [`StateNamespace::Shared`] partition; tenant-tier work
/// writes under its own [`StateNamespace::Tenant`] partition. Reads see the
/// caller's own namespace and — for a tenant caller — may fall back to the shared
/// namespace **read-only** (a tenant sees its own state layered over the common
/// shared state; it can never write the shared partition through a tenant
/// context).
#[derive(Debug, Default, Clone)]
pub struct HostStateStore {
    entries: BTreeMap<StateKey, Value>,
}

impl HostStateStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Write `value` under the caller's namespace (shared for a shared context,
    /// the bound tenant for a tenant context) for `(plugin, key)`.
    ///
    /// A shared context can only ever write the shared partition; a tenant context
    /// only ever its own tenant partition — the target partition is the context's,
    /// never a parameter, so a write can never land in another tenant's state.
    pub fn write(&mut self, ctx: &CallContext, key: impl Into<String>, value: Value) {
        self.entries.insert((ctx.namespace(), ctx.plugin.clone(), key.into()), value);
    }

    /// Read `(plugin, key)` from the caller's **own** namespace only (no shared
    /// fallback). A tenant context sees only its own tenant's state; a shared
    /// context sees only the shared state.
    pub fn read_own(&self, ctx: &CallContext, key: &str) -> Option<&Value> {
        self.entries.get(&(ctx.namespace(), ctx.plugin.clone(), key.to_string()))
    }

    /// Read `(plugin, key)` with tenant-over-shared layering: the caller's own
    /// namespace first, then — for a tenant context — the common shared namespace
    /// as a read-only fallback. A shared context reads only shared state.
    ///
    /// This is what lets a tenant tier *consume* the shared tier's one-time
    /// computation (e.g. a forge's public-metadata cache) without ever being able
    /// to write it or to read another tenant's private state.
    pub fn read(&self, ctx: &CallContext, key: &str) -> Option<&Value> {
        if let Some(own) = self.read_own(ctx, key) {
            return Some(own);
        }
        if ctx.tenant().is_some() {
            // Tenant caller: fall back to the common shared partition (read-only).
            return self.read_shared(&ctx.plugin, key);
        }
        None
    }

    /// Read `(plugin, key)` directly from the shared namespace, regardless of the
    /// caller. Any tenant can read shared-tier output this way.
    pub fn read_shared(&self, plugin: &str, key: &str) -> Option<&Value> {
        self.entries.get(&(StateNamespace::Shared, plugin.to_string(), key.to_string()))
    }

    /// Read `(plugin, key)` from a specific tenant's namespace (diagnostics/tests).
    pub fn read_tenant(&self, tenant: &TenantId, plugin: &str, key: &str) -> Option<&Value> {
        self.entries.get(&(
            StateNamespace::Tenant(tenant.clone()),
            plugin.to_string(),
            key.to_string(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn shared_write_is_common_tenant_writes_are_isolated() {
        let mut store = HostStateStore::new();

        // Shared tier writes once, with no tenant.
        let shared = CallContext::shared("forge");
        store.write(&shared, "public_meta", json!({ "stars": 42 }));

        // Two tenants each write their own tenant-tier state under the same key.
        let a = CallContext::new(TenantId::new("a"), "forge");
        let b = CallContext::new(TenantId::new("b"), "forge");
        store.write(&a, "private_note", json!("a-secret"));
        store.write(&b, "private_note", json!("b-secret"));

        // Shared output is visible to every tenant (tenant-over-shared layering).
        assert_eq!(store.read(&a, "public_meta"), Some(&json!({ "stars": 42 })));
        assert_eq!(store.read(&b, "public_meta"), Some(&json!({ "stars": 42 })));
        assert_eq!(
            store.read(&shared, "public_meta"),
            Some(&json!({ "stars": 42 }))
        );

        // Tenant state is isolated: A's note is invisible to B and vice versa.
        assert_eq!(store.read_own(&a, "private_note"), Some(&json!("a-secret")));
        assert_eq!(store.read_own(&b, "private_note"), Some(&json!("b-secret")));
        assert_eq!(
            store.read_tenant(&TenantId::new("a"), "forge", "private_note"),
            Some(&json!("a-secret"))
        );
        // B cannot see A's private note via any read path.
        assert_ne!(store.read(&b, "private_note"), Some(&json!("a-secret")));

        // A shared context sees only shared state — never any tenant's.
        assert_eq!(store.read(&shared, "private_note"), None);
    }
}
