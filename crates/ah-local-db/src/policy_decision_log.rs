// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tamper-evident policy decision record (Executor-Enrollment.md §3.4.1).
//!
//! Every authorization decision on a privileged executor verb — **allow and
//! deny alike** — appends one row here. The executor plane is one writer of the
//! hosted control plane's `policy_decision_log` contract and adds the
//! executor-specific `verb` / `executor_id` columns.
//!
//! Two properties are load-bearing and are enforced here rather than left to
//! caller discipline:
//!
//! 1. **The actor is never stored raw.** [`hash_actor`] is the only way to
//!    produce an `actor_id_hash`, and it is tenant-scoped: the same principal
//!    in two tenants hashes differently, so a leaked log from tenant A cannot
//!    be joined against one from tenant B to track a person across
//!    organizations. [`PolicyDecision`] has no field that could carry a raw
//!    subject, so a caller cannot bypass the hash by accident.
//!
//! 2. **The chain is computed, not supplied.** [`PolicyDecisionLogStore::append`]
//!    allocates `seq`, reads the tenant's current head, and derives
//!    `event_hash` inside one transaction. A caller cannot choose a sequence
//!    number, a `prev_hash`, or an `event_hash`, so it cannot fork or rewrite
//!    the chain through the public API — and the table's append-only trigger
//!    stops it from rewriting history through SQL either.
//!
//! The hash covers every field of the row, so altering any one of them (the
//! verb, the decision, the timestamp) breaks [`verify_chain`].

use sha2::{Digest, Sha256};
use sqlx::Row;

use crate::connection::Database;
use crate::db_time::conn_is_postgres;
use crate::dialect::portable_conn;
use crate::{Error, Result};

/// Domain separator for the tenant-scoped actor hash. Changing it rotates every
/// actor pseudonym, which is why it is versioned.
const ACTOR_HASH_DOMAIN: &[u8] = b"agent-harbor/policy-decision-actor/v1\0";

/// Domain separator for the "there was no principal" actor marker. It is
/// deliberately a *different* domain from [`ACTOR_HASH_DOMAIN`], so the marker
/// is not — and provably cannot be — the pseudonym of any principal.
const ANONYMOUS_ACTOR_HASH_DOMAIN: &[u8] = b"agent-harbor/policy-decision-anonymous-actor/v1\0";

/// Domain separator for the per-row event hash.
const EVENT_HASH_DOMAIN: &[u8] = b"agent-harbor/policy-decision-event/v1\0";

/// Tag that introduces a row's optional `detail` in its event hash. A row
/// without a detail hashes exactly as it did before the column existed, so
/// chains written before it still verify; a row with one appends this tag, the
/// detail's length and its bytes after every fixed field. Because every fixed
/// field is length-prefixed and the detail comes last, no row with a detail
/// serializes like a row without one.
const DETAIL_HASH_TAG: &[u8] = b"agent-harbor/policy-decision-detail/v1\0";

/// The `prev_hash` of a tenant's first row. Thirty-two zero bytes, so a genesis
/// row is still a full-width link rather than a special case the verifier has
/// to branch on.
pub const GENESIS_PREV_HASH: [u8; 32] = [0u8; 32];

/// `allow` or `deny`. Modeled as an enum so a caller cannot log the string
/// `"allowed"` and quietly fall outside every query that filters on decisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyDecisionOutcome {
    Allow,
    Deny,
}

impl PolicyDecisionOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Deny => "deny",
        }
    }

    fn parse(raw: &str) -> Result<Self> {
        match raw {
            "allow" => Ok(Self::Allow),
            "deny" => Ok(Self::Deny),
            other => Err(Error::generic(format!(
                "policy_decision_log.decision has unknown value `{other}`"
            ))),
        }
    }
}

/// Tenant-scoped pseudonym for a principal.
///
/// The raw principal (an OIDC subject, a SPIFFE id, a platform user id) goes in
/// and 64 hex characters come out. The tenant is bound into the digest, so the
/// pseudonym is meaningless outside its own tenant's log.
pub fn hash_actor(org_id: &str, principal_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(ACTOR_HASH_DOMAIN);
    // Length-prefixing the tenant makes the concatenation unambiguous: without
    // it, tenant "ab" + principal "c" and tenant "a" + principal "bc" would
    // hash identically, and a tenant that could choose its own id could
    // manufacture a collision with another tenant's actor.
    hasher.update((org_id.len() as u64).to_be_bytes());
    hasher.update(org_id.as_bytes());
    hasher.update(principal_id.as_bytes());
    hex::encode(hasher.finalize())
}

