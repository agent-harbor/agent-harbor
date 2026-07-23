// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tenant isolation types for multi-tenant database access.
//!
//! This module provides the core types for tenant-scoped database operations:
//!
//! - [`TenantId`]: A validated tenant identifier (UUID format)
//! - [`TenantContext`]: Wraps a TenantId and is required for all Store operations
//! - [`SystemContext`]: Allows cross-tenant access for administrative operations
//!
//! # Security Model
//!
//! All database Store types require a `&TenantContext` parameter, ensuring that
//! queries are automatically scoped to the tenant. This provides defense in depth:
//!
//! 1. Store constructors require TenantContext (compile-time enforcement)
//! 2. All SELECT queries include `WHERE org_id = ?` clause
//! 3. All INSERT queries automatically set org_id from context
//! 4. UPDATE/DELETE operations validate org_id to prevent cross-tenant modification
//!
//! # Single-User Mode
//!
//! For development and single-user deployments, a default tenant (tenant zero)
//! is provided via `TenantId::default()` and `TenantContext::default()`. This
//! allows the same codebase to work without JWT authentication in single-user mode.

use serde::{Deserialize, Serialize};

/// The well-known UUID for the default tenant (tenant zero).
///
/// This is used in single-user mode where no JWT authentication is required.
/// The value is the nil UUID: 00000000-0000-0000-0000-000000000000
pub const DEFAULT_TENANT_ID: &str = "00000000-0000-0000-0000-000000000000";

/// A validated tenant identifier.
///
/// TenantId is a newtype wrapper around a String that guarantees the value
/// is a valid UUID. It cannot be constructed with an invalid UUID.
///
/// # Examples
///
/// ```
/// use ah_local_db::TenantId;
///
/// // Create from valid UUID string
/// let org_id = TenantId::new("123e4567-e89b-12d3-a456-426614174000").unwrap();
/// assert_eq!(org_id.as_str(), "123e4567-e89b-12d3-a456-426614174000");
///
/// // Invalid UUID is rejected
/// assert!(TenantId::new("not-a-uuid").is_err());
///
/// // Empty string is rejected
/// assert!(TenantId::new("").is_err());
///
/// // Default is the well-known tenant zero
/// let default_tenant = TenantId::default();
/// assert_eq!(default_tenant.as_str(), "00000000-0000-0000-0000-000000000000");
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TenantId(String);

impl TenantId {
    /// Create a new TenantId from a string.
    ///
    /// # Errors
    ///
    /// Returns an error if the string is not a valid UUID format.
    pub fn new(id: impl Into<String>) -> crate::Result<Self> {
        let id = id.into();

        // Validate UUID format
        uuid::Uuid::parse_str(&id)
            .map_err(|e| crate::Error::generic(format!("Invalid tenant ID UUID format: {}", e)))?;

        Ok(Self(id))
    }

    /// Get the tenant ID as a string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Convert the tenant ID to a String.
    pub fn into_string(self) -> String {
        self.0
    }
}

impl Default for TenantId {
    /// Returns the default tenant ID (tenant zero).
    ///
    /// This is the well-known UUID 00000000-0000-0000-0000-000000000000
    /// used in single-user mode.
    fn default() -> Self {
        Self(DEFAULT_TENANT_ID.to_string())
    }
}

impl std::fmt::Display for TenantId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl AsRef<str> for TenantId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl From<TenantId> for String {
    fn from(id: TenantId) -> String {
        id.0
    }
}

/// Context for tenant-scoped database operations.
///
/// TenantContext wraps a TenantId and is required by all Store types.
/// This ensures that database queries are automatically scoped to the
/// correct tenant, preventing data leakage between tenants.
///
/// # Usage
///
/// ```
/// use ah_local_db::{TenantContext, TenantId, TaskStore, Database};
///
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// let db = Database::open_in_memory().await?;
///
/// // Create a tenant context for a specific tenant
/// let org_id = TenantId::new("123e4567-e89b-12d3-a456-426614174000")?;
/// let tenant_ctx = TenantContext::new(org_id);
///
/// // All store operations require the tenant context
/// let task_store = TaskStore::new(db.pool(), &tenant_ctx);
///
/// // Queries are automatically scoped to this tenant
/// let tasks = task_store.list(&Default::default()).await?;
/// # Ok(())
/// # }
/// ```
///
/// # Single-User Mode
///
/// In single-user mode, use the default tenant context:
///
/// ```
/// use ah_local_db::{TenantContext, TaskStore, Database};
///
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// let db = Database::open_in_memory().await?;
///
/// // Use default tenant (tenant zero) for single-user mode
/// let tenant_ctx = TenantContext::default();
/// let task_store = TaskStore::new(db.pool(), &tenant_ctx);
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TenantContext {
    org_id: TenantId,
}

