// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The tenant and the member the chat history's sync state belongs to
//! (FSA12).
//!
//! The design is "Tenant-scoped history (FSA12)" in the Planned Changes of
//! [`specs/Encrypted-Chat-History-Database.md`](../../../../specs/Encrypted-Chat-History-Database.md)
//! and "Planned: tenant-scoped history (FSA12)" in
//! [`specs/Hosted-Tenant-Isolation.md`](../../../../specs/Hosted-Tenant-Isolation.md):
//!
//! - every history belongs to a tenant (`org_id`), and every row of the
//!   seven sync-state tables ([`SYNC_STATE_TABLES`]) to one member of it
//!   (`owner_user_id`). A single-user server is tenant zero with one member,
//!   which has no platform user id and is written `''`
//!   ([`HistoryScope::single_user`]);
//! - every statement of the store over those tables names both, as
//!   `org_id = ? AND owner_user_id = ?`, bound from the store's
//!   [`HistoryScope`]. On SQLite, which has no row security, that predicate
//!   is the isolation; on PostgreSQL the forced tenant floor and the
//!   RESTRICTIVE owner policy ([`HOSTED_HISTORY_OWNER_POLICY`]) admit only
//!   the signed tenant's and member's rows even where a predicate is missing;
//! - a SQLite database keeps the keys it had (changing a key is not backward
//!   compatible, `docs/Database-Migrations.md` rule 8), so it holds the sync
//!   state of tenant zero's one member only, and a store over SQLite refuses
//!   any other scope ([`super::EncryptedChatHistoryStore::for_scope`]).

use sqlx::Any;
use sqlx::any::AnyArguments;

use super::{ChatHistoryError, ChatHistoryResult};
use crate::tenant::DEFAULT_TENANT_ID;

/// The seven sync-state tables (Encrypted-Chat-History-Database.md,
/// "Sync state"): each row is one member's state, so each carries `org_id`
/// and `owner_user_id` (migration `20261117000100`).
pub const SYNC_STATE_TABLES: [&str; 7] = [
    "chat_backfill_cursors",
    "chat_sync_conversations",
    "chat_sync_listings",
    "chat_sync_accounts",
    "chat_sync_account_throttle",
    "chat_accounts",
    "chat_session_aliases",
];

/// The RESTRICTIVE policy, scoped to the hosted request role, that admits a
/// member's own sync-state rows only (Hosted-Tenant-Isolation.md, "Planned:
/// tenant-scoped history (FSA12)"). `ah-migrate` creates it on every table of
/// [`SYNC_STATE_TABLES`] beside the forced tenant floor, and the real-hosted
/// boot refuses a catalog that lacks it.
pub const HOSTED_HISTORY_OWNER_POLICY: &str = "ah_history_owner";

/// The predicate of [`HOSTED_HISTORY_OWNER_POLICY`], against
/// `security_schema` (already quoted): the row's owner is the member the
/// transaction is signed for. A transaction signed for the organization
/// alone has a NULL `current_user_id()` and reaches no row.
pub fn hosted_history_owner_predicate(security_schema: &str) -> String {
    format!("owner_user_id = {security_schema}.current_user_id()")
}

/// The history's content relations on PostgreSQL (migration
/// `20261120000100_history_content_store`; Encrypted-Chat-History-Database.md
/// "The PostgreSQL content store"): the conversations and the per-source sync
/// cursors. Like [`SYNC_STATE_TABLES`] they carry `org_id` and
/// `owner_user_id`, the forced tenant floor and
/// [`HOSTED_HISTORY_OWNER_POLICY`]; unlike them they exist on PostgreSQL
/// only (on SQLite the content store is SDS3's `history.sqlite`).
///
/// `history_index_words` (migration `20261125006000_history_index_features`)
/// is the vocabulary of a tenant's coding sessions (`vocabulary-trigrams`):
/// its rows are the tenant's (owner `''`), as a coding session's
/// conversation is. `history_index_segments` (migration
/// `20261126001000_history_index_segments`) holds a coding session's index
/// rows, the tenant's as well.
pub const HISTORY_CONTENT_TABLES: [&str; 4] = [
    "conversations",
    "history_index_segments",
    "history_index_words",
    "history_sync_cursors",
];

/// The owner of a row of the tenant as a whole: a coding session's
/// conversation, which the team filter scopes (Encrypted-Chat-History-Database.md,
/// "Visibility"). Only `conversations` holds such rows on PostgreSQL.
pub const TENANT_WIDE_OWNER: &str = "";

/// Whether `relation` holds tenant-wide rows (owned by [`TENANT_WIDE_OWNER`])
/// beside its members' rows, so that its owner policy admits `''` too.
pub fn history_relation_holds_tenant_rows(relation: &str) -> bool {
    matches!(
        relation,
        "conversations" | "history_index_segments" | "history_index_words"
    )
}

/// Whether `relation` carries [`HOSTED_HISTORY_OWNER_POLICY`] on a hosted
/// database: the sync-state tables and the content relations.
pub fn is_hosted_history_owner_relation(relation: &str) -> bool {
    SYNC_STATE_TABLES.contains(&relation) || HISTORY_CONTENT_TABLES.contains(&relation)
}