/// The `actor_id_hash` for a decision reached with **no authenticated
/// principal** at all.
///
/// §3.4.1 requires a row for *every* decision on a privileged verb, including
/// the refusal of a request that arrived with no principal. That refusal still
/// has to fill `actor_id_hash`, and none of the obvious answers is honest:
///
/// * A raw sentinel string (`"anonymous"`) breaks the column's invariant that
///   it only ever holds a digest, and would sort alongside real pseudonyms in
///   every query written against that invariant.
/// * `hash_actor(org, "anonymous")` is worse: it is indistinguishable from the
///   pseudonym of a principal who is literally named `anonymous`, so it
///   fabricates an actor where there was none.
///
/// This function is the third answer: same shape (64 hex characters, no raw
/// value, tenant-scoped so two organizations' logs still cannot be joined), but
/// under its own domain separator. Producing it from [`hash_actor`] would take
/// a SHA-256 collision across domains, so a reader can conclude "this decision
/// had no principal" from the value alone, and no principal's pseudonym can
/// ever be mistaken for it.
///
/// The row belongs to the tenant the request resolved — the executor plane's
/// callers resolve a tenant before they resolve a principal, and the per-tenant
/// hash chain must stay contiguous, so the evidence of an unauthenticated
/// attempt against organization X links into X's chain rather than into a
/// separate one.
///
/// Note that every decision recorded under this marker is a **deny**: it exists
/// precisely because there was nobody to authorize. [`count_allows_since`] only
/// counts ALLOW rows, so the marker being shared by all anonymous callers of a
/// tenant can never consume anyone's budget.
///
/// [`count_allows_since`]: PolicyDecisionLogStore::count_allows_since
pub fn hash_unauthenticated_actor(org_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(ANONYMOUS_ACTOR_HASH_DOMAIN);
    // Length-prefixed for the same reason `hash_actor` length-prefixes: the
    // tenant id is the only variable input and must not be shiftable.
    hasher.update((org_id.len() as u64).to_be_bytes());
    hasher.update(org_id.as_bytes());
    hex::encode(hasher.finalize())
}

/// The decision a caller asks to record. Deliberately free of `seq`,
/// `prev_hash` and `event_hash`: those are the store's to compute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyDecision {
    pub org_id: String,
    pub decision_id: String,
    pub request_id: String,
    /// Produced by [`hash_actor`]. There is no constructor that takes a raw id.
    pub actor_id_hash: String,
    pub executor_id: Option<String>,
    pub verb: String,
    pub decision: PolicyDecisionOutcome,
    pub reason_code: String,
    pub policy_version: String,
    pub access_epoch: i64,
    pub trace_id: String,
    pub decided_at: i64,
    /// A JSON object the deciding layer attaches, or `None`. Covered by the
    /// event hash when present. It must never carry a raw principal id (see
    /// [`hash_actor`]) or any secret: a data-source read records ids, counts
    /// and grant metadata, never content
    /// (`specs/Sensitive-Data-Sources.md` § "Audit").
    pub detail: Option<String>,
}

/// One persisted row, including the chain fields the store derived.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyDecisionRow {
    pub org_id: String,
    pub seq: i64,
    pub decision_id: String,
    pub request_id: String,
    pub actor_id_hash: String,
    pub executor_id: Option<String>,
    pub verb: String,
    pub decision: PolicyDecisionOutcome,
    pub reason_code: String,
    pub policy_version: String,
    pub access_epoch: i64,
    pub trace_id: String,
    pub decided_at: i64,
    pub detail: Option<String>,
    pub prev_hash: Vec<u8>,
    pub event_hash: Vec<u8>,
}

/// Why a tenant's chain failed verification. The variants name the exact link
/// so an operator does not have to diff the whole log to find the edit.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ChainBreak {
    #[error("row seq={seq} should have seq={expected}: the chain has a gap or a duplicate")]
    SequenceGap { seq: i64, expected: i64 },
    #[error("row seq={seq} does not link to the previous row's event_hash")]
    BrokenLink { seq: i64 },
    #[error("row seq={seq} has an event_hash that does not match its contents")]
    ContentTampered { seq: i64 },
}