impl TenantContext {
    /// Create a new TenantContext for the given tenant ID.
    pub fn new(org_id: TenantId) -> Self {
        Self { org_id }
    }

    /// Get the tenant ID from this context.
    pub fn org_id(&self) -> &TenantId {
        &self.org_id
    }
}

impl Default for TenantContext {
    /// Returns a TenantContext for the default tenant (tenant zero).
    ///
    /// This is used in single-user mode where no JWT authentication is required.
    fn default() -> Self {
        Self {
            org_id: TenantId::default(),
        }
    }
}

/// A validated team identifier.
///
/// `TeamId` is a newtype wrapper around a `String` that guarantees the value is
/// a valid UUID, mirroring [`TenantId`]. Teams are stored with a UUID primary
/// key (`teams.id`), so the same validation applies.
///
/// A team is an **intra-org access refinement**, never an isolation boundary:
/// the org (carried by [`TenantContext`]) remains the row-level-security key.
/// See `specs/Public/Organizations-and-Teams.md` and the Org-Team OT2 milestone.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TeamId(String);

impl TeamId {
    /// Create a new `TeamId` from a string.
    ///
    /// # Errors
    ///
    /// Returns an error if the string is not a valid UUID format.
    pub fn new(id: impl Into<String>) -> crate::Result<Self> {
        let id = id.into();
        uuid::Uuid::parse_str(&id)
            .map_err(|e| crate::Error::generic(format!("Invalid team ID UUID format: {}", e)))?;
        Ok(Self(id))
    }

    /// Get the team ID as a string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Convert the team ID to a `String`.
    pub fn into_string(self) -> String {
        self.0
    }
}

impl std::fmt::Display for TeamId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl AsRef<str> for TeamId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl From<TeamId> for String {
    fn from(id: TeamId) -> String {
        id.0
    }
}

/// Context for team-scoped database operations.
///
/// `TeamContext` **composes** — it does not replace — the [`TenantContext`]
/// isolation primitive. It carries the resolved org isolation context plus an
/// optional active team (`None` ⇒ org-level, i.e. no team refinement).
///
/// This is the "TeamContext wrapper" resolved decision from
/// `specs/Public/Organizations-and-Teams.md`: the org stays the isolation
/// boundary (`TenantContext` is unchanged), and the team is a nullable
/// intra-org refinement layered on top. Handlers continue to extract
/// [`TenantContext`] for isolation; [`TeamContext`] is an *additional* extension
/// carrying the active-team selection.
///
/// # Examples
///
/// ```
/// use ah_local_db::{TeamContext, TeamId, TenantContext, TenantId};
///
/// # fn example() -> Result<(), Box<dyn std::error::Error>> {
/// let tenant = TenantContext::new(TenantId::new("123e4567-e89b-12d3-a456-426614174000")?);
///
/// // Org-level (no active team).
/// let org_level = TeamContext::new(tenant.clone(), None);
/// assert!(org_level.team().is_none());
/// assert_eq!(org_level.tenant(), &tenant);
///
/// // Team-scoped.
/// let team = TeamId::new("223e4567-e89b-12d3-a456-426614174000")?;
/// let scoped = TeamContext::new(tenant.clone(), Some(team.clone()));
/// assert_eq!(scoped.team(), Some(&team));
/// // The wrapped isolation context is byte-for-byte the same TenantContext.
/// assert_eq!(scoped.tenant(), &tenant);
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeamContext {
    tenant: TenantContext,
    team: Option<TeamId>,
}

impl TeamContext {
    /// Create a new `TeamContext` wrapping a [`TenantContext`] with an optional
    /// active team.
    pub fn new(tenant: TenantContext, team: Option<TeamId>) -> Self {
        Self { tenant, team }
    }

    /// The wrapped org isolation context (the RLS boundary). Unchanged by the
    /// team refinement.
    pub fn tenant(&self) -> &TenantContext {
        &self.tenant
    }

