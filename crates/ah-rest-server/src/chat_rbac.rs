// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M7 (Telegram-Chat initiative) — Slice 3: chat RBAC policy object.
//!
//! Wraps the persistent [`ah_bot_manager::ChatRbacStore`] with the
//! per-message Allow/Deny decision logic.  Consulted by the group-room
//! dispatcher (`channel_inbound.rs::handle_group_inbound`) after the
//! attention classifier returns `Invoke` but before the agent handler
//! fires.  See `specs/Public/External-Conversation-Routing.md` §"RBAC
//! role-mapping framework" for the canonical schema and semantics.
//!
//! ## Default policy
//!
//! When the workspace has **no rows** in `chat_rbac_mappings` for the
//! relevant `(tenant_id, workspace_id, channel_type)`, the decision is
//! [`RbacDecision::Allow("operator")`] — i.e. any member of the bound
//! room can invoke the agent and the agent acts as the workspace's
//! service account at the "operator" tier.  This matches the spec's
//! "Default policy: empty mappings table → every room member can invoke
//! the agent as the workspace's service account."
//!
//! ## Opt-in policies
//!
//! When the workspace has rows, the adapter is asked which platform
//! roles the inbound user holds in this room (see
//! [`PlatformRolesLookup`]).  Each role is resolved against the
//! mapping table; the highest-precedence decision wins.
//!
//! Precedence: `"deny" > "admin" > "operator" > "viewer"`.  If ANY
//! mapping returns `"deny"`, the decision is [`RbacDecision::Deny`] —
//! `"deny"` dominates so a tenant can explicitly block a user even when
//! other mappings would otherwise allow them.
//!
//! **Unrecognized roles** (the user holds a platform role that has no
//! mapping in the workspace's table) fall through to [`RbacDecision::Deny`]
//! — stricter than the default-policy case to make the opt-in semantics
//! auditable: once a tenant populates the table, every allowed actor
//! must be enumerated.
//!
//! ## Reload-without-bot-restart
//!
//! The policy reads from `chat_rbac_mappings` on every dispatcher call
//! — no cache.  Inserting or deleting a mapping is reflected on the
//! very next inbound, with no bot restart.  If this proves too
//! expensive in benchmarks (it shouldn't be, given the
//! `(tenant_id, workspace_id, channel_type)` index landed in Slice 1),
//! a TTL cache can be added later with invalidation hooked off the
//! mapping-store mutations.

use ah_bot_manager::{ChatRbacStore, TelegramApiClient};
use async_trait::async_trait;
use std::sync::Arc;
use tracing::warn;

/// Outcome of an RBAC policy decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RbacDecision {
    /// User may invoke the agent.  The carried `String` is the
    /// AH-workspace role the agent will act under: `"admin" |
    /// "operator" | "viewer"`.  Default-policy invocations carry
    /// `"operator"` (the spec's "service account" tier).
    Allow(String),
    /// User is denied.  The dispatcher replies with a polite "not
    /// authorized" message and stops — no silent ignore (auditability).
    Deny,
}

impl RbacDecision {
    /// `true` when the decision is [`Self::Allow`].
    pub fn is_allow(&self) -> bool {
        matches!(self, Self::Allow(_))
    }

    /// Return the role string when this is an Allow, else `None`.
    pub fn role(&self) -> Option<&str> {
        match self {
            Self::Allow(r) => Some(r.as_str()),
            Self::Deny => None,
        }
    }
}

/// Adapter-provided "what platform roles does this user hold in this
/// room?" lookup.
///
/// Implementations return an arbitrary number of role strings, each
/// shaped like the `platform_role` column in `chat_rbac_mappings`
/// (e.g. `["telegram:admin"]`, `["slack:workspace_admin",
/// "slack:channel_member"]`).  The policy object resolves each returned
/// string against the workspace's mapping table.
///
/// An adapter that cannot reach the network (transient API failure)
/// should return `Vec::new()` rather than panicking — the policy then
/// treats the user as having no mapped roles, which falls through to
/// [`RbacDecision::Deny`] when the workspace has any rows.
#[async_trait]
pub trait PlatformRolesLookup: Send + Sync {
    /// Look up `platform_user_id`'s role(s) in `room_id`.
    async fn get_roles(&self, platform_user_id: &str, room_id: &str) -> Vec<String>;
}