/// The predicate of [`HOSTED_HISTORY_OWNER_POLICY`] on `relation`, against
/// `security_schema` (already quoted): [`hosted_history_owner_predicate`]
/// on a relation of one member's rows, and on `conversations`, which also
/// holds the tenant's coding sessions,
/// `owner_user_id = '' OR owner_user_id = current_user_id()`. `None` for a
/// relation without the policy.
pub fn hosted_history_owner_predicate_of(relation: &str, security_schema: &str) -> Option<String> {
    if !is_hosted_history_owner_relation(relation) {
        return None;
    }
    if history_relation_holds_tenant_rows(relation) {
        return Some(format!(
            "owner_user_id = '' OR owner_user_id = {security_schema}.current_user_id()"
        ));
    }
    Some(hosted_history_owner_predicate(security_schema))
}

/// [`hosted_history_owner_predicate_of`] as PostgreSQL deparses the stored
/// policy (`pg_get_expr`) once spaces and parentheses are removed, the form
/// the real-hosted boot compares: the literal `''` is deparsed with its
/// `::text` cast and `OR` keeps its letters.
pub fn hosted_history_owner_predicate_deparsed(
    relation: &str,
    security_schema: &str,
) -> Option<String> {
    if !is_hosted_history_owner_relation(relation) {
        return None;
    }
    if history_relation_holds_tenant_rows(relation) {
        return Some(format!(
            "owner_user_id=''::textORowner_user_id={security_schema}.current_user_id"
        ));
    }
    Some(format!("owner_user_id={security_schema}.current_user_id"))
}

/// The `ALTER TABLE .. ADD COLUMN` statements that give `table` its tenant
/// and owner on SQLite, exactly as migration
/// `20261117000100_chat_history_sync_state_tenancy` writes them, so a store
/// opened over an unmigrated pool gets the same columns in the same order.
/// Each fails, and is ignored, when its column exists.
pub(super) fn owner_column_alters(table: &str) -> [String; 2] {
    [
        format!(
            "ALTER TABLE {table} ADD COLUMN org_id TEXT NOT NULL DEFAULT '{DEFAULT_TENANT_ID}'"
        ),
        format!("ALTER TABLE {table} ADD COLUMN owner_user_id TEXT NOT NULL DEFAULT ''"),
    ]
}

/// The owner of a single-user server's rows: its one user, which has no
/// platform user id (Encrypted-Chat-History-Database.md, "Visibility").
pub const SINGLE_USER_OWNER: &str = "";

/// The owner principal of a single-user deployment, as a stored owner id:
/// the one id its executor enrollment, badges and placement anchor the owner
/// to. A single-user server on PostgreSQL (the single-owner hub) writes its
/// history rows under it, because the PostgreSQL owner rule refuses `''`
/// (FSA12, manager decision 2026-11-17: keep the rule strict).
pub const SINGLE_OWNER_PRINCIPAL: &str = "single-user";

/// The tenant and the member a store's sync-state statements are scoped to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryScope {
    org_id: String,
    owner_user_id: String,
}

impl Default for HistoryScope {
    fn default() -> Self {
        Self::single_user()
    }
}

impl HistoryScope {
    /// Tenant zero's one member: the scope of a single-user server, and the
    /// only scope a SQLite database holds.
    pub fn single_user() -> Self {
        Self {
            org_id: DEFAULT_TENANT_ID.to_string(),
            owner_user_id: SINGLE_USER_OWNER.to_string(),
        }
    }

    /// The scope of `owner_user_id` in tenant `org_id`, as the request's
    /// credential resolves them (never a request parameter).
    ///
    /// # Errors
    ///
    /// [`ChatHistoryError::InvalidArgument`] for an empty tenant, or a tenant
    /// or member with a control character: neither can be signed into a
    /// PostgreSQL transaction, and neither is a value the tenant middleware
    /// resolves.
    pub fn new(
        org_id: impl Into<String>,
        owner_user_id: impl Into<String>,
    ) -> ChatHistoryResult<Self> {
        let org_id = org_id.into();
        let owner_user_id = owner_user_id.into();
        if org_id.is_empty() || org_id.chars().any(char::is_control) {
            return Err(ChatHistoryError::InvalidArgument(
                "a history's tenant must be a non-empty organization id without control \
                 characters"
                    .to_string(),
            ));
        }
        if owner_user_id.chars().any(char::is_control) {
            return Err(ChatHistoryError::InvalidArgument(
                "a history's member must not contain control characters".to_string(),
            ));
        }
        Ok(Self {
            org_id,
            owner_user_id,
        })
    }

    /// The tenant.
    pub fn org_id(&self) -> &str {
        &self.org_id
    }

    /// The member: a platform user id, or `''` for a single-user server's
    /// one user.
    pub fn owner_user_id(&self) -> &str {
        &self.owner_user_id
    }