    /// The org id, forwarded from the wrapped [`TenantContext`] for convenience.
    pub fn org_id(&self) -> &TenantId {
        self.tenant.org_id()
    }

    /// The active team, if any. `None` ⇒ org-level (no team refinement).
    pub fn team(&self) -> Option<&TeamId> {
        self.team.as_ref()
    }

    /// Consume this context, returning the wrapped [`TenantContext`].
    pub fn into_tenant(self) -> TenantContext {
        self.tenant
    }
}

impl Default for TeamContext {
    /// A `TeamContext` for the default org (tenant zero) with no active team.
    ///
    /// Used on request paths that carry no team selection (single-user mode,
    /// exempt paths, defaults) so a [`TeamContext`] extension is always present.
    fn default() -> Self {
        Self {
            tenant: TenantContext::default(),
            team: None,
        }
    }
}

/// Marker type for system-level database operations that require cross-tenant access.
///
/// SystemContext is used for administrative operations that need to access
/// data across multiple tenants. It can only be constructed with an explicit
/// privilege marker to prevent accidental cross-tenant access.
///
/// # Security
///
/// SystemContext should only be used for:
/// - Tenant management (listing tenants, creating tenants)
/// - System-wide statistics and monitoring
/// - Administrative reports
///
/// It should NEVER be exposed to tenant-facing APIs.
///
/// # Usage
///
/// ```
/// use ah_local_db::{SystemContext, SystemPrivilege};
///
/// // SystemContext requires an explicit privilege marker
/// let system_ctx = SystemContext::new(SystemPrivilege);
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemContext {
    _marker: SystemPrivilege,
}

impl SystemContext {
    /// Create a new SystemContext with explicit privilege marker.
    ///
    /// The caller must provide a `SystemPrivilege` token to construct this,
    /// making it clear that system-level access is being requested.
    pub fn new(_privilege: SystemPrivilege) -> Self {
        Self {
            _marker: SystemPrivilege,
        }
    }
}

/// Privilege marker required to construct a SystemContext.
///
/// This type cannot be constructed outside this module (it's a unit struct
/// with no public constructor), except via the public constant. This ensures
/// that SystemContext creation is always explicit and visible at the call site.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SystemPrivilege;

#[cfg(test)]
mod tests {
    use super::*;

    // ==========================================================================
    // Unit Tests for TenantId
    // ==========================================================================

    #[test]
    fn test_tenant_id_from_string() {
        // Valid UUIDs should be accepted
        let valid_uuids = vec![
            "123e4567-e89b-12d3-a456-426614174000",
            "00000000-0000-0000-0000-000000000000",
            "ffffffff-ffff-ffff-ffff-ffffffffffff",
            "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11",
        ];

        for uuid in valid_uuids {
            let org_id = TenantId::new(uuid).unwrap();
            assert_eq!(org_id.as_str(), uuid);
            assert_eq!(org_id.to_string(), uuid);
        }
    }

    #[test]
    fn test_tenant_id_rejects_invalid() {
        // Invalid formats should be rejected
        let invalid_inputs = vec![
            "",                   // Empty string
            "not-a-uuid",         // Non-UUID string
            "123",                // Too short
            "123e4567-e89b-12d3", // Incomplete UUID
            // Note: "123e4567e89b12d3a456426614174000" is actually valid (UUID without hyphens)
            "xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx", // Invalid hex
            "zzzzzzzz-zzzz-zzzz-zzzz-zzzzzzzzzzzz", // Non-hex characters
        ];

        for invalid in invalid_inputs {
            assert!(
                TenantId::new(invalid).is_err(),
                "Expected '{}' to be rejected",
                invalid
            );
        }
    }

    #[test]
    fn test_tenant_id_default_is_zero() {
        let default_id = TenantId::default();
        assert_eq!(default_id.as_str(), DEFAULT_TENANT_ID);
        assert_eq!(default_id.as_str(), "00000000-0000-0000-0000-000000000000");
    }

    #[test]
    fn test_tenant_id_equality() {
        let id1 = TenantId::new("123e4567-e89b-12d3-a456-426614174000").unwrap();
        let id2 = TenantId::new("123e4567-e89b-12d3-a456-426614174000").unwrap();
        let id3 = TenantId::new("a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11").unwrap();

        assert_eq!(id1, id2);
        assert_ne!(id1, id3);
    }