/// Compute the event hash for a row. Every field is covered, each
/// length-prefixed so no pair of distinct rows can serialize to the same bytes.
fn compute_event_hash(decision: &PolicyDecision, seq: i64, prev_hash: &[u8]) -> Vec<u8> {
    let mut hasher = Sha256::new();
    hasher.update(EVENT_HASH_DOMAIN);
    hasher.update(prev_hash);
    hasher.update(seq.to_be_bytes());
    hasher.update(decision.access_epoch.to_be_bytes());
    hasher.update(decision.decided_at.to_be_bytes());
    for field in [
        decision.org_id.as_str(),
        decision.decision_id.as_str(),
        decision.request_id.as_str(),
        decision.actor_id_hash.as_str(),
        decision.executor_id.as_deref().unwrap_or(""),
        decision.verb.as_str(),
        decision.decision.as_str(),
        decision.reason_code.as_str(),
        decision.policy_version.as_str(),
        decision.trace_id.as_str(),
    ] {
        hasher.update((field.len() as u64).to_be_bytes());
        hasher.update(field.as_bytes());
    }
    // `executor_id` is NULL-vs-empty-string ambiguous after the `unwrap_or`
    // above, so the discriminant is hashed separately.
    hasher.update([u8::from(decision.executor_id.is_some())]);
    if let Some(detail) = &decision.detail {
        hasher.update(DETAIL_HASH_TAG);
        hasher.update((detail.len() as u64).to_be_bytes());
        hasher.update(detail.as_bytes());
    }
    hasher.finalize().to_vec()
}

/// Namespace of the per-tenant PostgreSQL advisory lock that serializes
/// [`PolicyDecisionLogStore::append_on`] ([`PolicyDecisionLogStore::lock_chain_on`]). The key is
/// `hashtextextended(namespace || org_id, 0)`; a hash collision with another
/// tenant only serializes two appenders a little more than needed.
const APPEND_LOCK_NAMESPACE: &str = "agent-harbor/policy_decision_log/append/v1:";

/// Append + read operations over `policy_decision_log`.
///
/// Every operation runs in its own [`Database::begin_tenant_tx`] for the
/// tenant whose chain it touches: a signed transaction on hosted PostgreSQL,
/// where the table is forced-RLS and the request role holds SELECT and INSERT
/// only, and an ordinary transaction on SQLite. Unsigned, the rate-limit
/// count would read 0 rows (failing open) and every append would be refused.
pub struct PolicyDecisionLogStore<'a> {
    database: &'a Database,
}

impl<'a> PolicyDecisionLogStore<'a> {
    pub fn new(database: &'a Database) -> Self {
        Self { database }
    }

    /// Append one decision, allocating `seq` and linking it into the tenant's
    /// chain, in its own transaction signed for `decision.org_id`.
    ///
    /// This is [`Self::append_on`] on a fresh [`Database::begin_tenant_tx`]
    /// transaction, committed before returning. A caller whose decision must
    /// commit or roll back together with the effect it authorizes (a grant
    /// that must not exist without its allow row, nor an allow row without
    /// its grant) calls [`Self::append_on`] on its own transaction instead.
    pub async fn append(&self, decision: &PolicyDecision) -> Result<PolicyDecisionRow> {
        let mut tx = self.database.begin_tenant_tx(&decision.org_id).await?;
        let row = Self::append_on(&mut tx, decision).await?;
        tx.commit().await?;
        Ok(row)
    }

    /// Take `org_id`'s append lock on `conn`, held until `conn`'s transaction
    /// ends. [`Self::append_on`] takes it itself; a caller takes it earlier
    /// when its transaction must WRITE before it reads (see below). Taking it
    /// again in the same transaction is harmless.
    ///
    /// Two concurrent decisions for one tenant therefore serialize instead of
    /// both claiming the same `seq`:
    ///
    /// * PostgreSQL: a transaction-scoped advisory lock keyed by the tenant.
    ///   `SELECT ... FOR UPDATE` on the head row would need UPDATE, which the
    ///   request role deliberately does not hold on this append-only table,
    ///   and it locked nothing for a tenant's first row. The head read runs
    ///   after the lock is granted, so under READ COMMITTED it sees the
    ///   previous holder's committed row. (The lock counter stacks; every
    ///   acquisition is released at commit or rollback.)
    /// * SQLite: a write that matches no row, which takes the database writer
    ///   lock before anything is read. A deferred transaction that read first
    ///   could not later be promoted to a writer after a concurrent commit
    ///   (SQLITE_BUSY, which the busy timeout cannot wait out). Matching no
    ///   row, it never fires the append-only trigger. As the FIRST statement
    ///   of a caller's transaction it makes that whole transaction write-first.
    pub async fn lock_chain_on(conn: &mut sqlx::AnyConnection, org_id: &str) -> Result<()> {
        if conn_is_postgres(conn) {
            sqlx::query(
                "SELECT pg_catalog.pg_advisory_xact_lock( \
                   pg_catalog.hashtextextended($1, 0))",
            )
            .bind(format!("{APPEND_LOCK_NAMESPACE}{org_id}"))
            .execute(&mut *conn)
            .await?;
        } else {
            sqlx::query("UPDATE policy_decision_log SET seq = seq WHERE 1 = 0")
                .execute(&mut *conn)
                .await?;
        }
        Ok(())
    }