    /// Whether this is tenant zero's one member ([`Self::single_user`]).
    pub fn is_single_user(&self) -> bool {
        self.org_id == DEFAULT_TENANT_ID && self.owner_user_id == SINGLE_USER_OWNER
    }

    /// The scope as rows of a `postgres` (or SQLite) database store it: over
    /// PostgreSQL the single-user scope's member is [`SINGLE_OWNER_PRINCIPAL`],
    /// because the PostgreSQL owner rule refuses `''`; every other scope is
    /// unchanged.
    pub fn stored_for(self, postgres: bool) -> Self {
        if postgres && self.is_single_user() {
            Self {
                org_id: self.org_id,
                owner_user_id: SINGLE_OWNER_PRINCIPAL.to_string(),
            }
        } else {
            self
        }
    }
}

/// Bind a [`HistoryScope`] to the `org_id = ? AND owner_user_id = ?` of a
/// statement (or the `org_id, owner_user_id` of an insert), tenant first.
pub(crate) trait BindHistoryScope<'q>: Sized {
    fn bind_scope(self, scope: &'q HistoryScope) -> Self;
}

impl<'q> BindHistoryScope<'q> for sqlx::query::Query<'q, Any, AnyArguments<'q>> {
    fn bind_scope(self, scope: &'q HistoryScope) -> Self {
        self.bind(scope.org_id.as_str()).bind(scope.owner_user_id.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_single_user_scope_is_stored_under_the_owner_principal_on_postgres_only() {
        let postgres = HistoryScope::single_user().stored_for(true);
        assert_eq!(postgres.org_id(), DEFAULT_TENANT_ID);
        assert_eq!(postgres.owner_user_id(), SINGLE_OWNER_PRINCIPAL);
        assert!(HistoryScope::single_user().stored_for(false).is_single_user());
        let member = HistoryScope::new("org-invented", "user-invented").expect("a scope");
        assert_eq!(member.clone().stored_for(true), member);
    }

    #[test]
    fn single_user_scope_is_tenant_zero_and_the_empty_owner() {
        let scope = HistoryScope::single_user();
        assert_eq!(scope.org_id(), DEFAULT_TENANT_ID);
        assert_eq!(scope.owner_user_id(), "");
        assert!(scope.is_single_user());
        assert_eq!(HistoryScope::default(), scope);
        let member = HistoryScope::new(DEFAULT_TENANT_ID, "user-1").expect("a member");
        assert!(!member.is_single_user());
        let other = HistoryScope::new("11111111-1111-4111-8111-111111111111", "").expect("tenant");
        assert!(!other.is_single_user());
    }

    #[test]
    fn scopes_without_a_tenant_or_with_control_characters_are_refused() {
        assert!(HistoryScope::new("", "user-1").is_err());
        assert!(HistoryScope::new("org\n", "user-1").is_err());
        assert!(HistoryScope::new(DEFAULT_TENANT_ID, "user\u{0}").is_err());
    }

    /// The content relations' owner predicates: `conversations` admits the
    /// tenant's coding sessions (`''`), `history_sync_cursors` does not, and
    /// a relation outside the history has none.
    #[test]
    fn the_content_relations_owner_predicates() {
        assert_eq!(
            hosted_history_owner_predicate_of("conversations", "sec").as_deref(),
            Some("owner_user_id = '' OR owner_user_id = sec.current_user_id()")
        );
        assert_eq!(
            hosted_history_owner_predicate_of("history_sync_cursors", "sec"),
            Some(hosted_history_owner_predicate("sec"))
        );
        assert_eq!(
            hosted_history_owner_predicate_of("chat_accounts", "sec"),
            Some(hosted_history_owner_predicate("sec"))
        );
        assert_eq!(hosted_history_owner_predicate_of("drafts", "sec"), None);
        assert_eq!(
            hosted_history_owner_predicate_deparsed("conversations", "sec").as_deref(),
            Some("owner_user_id=''::textORowner_user_id=sec.current_user_id")
        );
        assert_eq!(
            hosted_history_owner_predicate_deparsed("chat_accounts", "sec").as_deref(),
            Some("owner_user_id=sec.current_user_id")
        );
    }

    #[test]
    fn owner_column_alters_match_the_migration_text() {
        let [org, owner] = owner_column_alters("chat_accounts");
        assert_eq!(
            org,
            "ALTER TABLE chat_accounts ADD COLUMN org_id TEXT NOT NULL DEFAULT \
             '00000000-0000-0000-0000-000000000000'"
        );
        assert_eq!(
            owner,
            "ALTER TABLE chat_accounts ADD COLUMN owner_user_id TEXT NOT NULL DEFAULT ''"
        );
        let migration =
            include_str!("../../migrations/20261117000100_chat_history_sync_state_tenancy.up.sql");
        let normalized: String = migration.split_whitespace().collect::<Vec<_>>().join(" ");
        for table in SYNC_STATE_TABLES {
            for alter in owner_column_alters(table) {
                assert!(
                    normalized.contains(&format!("{alter};")),
                    "the migration adds `{alter}` with the store's text"
                );
            }
        }
    }
}