/// Telegram implementation of [`PlatformRolesLookup`].
///
/// Calls `getChatMember` and maps the platform's status string into the
/// canonical mapping-table form:
///
/// - `"creator"` and `"administrator"` both → `"telegram:admin"`
///   (Telegram's group `creator` is the original owner; it behaves
///   identically to an `administrator` for the purposes of RBAC).
/// - `"member"`, `"restricted"`, `"left"`, `"kicked"` → pass through
///   as `"telegram:<status>"`.
///
/// Network errors yield an empty role list (see the trait doc for the
/// fallthrough semantics).
pub struct TelegramRolesLookup {
    api: Arc<dyn TelegramApiClient>,
}

impl TelegramRolesLookup {
    /// Construct a Telegram roles lookup wrapping the given API client.
    pub fn new(api: Arc<dyn TelegramApiClient>) -> Self {
        Self { api }
    }
}

#[async_trait]
impl PlatformRolesLookup for TelegramRolesLookup {
    async fn get_roles(&self, platform_user_id: &str, room_id: &str) -> Vec<String> {
        let user_id: i64 = match platform_user_id.parse() {
            Ok(v) => v,
            Err(_) => return Vec::new(),
        };
        let chat_id: i64 = match room_id.parse() {
            Ok(v) => v,
            Err(_) => return Vec::new(),
        };
        match self.api.get_chat_member(chat_id, user_id).await {
            Ok(m) => {
                let canonical = match m.status.as_str() {
                    // Group owner and admins are equivalent for RBAC
                    // bucketing — both collapse onto a single
                    // `telegram:admin` mapping key.
                    "creator" | "administrator" => "telegram:admin".to_string(),
                    other => format!("telegram:{other}"),
                };
                vec![canonical]
            }
            Err(e) => {
                warn!(
                    error = %e,
                    platform_user_id, room_id,
                    "TelegramRolesLookup::get_chat_member failed; user gets no roles"
                );
                Vec::new()
            }
        }
    }
}

/// Per-workspace allow/deny policy backed by `chat_rbac_mappings`.
#[derive(Clone)]
pub struct ChatRbacPolicy {
    store: ChatRbacStore,
}

impl ChatRbacPolicy {
    /// Construct a policy wrapping the given store.
    pub fn new(store: ChatRbacStore) -> Self {
        Self { store }
    }

    /// Decide whether `platform_user_id` may invoke the agent in the
    /// given `(tenant_id, workspace_id, channel_type)`.
    ///
    /// See the module-level docs for the full semantics: default policy
    /// (empty table) → [`RbacDecision::Allow("operator")`]; opt-in
    /// policy → highest-precedence mapping wins, with `"deny"`
    /// dominating; unrecognized roles → [`RbacDecision::Deny`].
    pub async fn decide(
        &self,
        tenant_id: &str,
        workspace_id: &str,
        channel_type: &str,
        platform_user_id: &str,
        room_id: &str,
        roles_lookup: &dyn PlatformRolesLookup,
    ) -> RbacDecision {
        let mappings = match self
            .store
            .list_filtered(tenant_id, Some(workspace_id), Some(channel_type))
            .await
        {
            Ok(rows) => rows,
            Err(e) => {
                warn!(
                    error = %e,
                    tenant_id, workspace_id, channel_type,
                    "ChatRbacPolicy: mapping lookup failed; falling back to deny"
                );
                return RbacDecision::Deny;
            }
        };

        if mappings.is_empty() {
            // Default policy.
            return RbacDecision::Allow("operator".to_string());
        }

        // Opt-in policy: resolve the user's platform roles.
        let roles = roles_lookup.get_roles(platform_user_id, room_id).await;
        if roles.is_empty() {
            // Adapter returned nothing (transient API error OR the user
            // really holds no recognized role).  Either way, with an
            // opt-in policy in place, falling through to Deny is the
            // correct auditable behavior.
            return RbacDecision::Deny;
        }

        // Find the matching mapping rows per role.  A user can hold
        // multiple roles (e.g. Slack-workspace-admin + slack-channel-
        // member); pick the highest-precedence resolved role.
        let mut best: Option<&str> = None;
        let mut saw_unknown = false;
        for role in &roles {
            let mapping = mappings.iter().find(|m| m.platform_role == *role);
            match mapping {
                Some(m) => {
                    let r = m.ah_workspace_role.as_str();
                    // "deny" dominates.
                    if r == "deny" {
                        return RbacDecision::Deny;
                    }
                    if precedence(r) > best.map(precedence).unwrap_or(-1) {
                        best = Some(r);
                    }
                }
                None => {
                    saw_unknown = true;
                }
            }
        }

        match best {
            Some(role) => RbacDecision::Allow(role.to_string()),
            None => {
                // No matching mappings AND every role the user holds
                // was unrecognized → Deny (the opt-in posture).
                let _ = saw_unknown; // already captured in the branch decision
                RbacDecision::Deny
            }
        }
    }
}