    /// [`Self::append`] on a caller-owned connection, normally the caller's
    /// [`Database::begin_tenant_tx`] transaction for `decision.org_id`. The row
    /// is only durable once that transaction commits.
    ///
    /// The head read and the insert run on that one signed transaction, so the
    /// head is always this tenant's own chain: the policy hides every other
    /// tenant's rows, and the insert's WITH CHECK refuses a row for any other
    /// tenant. The tenant's append lock ([`Self::lock_chain_on`]) is taken
    /// before the head is read.
    ///
    /// The `(org_id, seq)` primary key stays the final backstop: a lost race
    /// surfaces as a UNIQUE violation rather than a silently forked chain.
    pub async fn append_on(
        conn: &mut sqlx::AnyConnection,
        decision: &PolicyDecision,
    ) -> Result<PolicyDecisionRow> {
        Self::lock_chain_on(conn, &decision.org_id).await?;
        let head_sql = portable_conn(
            conn,
            r#"
            SELECT seq, event_hash FROM policy_decision_log
            WHERE org_id = ?
            ORDER BY seq DESC
            LIMIT 1
            "#,
        );
        let head = sqlx::query(&head_sql).bind(&decision.org_id).fetch_optional(&mut *conn).await?;
        let (seq, prev_hash) = match head {
            None => (1i64, GENESIS_PREV_HASH.to_vec()),
            Some(row) => {
                let prev_seq: i64 = row.try_get("seq").map_err(Error::Database)?;
                let prev_hash: Vec<u8> = row.try_get("event_hash").map_err(Error::Database)?;
                (prev_seq + 1, prev_hash)
            }
        };
        let event_hash = compute_event_hash(decision, seq, &prev_hash);

        let insert_sql = portable_conn(
            conn,
            r#"
            INSERT INTO policy_decision_log (
                org_id, seq, decision_id, request_id, actor_id_hash,
                executor_id, verb, decision, reason_code, policy_version,
                access_epoch, trace_id, decided_at, detail, prev_hash, event_hash
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        );
        sqlx::query(&insert_sql)
            .bind(&decision.org_id)
            .bind(seq)
            .bind(&decision.decision_id)
            .bind(&decision.request_id)
            .bind(&decision.actor_id_hash)
            .bind(decision.executor_id.as_deref())
            .bind(&decision.verb)
            .bind(decision.decision.as_str())
            .bind(&decision.reason_code)
            .bind(&decision.policy_version)
            .bind(decision.access_epoch)
            .bind(&decision.trace_id)
            .bind(decision.decided_at)
            .bind(decision.detail.as_deref())
            .bind(prev_hash.as_slice())
            .bind(event_hash.as_slice())
            .execute(&mut *conn)
            .await?;

        Ok(PolicyDecisionRow {
            org_id: decision.org_id.clone(),
            seq,
            decision_id: decision.decision_id.clone(),
            request_id: decision.request_id.clone(),
            actor_id_hash: decision.actor_id_hash.clone(),
            executor_id: decision.executor_id.clone(),
            verb: decision.verb.clone(),
            decision: decision.decision,
            reason_code: decision.reason_code.clone(),
            policy_version: decision.policy_version.clone(),
            access_epoch: decision.access_epoch,
            trace_id: decision.trace_id.clone(),
            decided_at: decision.decided_at,
            detail: decision.detail.clone(),
            prev_hash,
            event_hash,
        })
    }

    /// Every row for one tenant, in chain order.
    pub async fn list_for_tenant(&self, org_id: &str) -> Result<Vec<PolicyDecisionRow>> {
        let mut tx = self.database.begin_tenant_tx(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            SELECT org_id, seq, decision_id, request_id, actor_id_hash,
                   executor_id, verb, decision, reason_code, policy_version,
                   access_epoch, trace_id, decided_at, detail, prev_hash, event_hash
            FROM policy_decision_log
            WHERE org_id = ?
            ORDER BY seq ASC
            "#,
        );
        let rows = sqlx::query(&sql).bind(org_id).fetch_all(tx.as_mut()).await?;
        tx.commit().await?;
        rows.iter().map(row_to_decision).collect()
    }

    /// The newest rows of one tenant whose verb is one of `verbs`, newest
    /// first, at most `limit` (clamped to 1..=1000) of them, and only rows
    /// decided at or after `since_unix` when it is given.
    ///
    /// This is the audit listing (`ah audit data-sources`). The rows keep
    /// their chain fields, so a caller can still check them against
    /// [`Self::verify_chain`].
    pub async fn list_recent_for_verbs(
        &self,
        org_id: &str,
        verbs: &[&str],
        since_unix: Option<i64>,
        limit: i64,
    ) -> Result<Vec<PolicyDecisionRow>> {
        if verbs.is_empty() {
            return Ok(Vec::new());
        }
        let limit = limit.clamp(1, 1000);
        let placeholders = vec!["?"; verbs.len()].join(", ");
        let mut tx = self.database.begin_tenant_tx(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT org_id, seq, decision_id, request_id, actor_id_hash, \
                        executor_id, verb, decision, reason_code, policy_version, \
                        access_epoch, trace_id, decided_at, detail, prev_hash, event_hash \
                 FROM policy_decision_log \
                 WHERE org_id = ? AND verb IN ({placeholders}) AND decided_at >= ? \
                 ORDER BY seq DESC \
                 LIMIT ?"
            ),
        );
        let mut query = sqlx::query(&sql).bind(org_id);
        for verb in verbs {
            query = query.bind(*verb);
        }
        let rows = query
            .bind(since_unix.unwrap_or(i64::MIN))
            .bind(limit)
            .fetch_all(tx.as_mut())
            .await?;
        tx.commit().await?;
        rows.iter().map(row_to_decision).collect()
    }