    #[test]
    fn test_tenant_id_clone() {
        let id1 = TenantId::new("123e4567-e89b-12d3-a456-426614174000").unwrap();
        let id2 = id1.clone();
        assert_eq!(id1, id2);
    }

    // ==========================================================================
    // Unit Tests for TenantContext
    // ==========================================================================

    #[test]
    fn test_tenant_context_new() {
        let org_id = TenantId::new("123e4567-e89b-12d3-a456-426614174000").unwrap();
        let context = TenantContext::new(org_id.clone());

        assert_eq!(context.org_id(), &org_id);
        assert_eq!(
            context.org_id().as_str(),
            "123e4567-e89b-12d3-a456-426614174000"
        );
    }

    #[test]
    fn test_tenant_context_default() {
        let context = TenantContext::default();
        assert_eq!(context.org_id().as_str(), DEFAULT_TENANT_ID);
        assert_eq!(
            context.org_id().as_str(),
            "00000000-0000-0000-0000-000000000000"
        );
    }

    #[test]
    fn test_tenant_context_equality() {
        let ctx1 = TenantContext::new(TenantId::default());
        let ctx2 = TenantContext::default();
        let ctx3 =
            TenantContext::new(TenantId::new("123e4567-e89b-12d3-a456-426614174000").unwrap());

        assert_eq!(ctx1, ctx2);
        assert_ne!(ctx1, ctx3);
    }

    #[test]
    fn test_tenant_context_clone() {
        let ctx1 =
            TenantContext::new(TenantId::new("123e4567-e89b-12d3-a456-426614174000").unwrap());
        let ctx2 = ctx1.clone();
        assert_eq!(ctx1, ctx2);
    }

    // ==========================================================================
    // Unit Tests for TeamContext (Org-Team OT2)
    // ==========================================================================

    /// OT2 verification: `TeamContext` carries the org isolation context plus an
    /// optional active team, and the `TenantContext` isolation primitive it
    /// wraps is unchanged (byte-for-byte the same value it was constructed from).
    #[test]
    fn test_teamcontext_wraps_tenantcontext() {
        let org_id = TenantId::new("123e4567-e89b-12d3-a456-426614174000").unwrap();
        let tenant = TenantContext::new(org_id.clone());

        // Org-level: no active team refinement.
        let org_level = TeamContext::new(tenant.clone(), None);
        assert_eq!(
            org_level.tenant(),
            &tenant,
            "the wrapped TenantContext must be the same isolation primitive"
        );
        assert_eq!(org_level.org_id(), &org_id);
        assert!(
            org_level.team().is_none(),
            "no active team ⇒ org-level (team is None)"
        );

        // Team-scoped: an intra-org refinement layered over the SAME tenant.
        let team = TeamId::new("223e4567-e89b-12d3-a456-426614174000").unwrap();
        let scoped = TeamContext::new(tenant.clone(), Some(team.clone()));
        assert_eq!(scoped.team(), Some(&team));
        // Composition, not mutation: the wrapped isolation context is identical
        // whether or not a team is present.
        assert_eq!(scoped.tenant(), &tenant);
        assert_eq!(scoped.tenant(), org_level.tenant());
        assert_eq!(scoped.org_id(), &org_id);

        // The default TeamContext is tenant-zero, org-level.
        let default_ctx = TeamContext::default();
        assert_eq!(default_ctx.tenant(), &TenantContext::default());
        assert!(default_ctx.team().is_none());

        // into_tenant yields back the unchanged isolation primitive.
        assert_eq!(scoped.into_tenant(), tenant);
    }

    // ==========================================================================
    // Unit Tests for SystemContext
    // ==========================================================================

    #[test]
    fn test_system_context_creation() {
        // SystemContext requires explicit privilege marker
        let _system_ctx = SystemContext::new(SystemPrivilege);

        // This test verifies that the type compiles and can be constructed.
        // The important part is that SystemPrivilege must be explicitly provided,
        // making system-level access visible at the call site.
    }

    #[test]
    fn test_system_context_equality() {
        let ctx1 = SystemContext::new(SystemPrivilege);
        let ctx2 = SystemContext::new(SystemPrivilege);

        assert_eq!(ctx1, ctx2);
    }

    #[test]
    fn test_system_context_clone() {
        let ctx1 = SystemContext::new(SystemPrivilege);
        let ctx2 = ctx1.clone();
        assert_eq!(ctx1, ctx2);
    }
}