/// Numeric precedence: higher = stronger Allow tier.  `deny` is handled
/// out-of-band before this function is consulted.
fn precedence(role: &str) -> i32 {
    match role {
        "admin" => 30,
        "operator" => 20,
        "viewer" => 10,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_bot_manager::NewRbacMapping;
    use ah_local_db::Database;

    async fn fresh_store() -> ChatRbacStore {
        let db = Arc::new(Database::open_in_memory().await.expect("open db"));
        ChatRbacStore::new(db)
    }

    /// Stub lookup that returns a configured set of roles.
    struct StubRolesLookup(Vec<String>);

    #[async_trait]
    impl PlatformRolesLookup for StubRolesLookup {
        async fn get_roles(&self, _platform_user_id: &str, _room_id: &str) -> Vec<String> {
            self.0.clone()
        }
    }

    const TENANT_A: &str = "11111111-1111-1111-1111-111111111111";

    /// Default policy: no rows → Allow("operator") regardless of roles.
    #[tokio::test(flavor = "multi_thread")]
    async fn default_policy_allows_as_operator() {
        let store = fresh_store().await;
        let policy = ChatRbacPolicy::new(store);
        let lookup = StubRolesLookup(vec!["telegram:member".to_string()]);

        let d = policy.decide(TENANT_A, "ws-1", "telegram", "1001", "-100", &lookup).await;
        assert_eq!(d, RbacDecision::Allow("operator".to_string()));

        // Even an unknown role shape still falls through default policy
        // (no rows = no opt-in).
        let lookup_unknown = StubRolesLookup(vec!["telegram:weird-future-status".to_string()]);
        let d2 = policy
            .decide(
                TENANT_A,
                "ws-1",
                "telegram",
                "1001",
                "-100",
                &lookup_unknown,
            )
            .await;
        assert_eq!(d2, RbacDecision::Allow("operator".to_string()));
    }

    /// Opt-in policy: configured mappings resolve roles to allow tiers.
    #[tokio::test(flavor = "multi_thread")]
    async fn opt_in_policy_admin_member_mapping() {
        let store = fresh_store().await;
        store
            .insert(NewRbacMapping {
                tenant_id: TENANT_A.to_string(),
                workspace_id: Some("ws-1".to_string()),
                channel_type: "telegram".to_string(),
                platform_role: "telegram:admin".to_string(),
                ah_workspace_role: "admin".to_string(),
            })
            .await
            .expect("insert admin");
        store
            .insert(NewRbacMapping {
                tenant_id: TENANT_A.to_string(),
                workspace_id: Some("ws-1".to_string()),
                channel_type: "telegram".to_string(),
                platform_role: "telegram:member".to_string(),
                ah_workspace_role: "viewer".to_string(),
            })
            .await
            .expect("insert member");
        let policy = ChatRbacPolicy::new(store);

        let admin = StubRolesLookup(vec!["telegram:admin".to_string()]);
        assert_eq!(
            policy.decide(TENANT_A, "ws-1", "telegram", "1", "-100", &admin).await,
            RbacDecision::Allow("admin".to_string())
        );
        let member = StubRolesLookup(vec!["telegram:member".to_string()]);
        assert_eq!(
            policy.decide(TENANT_A, "ws-1", "telegram", "2", "-100", &member).await,
            RbacDecision::Allow("viewer".to_string())
        );
        // Unknown role + opt-in policy = Deny.
        let other = StubRolesLookup(vec!["telegram:restricted".to_string()]);
        assert_eq!(
            policy.decide(TENANT_A, "ws-1", "telegram", "3", "-100", &other).await,
            RbacDecision::Deny
        );
    }

    /// Deny dominates: a user with both admin AND a deny mapping is
    /// denied.
    #[tokio::test(flavor = "multi_thread")]
    async fn deny_dominates() {
        let store = fresh_store().await;
        store
            .insert(NewRbacMapping {
                tenant_id: TENANT_A.to_string(),
                workspace_id: Some("ws-1".to_string()),
                channel_type: "telegram".to_string(),
                platform_role: "telegram:admin".to_string(),
                ah_workspace_role: "admin".to_string(),
            })
            .await
            .expect("insert admin");
        store
            .insert(NewRbacMapping {
                tenant_id: TENANT_A.to_string(),
                workspace_id: Some("ws-1".to_string()),
                channel_type: "telegram".to_string(),
                platform_role: "telegram:restricted".to_string(),
                ah_workspace_role: "deny".to_string(),
            })
            .await
            .expect("insert deny");
        let policy = ChatRbacPolicy::new(store);

        // User holds both roles (synthetic; in real Telegram a single
        // status is returned, but the policy logic must still honor
        // deny dominance).
        let both = StubRolesLookup(vec![
            "telegram:admin".to_string(),
            "telegram:restricted".to_string(),
        ]);
        assert_eq!(
            policy.decide(TENANT_A, "ws-1", "telegram", "4", "-100", &both).await,
            RbacDecision::Deny
        );
    }

    /// Tenant-wide rows apply to every workspace under that tenant.
    #[tokio::test(flavor = "multi_thread")]
    async fn tenant_wide_row_applies_to_every_workspace() {
        let store = fresh_store().await;
        store
            .insert(NewRbacMapping {
                tenant_id: TENANT_A.to_string(),
                workspace_id: None, // tenant-wide
                channel_type: "telegram".to_string(),
                platform_role: "telegram:admin".to_string(),
                ah_workspace_role: "admin".to_string(),
            })
            .await
            .expect("insert tenant-wide admin");
        let policy = ChatRbacPolicy::new(store);

        let admin = StubRolesLookup(vec!["telegram:admin".to_string()]);
        // Both workspaces resolve via the same tenant-wide row.
        assert_eq!(
            policy.decide(TENANT_A, "ws-1", "telegram", "1", "-100", &admin).await,
            RbacDecision::Allow("admin".to_string())
        );
        assert_eq!(
            policy.decide(TENANT_A, "ws-2", "telegram", "1", "-100", &admin).await,
            RbacDecision::Allow("admin".to_string())
        );
    }

    /// Empty platform-role list under an opt-in policy → Deny.
    #[tokio::test(flavor = "multi_thread")]
    async fn empty_roles_under_opt_in_denies() {
        let store = fresh_store().await;
        store
            .insert(NewRbacMapping {
                tenant_id: TENANT_A.to_string(),
                workspace_id: Some("ws-1".to_string()),
                channel_type: "telegram".to_string(),
                platform_role: "telegram:admin".to_string(),
                ah_workspace_role: "admin".to_string(),
            })
            .await
            .expect("insert admin");
        let policy = ChatRbacPolicy::new(store);

        let empty = StubRolesLookup(Vec::new());
        assert_eq!(
            policy.decide(TENANT_A, "ws-1", "telegram", "9", "-100", &empty).await,
            RbacDecision::Deny
        );
    }
}