    /// Count this tenant's ALLOW decisions for one actor and verb since
    /// `since_unix` (inclusive).
    ///
    /// This is the per-user mint rate limit's counter. Deriving it from the
    /// decision log rather than from a process-local bucket means the limit
    /// holds across replicas and survives a restart — and it cannot drift from
    /// the record, because the record *is* the counter. Denials deliberately do
    /// not count: a user being refused must not extend their own cool-off.
    pub async fn count_allows_since(
        &self,
        org_id: &str,
        actor_id_hash: &str,
        verb: &str,
        since_unix: i64,
    ) -> Result<i64> {
        let mut tx = self.database.begin_tenant_tx(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            SELECT COUNT(*) AS n FROM policy_decision_log
            WHERE org_id = ? AND actor_id_hash = ? AND verb = ?
              AND decision = 'allow' AND decided_at >= ?
            "#,
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(actor_id_hash)
            .bind(verb)
            .bind(since_unix)
            .fetch_one(tx.as_mut())
            .await?;
        tx.commit().await?;
        row.try_get::<i64, _>("n").map_err(Error::Database)
    }

    /// Recompute the tenant's hash chain from its rows.
    ///
    /// Returns `Ok(())` when every row's sequence, link and content hash agree,
    /// and the first [`ChainBreak`] otherwise. An empty log verifies trivially.
    pub async fn verify_chain(&self, org_id: &str) -> Result<std::result::Result<(), ChainBreak>> {
        let rows = self.list_for_tenant(org_id).await?;
        let mut expected_prev = GENESIS_PREV_HASH.to_vec();
        for (index, row) in rows.iter().enumerate() {
            let expected_seq = index as i64 + 1;
            if row.seq != expected_seq {
                return Ok(Err(ChainBreak::SequenceGap {
                    seq: row.seq,
                    expected: expected_seq,
                }));
            }
            if row.prev_hash != expected_prev {
                return Ok(Err(ChainBreak::BrokenLink { seq: row.seq }));
            }
            let recomputed = compute_event_hash(
                &PolicyDecision {
                    org_id: row.org_id.clone(),
                    decision_id: row.decision_id.clone(),
                    request_id: row.request_id.clone(),
                    actor_id_hash: row.actor_id_hash.clone(),
                    executor_id: row.executor_id.clone(),
                    verb: row.verb.clone(),
                    decision: row.decision,
                    reason_code: row.reason_code.clone(),
                    policy_version: row.policy_version.clone(),
                    access_epoch: row.access_epoch,
                    trace_id: row.trace_id.clone(),
                    decided_at: row.decided_at,
                    detail: row.detail.clone(),
                },
                row.seq,
                &row.prev_hash,
            );
            if recomputed != row.event_hash {
                return Ok(Err(ChainBreak::ContentTampered { seq: row.seq }));
            }
            expected_prev = row.event_hash.clone();
        }
        Ok(Ok(()))
    }
}

fn row_to_decision(row: &sqlx::any::AnyRow) -> Result<PolicyDecisionRow> {
    let decision: String = row.try_get("decision").map_err(Error::Database)?;
    Ok(PolicyDecisionRow {
        org_id: row.try_get("org_id").map_err(Error::Database)?,
        seq: row.try_get("seq").map_err(Error::Database)?,
        decision_id: row.try_get("decision_id").map_err(Error::Database)?,
        request_id: row.try_get("request_id").map_err(Error::Database)?,
        actor_id_hash: row.try_get("actor_id_hash").map_err(Error::Database)?,
        executor_id: row.try_get("executor_id").map_err(Error::Database)?,
        verb: row.try_get("verb").map_err(Error::Database)?,
        decision: PolicyDecisionOutcome::parse(&decision)?,
        reason_code: row.try_get("reason_code").map_err(Error::Database)?,
        policy_version: row.try_get("policy_version").map_err(Error::Database)?,
        access_epoch: row.try_get("access_epoch").map_err(Error::Database)?,
        trace_id: row.try_get("trace_id").map_err(Error::Database)?,
        decided_at: row.try_get("decided_at").map_err(Error::Database)?,
        detail: row.try_get("detail").map_err(Error::Database)?,
        prev_hash: row.try_get("prev_hash").map_err(Error::Database)?,
        event_hash: row.try_get("event_hash").map_err(Error::Database)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::Database;

    fn decision(tenant: &str, actor: &str, outcome: PolicyDecisionOutcome) -> PolicyDecision {
        PolicyDecision {
            org_id: tenant.to_string(),
            decision_id: uuid::Uuid::new_v4().to_string(),
            request_id: "req-1".to_string(),
            actor_id_hash: hash_actor(tenant, actor),
            executor_id: Some("byo-abc-device".to_string()),
            verb: "executor.self_enroll".to_string(),
            decision: outcome,
            reason_code: "ok".to_string(),
            policy_version: "v1".to_string(),
            access_epoch: 7,
            trace_id: "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01".to_string(),
            decided_at: 1_700_000_000,
            detail: None,
        }
    }

    #[test]
    fn actor_hash_is_tenant_scoped_and_never_contains_the_raw_id() {
        let a = hash_actor("tenant-a", "user-alice");
        let b = hash_actor("tenant-b", "user-alice");
        assert_ne!(
            a, b,
            "the same principal must pseudonymize differently per tenant"
        );
        assert_eq!(
            a,
            hash_actor("tenant-a", "user-alice"),
            "hash must be stable"
        );
        assert_eq!(a.len(), 64);
        assert!(!a.contains("alice"));
        // Length prefixing: a shifted tenant/principal split must not collide.
        assert_ne!(hash_actor("ab", "c"), hash_actor("a", "bc"));
    }

    #[test]
    fn the_unauthenticated_actor_marker_is_no_principals_pseudonym() {
        let marker = hash_unauthenticated_actor("tenant-a");

        // Same shape as a real pseudonym: a digest, never a raw value.
        assert_eq!(marker.len(), 64);
        assert!(marker.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(marker, hash_unauthenticated_actor("tenant-a"), "stable");

        // Tenant-scoped, exactly like `hash_actor`, so two organizations' logs
        // cannot be joined on "the anonymous one".
        assert_ne!(marker, hash_unauthenticated_actor("tenant-b"));

        // And — the load-bearing property — it is not the pseudonym of ANY
        // principal, including the sentinel names one might have reached for.
        for principal in [
            "",
            "anonymous",
            "unauthenticated",
            "none",
            "null",
            "nobody",
            "-",
            "single-user",
            "tenant-a",
        ] {
            assert_ne!(
                marker,
                hash_actor("tenant-a", principal),
                "the anonymous marker must not collide with hash_actor({principal:?})"
            );
        }
    }

    #[tokio::test]
    async fn append_links_rows_into_a_verifiable_per_tenant_chain() {
        let db = Database::open_in_memory().await.expect("open db");
        let store = PolicyDecisionLogStore::new(&db);

        let first = store
            .append(&decision("tenant-a", "alice", PolicyDecisionOutcome::Allow))
            .await
            .expect("append first");
        let second = store
            .append(&decision("tenant-a", "alice", PolicyDecisionOutcome::Deny))
            .await
            .expect("append second");
        // A second tenant starts its own chain at seq 1 with the genesis link.
        let other = store
            .append(&decision("tenant-b", "alice", PolicyDecisionOutcome::Allow))
            .await
            .expect("append other tenant");

        assert_eq!(first.seq, 1);
        assert_eq!(first.prev_hash, GENESIS_PREV_HASH.to_vec());
        assert_eq!(second.seq, 2);
        assert_eq!(second.prev_hash, first.event_hash);
        assert_eq!(other.seq, 1);
        assert_eq!(other.prev_hash, GENESIS_PREV_HASH.to_vec());

        assert_eq!(
            store.verify_chain("tenant-a").await.expect("verify"),
            Ok(())
        );
        assert_eq!(
            store.verify_chain("tenant-b").await.expect("verify"),
            Ok(())
        );
        assert_eq!(
            store.verify_chain("tenant-none").await.expect("verify"),
            Ok(())
        );
    }

    #[test]
    fn the_event_hash_covers_the_detail_and_keeps_detail_free_rows_unchanged() {
        let base = decision("tenant-a", "alice", PolicyDecisionOutcome::Allow);
        let without = compute_event_hash(&base, 1, &GENESIS_PREV_HASH);
        let with_empty = compute_event_hash(
            &PolicyDecision {
                detail: Some(String::new()),
                ..base.clone()
            },
            1,
            &GENESIS_PREV_HASH,
        );
        let with_detail = compute_event_hash(
            &PolicyDecision {
                detail: Some(r#"{"bytes":10}"#.to_string()),
                ..base.clone()
            },
            1,
            &GENESIS_PREV_HASH,
        );
        let with_other_detail = compute_event_hash(
            &PolicyDecision {
                detail: Some(r#"{"bytes":11}"#.to_string()),
                ..base.clone()
            },
            1,
            &GENESIS_PREV_HASH,
        );
        assert_ne!(without, with_empty, "an empty detail is not an absent one");
        assert_ne!(with_detail, with_other_detail, "the detail is hashed");
        assert_ne!(without, with_detail);

        // A row without a detail hashes exactly as before the column existed:
        // the pre-SDS6 formula, recomputed here by hand.
        let mut legacy = Sha256::new();
        legacy.update(EVENT_HASH_DOMAIN);
        legacy.update(GENESIS_PREV_HASH);
        legacy.update(1i64.to_be_bytes());
        legacy.update(base.access_epoch.to_be_bytes());
        legacy.update(base.decided_at.to_be_bytes());
        for field in [
            base.org_id.as_str(),
            base.decision_id.as_str(),
            base.request_id.as_str(),
            base.actor_id_hash.as_str(),
            base.executor_id.as_deref().unwrap_or(""),
            base.verb.as_str(),
            base.decision.as_str(),
            base.reason_code.as_str(),
            base.policy_version.as_str(),
            base.trace_id.as_str(),
        ] {
            legacy.update((field.len() as u64).to_be_bytes());
            legacy.update(field.as_bytes());
        }
        legacy.update([1u8]);
        assert_eq!(without, legacy.finalize().to_vec());
    }

    #[tokio::test]
    async fn a_detail_round_trips_verifies_and_lists_newest_first_by_verb() {
        let db = Database::open_in_memory().await.expect("open db");
        let store = PolicyDecisionLogStore::new(&db);
        let mut read = decision("tenant-a", "alice", PolicyDecisionOutcome::Allow);
        read.verb = "data-source.read".to_string();
        read.detail = Some(r#"{"items":["s-1"],"bytes":42}"#.to_string());
        read.decided_at = 2_000;
        let mut other = decision("tenant-a", "alice", PolicyDecisionOutcome::Allow);
        other.decided_at = 2_001;
        let mut denied = read.clone();
        denied.decision_id = uuid::Uuid::new_v4().to_string();
        denied.decision = PolicyDecisionOutcome::Deny;
        denied.detail = None;
        denied.decided_at = 2_002;
        for row in [&read, &other, &denied] {
            store.append(row).await.expect("append");
        }
        assert_eq!(
            store.verify_chain("tenant-a").await.expect("verify"),
            Ok(())
        );

        let listed = store
            .list_recent_for_verbs("tenant-a", &["data-source.read"], None, 10)
            .await
            .expect("list");
        assert_eq!(listed.len(), 2, "the other verb is not listed");
        assert_eq!(listed[0].seq, 3, "newest first");
        assert_eq!(listed[0].detail, None);
        assert_eq!(listed[1].detail, read.detail);
        let since = store
            .list_recent_for_verbs("tenant-a", &["data-source.read"], Some(2_001), 10)
            .await
            .expect("list since");
        assert_eq!(since.len(), 1);
        let limited = store
            .list_recent_for_verbs("tenant-a", &["data-source.read"], None, 1)
            .await
            .expect("list limited");
        assert_eq!(limited.len(), 1);
        assert!(
            store
                .list_recent_for_verbs("tenant-a", &[], None, 10)
                .await
                .expect("no verbs")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn the_table_refuses_update_and_delete() {
        let db = Database::open_in_memory().await.expect("open db");
        let store = PolicyDecisionLogStore::new(&db);
        store
            .append(&decision("tenant-a", "alice", PolicyDecisionOutcome::Allow))
            .await
            .expect("append");

        let update = sqlx::query("UPDATE policy_decision_log SET decision = 'allow'")
            .execute(db.pool())
            .await;
        assert!(update.is_err(), "append-only table must refuse UPDATE");
        let delete = sqlx::query("DELETE FROM policy_decision_log").execute(db.pool()).await;
        assert!(delete.is_err(), "append-only table must refuse DELETE");

        // The refusals left the evidence intact.
        assert_eq!(
            store.list_for_tenant("tenant-a").await.expect("list").len(),
            1
        );
    }

    #[tokio::test]
    async fn count_allows_since_counts_only_this_actors_allows_in_window() {
        let db = Database::open_in_memory().await.expect("open db");
        let store = PolicyDecisionLogStore::new(&db);

        let mut old_allow = decision("tenant-a", "alice", PolicyDecisionOutcome::Allow);
        old_allow.decided_at = 1_000;
        store.append(&old_allow).await.expect("append old");

        let mut recent_allow = decision("tenant-a", "alice", PolicyDecisionOutcome::Allow);
        recent_allow.decided_at = 5_000;
        store.append(&recent_allow).await.expect("append recent");

        let mut recent_deny = decision("tenant-a", "alice", PolicyDecisionOutcome::Deny);
        recent_deny.decided_at = 5_001;
        store.append(&recent_deny).await.expect("append deny");

        let mut other_actor = decision("tenant-a", "bob", PolicyDecisionOutcome::Allow);
        other_actor.decided_at = 5_002;
        store.append(&other_actor).await.expect("append other actor");

        let alice = hash_actor("tenant-a", "alice");
        assert_eq!(
            store
                .count_allows_since("tenant-a", &alice, "executor.self_enroll", 4_000)
                .await
                .expect("count"),
            1,
            "only the in-window allow for this actor counts"
        );
        assert_eq!(
            store
                .count_allows_since("tenant-a", &alice, "executor.self_enroll", 0)
                .await
                .expect("count"),
            2
        );
        assert_eq!(
            store
                .count_allows_since("tenant-a", &alice, "executor.admin", 0)
                .await
                .expect("count"),
            0,
            "the limit is per-verb"
        );
    }

    /// The append takes the SQLite writer lock with its first statement, so a
    /// concurrent writer that commits while the append is waiting delays it
    /// instead of failing it. A deferred transaction that read the head first
    /// would hold a read snapshot the concurrent commit invalidates, and its
    /// promotion to a writer would fail at once with SQLITE_BUSY ("database is
    /// locked"), which the busy timeout cannot wait out.
    #[tokio::test]
    async fn append_waits_for_a_concurrent_sqlite_writer() {
        let temp = tempfile::tempdir().expect("create SQLite test directory");
        let database_url = format!("sqlite:{}", temp.path().join("state.db").display());
        let db = Database::open(
            &database_url,
            &crate::PoolConfig {
                min_connections: 1,
                max_connections: 2,
                ..crate::PoolConfig::default()
            },
        )
        .await
        .expect("open file-backed SQLite database");
        let store = PolicyDecisionLogStore::new(&db);
        let first = store
            .append(&decision("tenant-a", "alice", PolicyDecisionOutcome::Allow))
            .await
            .expect("append the first decision");

        let mut blocker = db.pool().acquire().await.expect("acquire writer connection");
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut *blocker)
            .await
            .expect("acquire SQLite writer lock");
        sqlx::query(
            "INSERT INTO org_executor_policies (org_id, access_epoch, updated_at) \
             VALUES ('tenant-a', 3, 1)",
        )
        .execute(&mut *blocker)
        .await
        .expect("stage a concurrent write");

        let concurrent = decision("tenant-a", "alice", PolicyDecisionOutcome::Deny);
        let append = store.append(&concurrent);
        let release_writer = async {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            sqlx::query("COMMIT")
                .execute(&mut *blocker)
                .await
                .expect("commit concurrent writer");
        };
        let (second, ()) = tokio::join!(append, release_writer);
        let second = second.unwrap_or_else(|error| {
            panic!("a write-first append must wait for the active writer: {error}")
        });
        drop(blocker);

        assert_eq!(second.seq, 2);
        assert_eq!(second.prev_hash, first.event_hash);
        assert_eq!(
            store.verify_chain("tenant-a").await.expect("verify"),
            Ok(())
        );
        let committed: i64 =
            sqlx::query_scalar("SELECT access_epoch FROM org_executor_policies WHERE org_id = ?")
                .bind("tenant-a")
                .fetch_one(db.pool())
                .await
                .expect("read the concurrent writer's row");
        assert_eq!(committed, 3, "the concurrent writer committed too");
    }
}
