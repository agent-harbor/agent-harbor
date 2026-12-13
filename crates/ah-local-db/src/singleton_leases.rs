// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Database leases with fencing terms for the jobs exactly one hub replica
//! runs at a time — `specs/Durable-Execution-State-and-HA.md` § 10
//! (FHA-AREQ8), milestone FHA-M8 of
//! `milestones/2026-12-01-Hub-HA-On-PostgreSQL.milestones.org` (gap G5) — and
//! Durable-HA M17's single inventory worker per cloud account.
//!
//! Both tables follow the discipline of the M4 shard leases
//! ([`crate::ShardStore`]):
//!
//! - **Leaderless claim.** One conditional `UPDATE` whose `WHERE` holds the
//!   claimability predicate (unowned, or the deadline passed in database
//!   time). Of two replicas claiming at once exactly one matches; the claim
//!   bumps the term.
//! - **Database time.** Deadlines are computed and compared with
//!   [`crate::db_time`], never a host clock.
//! - **Fencing.** Renewal and release are conditional on `(owner_node, term)`,
//!   so a holder that lost its lease (it stalled past the deadline and a peer
//!   claimed) learns so at its next renewal and stops. Every external effect
//!   the job takes carries its term, so an effect from a stale holder is
//!   recognisable.
//!
//! A holder that still holds the lease when it claims again keeps its term:
//! claiming is idempotent for the owner, so a renewal lost to a transient
//! error is repaired by the next claim without a term bump.

use sqlx::{AnyPool, Row};

use crate::db_time::db_now_plus;
use crate::dialect::portable;

/// A held lease: the holder and the fencing term its effects carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LeaseTerm(pub i64);

/// The claim/renew/release core shared by the lease tables. `key` names the
/// key columns, bound in order; `term` the fencing-term column.
struct TermLeaseTable {
    table: &'static str,
    key: &'static [&'static str],
    term: &'static str,
}

impl TermLeaseTable {
    fn key_predicate(&self) -> String {
        self.key
            .iter()
            .map(|column| format!("{column} = ?"))
            .collect::<Vec<_>>()
            .join(" AND ")
    }

    async fn ensure(&self, pool: &AnyPool, key: &[&str]) -> crate::Result<()> {
        let columns = self.key.join(", ");
        let placeholders = vec!["?"; self.key.len()].join(", ");
        let sql = portable(
            pool,
            &format!(
                "INSERT INTO {table} ({columns}) VALUES ({placeholders}) \
                 ON CONFLICT ({columns}) DO NOTHING",
                table = self.table
            ),
        )
        .await?;
        let mut query = sqlx::query(&sql);
        for value in key {
            query = query.bind(*value);
        }
        query.execute(pool).await?;
        Ok(())
    }

    /// Claim for `node_id`, or keep it if `node_id` already holds it. Returns
    /// the term held, or `None` when a live peer holds it.
    async fn claim(
        &self,
        pool: &AnyPool,
        key: &[&str],
        node_id: &str,
        ttl_secs: i64,
    ) -> crate::Result<Option<LeaseTerm>> {
        self.ensure(pool, key).await?;
        let now = db_now_plus(pool, 0).await?;
        let deadline = db_now_plus(pool, ttl_secs).await?;
        let (table, term, keys) = (self.table, self.term, self.key_predicate());
        // Still ours: extend without a bump.
        let keep = portable(
            pool,
            &format!(
                "UPDATE {table} SET lease_deadline = ? \
                 WHERE {keys} AND owner_node = ? AND lease_deadline >= ?"
            ),
        )
        .await?;
        let mut query = sqlx::query(&keep).bind(&deadline);
        for value in key {
            query = query.bind(*value);
        }
        let kept = query.bind(node_id).bind(&now).execute(pool).await?.rows_affected() == 1;
        if !kept {
            let take = portable(
                pool,
                &format!(
                    "UPDATE {table} SET owner_node = ?, {term} = {term} + 1, lease_deadline = ? \
                     WHERE {keys} AND (owner_node IS NULL OR lease_deadline IS NULL \
                                       OR lease_deadline < ?)"
                ),
            )
            .await?;
            let mut query = sqlx::query(&take).bind(node_id).bind(&deadline);
            for value in key {
                query = query.bind(*value);
            }
            if query.bind(&now).execute(pool).await?.rows_affected() != 1 {
                return Ok(None);
            }
        }
        let read = portable(
            pool,
            &format!("SELECT owner_node, {term} AS term FROM {table} WHERE {keys}"),
        )
        .await?;
        let mut query = sqlx::query(&read);
        for value in key {
            query = query.bind(*value);
        }
        let row = query.fetch_one(pool).await?;
        let owner: Option<String> = row.try_get("owner_node")?;
        Ok((owner.as_deref() == Some(node_id)).then(|| LeaseTerm(row.get("term"))))
    }

    /// Extend the lease, fenced on `(node_id, term)`. `false` when it was lost.
    async fn renew(
        &self,
        pool: &AnyPool,
        key: &[&str],
        node_id: &str,
        term: LeaseTerm,
        ttl_secs: i64,
    ) -> crate::Result<bool> {
        let now = db_now_plus(pool, 0).await?;
        let deadline = db_now_plus(pool, ttl_secs).await?;
        let (table, term_column, keys) = (self.table, self.term, self.key_predicate());
        // An expired lease is not renewed even if no peer took it yet: the
        // holder stalled past its deadline, and a peer may be about to claim.
        let sql = portable(
            pool,
            &format!(
                "UPDATE {table} SET lease_deadline = ? \
                 WHERE {keys} AND owner_node = ? AND {term_column} = ? AND lease_deadline >= ?"
            ),
        )
        .await?;
        let mut query = sqlx::query(&sql).bind(&deadline);
        for value in key {
            query = query.bind(*value);
        }
        Ok(query.bind(node_id).bind(term.0).bind(&now).execute(pool).await?.rows_affected() == 1)
    }

    /// Give the lease up so a peer can claim at once (a graceful drain).
    async fn release(
        &self,
        pool: &AnyPool,
        key: &[&str],
        node_id: &str,
        term: LeaseTerm,
    ) -> crate::Result<bool> {
        let (table, term_column, keys) = (self.table, self.term, self.key_predicate());
        let sql = portable(
            pool,
            &format!(
                "UPDATE {table} SET owner_node = NULL, lease_deadline = NULL \
                 WHERE {keys} AND owner_node = ? AND {term_column} = ?"
            ),
        )
        .await?;
        let mut query = sqlx::query(&sql);
        for value in key {
            query = query.bind(*value);
        }
        Ok(query.bind(node_id).bind(term.0).execute(pool).await?.rows_affected() == 1)
    }
}

const SINGLETONS: TermLeaseTable = TermLeaseTable {
    table: "singleton_leases",
    key: &["deployment_id", "job"],
    term: "term",
};

const INVENTORIES: TermLeaseTable = TermLeaseTable {
    table: "inventory_leases",
    key: &["provider", "account", "region", "deployment_id"],
    term: "epoch",
};

/// The `singleton_leases` table: one lease per `(deployment, job)`.
#[derive(Clone)]
pub struct SingletonLeaseStore {
    pool: AnyPool,
    deployment_id: String,
}

// Read-routing policy (§4): a lease read off a lagging standby could let two
// replicas run one singleton. Strong reads only.
impl crate::connection::RoutedReads for SingletonLeaseStore {
    const READ_CONSISTENCY: crate::connection::ReadConsistency =
        crate::connection::ReadConsistency::Strong;
}

impl SingletonLeaseStore {
    pub fn new(pool: &AnyPool, deployment_id: impl Into<String>) -> Self {
        Self {
            pool: pool.clone(),
            deployment_id: deployment_id.into(),
        }
    }

    pub async fn claim(
        &self,
        job: &str,
        node_id: &str,
        ttl_secs: i64,
    ) -> crate::Result<Option<LeaseTerm>> {
        SINGLETONS
            .claim(&self.pool, &[&self.deployment_id, job], node_id, ttl_secs)
            .await
    }

    pub async fn renew(
        &self,
        job: &str,
        node_id: &str,
        term: LeaseTerm,
        ttl_secs: i64,
    ) -> crate::Result<bool> {
        SINGLETONS
            .renew(
                &self.pool,
                &[&self.deployment_id, job],
                node_id,
                term,
                ttl_secs,
            )
            .await
    }

    pub async fn release(&self, job: &str, node_id: &str, term: LeaseTerm) -> crate::Result<bool> {
        SINGLETONS.release(&self.pool, &[&self.deployment_id, job], node_id, term).await
    }

    /// Begin the transaction an effect of `token`'s job is written in, fenced
    /// on the token (FHA-AREQ8: every external effect of a singleton job
    /// carries its term).
    ///
    /// Inside the new transaction the job's lease row is read (and, on
    /// PostgreSQL, locked `FOR UPDATE`, so a takeover cannot commit between
    /// this check and the caller's writes) and must still name the token's
    /// node at the token's term with a deadline not yet passed in database
    /// time. Returns the open transaction when it does, for the caller to
    /// write its effect in and commit; returns `None`, having begun nothing
    /// lasting, when the token is stale: a peer took the job over, or this
    /// holder stalled past its deadline.
    pub async fn begin_fenced(
        &self,
        token: &FencingToken,
    ) -> crate::Result<Option<sqlx::Transaction<'static, sqlx::Any>>> {
        let mut tx = self.pool.begin().await?;
        let now = crate::db_time::db_now_conn(tx.as_mut()).await?;
        let lock = if crate::db_time::conn_is_postgres(tx.as_mut()) {
            " FOR UPDATE"
        } else {
            // SQLite serializes writers; the caller's first write takes the
            // database lock, and no takeover can commit in between.
            ""
        };
        let sql = crate::dialect::portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT 1 AS held FROM singleton_leases \
                 WHERE deployment_id = ? AND job = ? AND owner_node = ? AND term = ? \
                   AND lease_deadline >= ?{lock}"
            ),
        );
        let held = sqlx::query(&sql)
            .bind(&self.deployment_id)
            .bind(&token.job)
            .bind(&token.node_id)
            .bind(token.term.0)
            .bind(&now)
            .fetch_optional(tx.as_mut())
            .await?
            .is_some();
        if held {
            Ok(Some(tx))
        } else {
            tx.rollback().await?;
            Ok(None)
        }
    }
}

/// A held singleton lease as every effect of its job presents it: the job,
/// the holder and the fencing term it holds the lease at
/// ([`SingletonLeaseStore::begin_fenced`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FencingToken {
    pub job: String,
    pub node_id: String,
    pub term: LeaseTerm,
}

/// One cloud account's inventory scope (Durable-HA M17).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct InventoryScope {
    pub provider: String,
    pub account: String,
    pub region: String,
}

/// The `inventory_leases` table: the single inventory worker per
/// `(provider, account, region, deployment)` (Durable-HA M17).
pub struct InventoryLeaseStore {
    pool: AnyPool,
    deployment_id: String,
}

impl crate::connection::RoutedReads for InventoryLeaseStore {
    const READ_CONSISTENCY: crate::connection::ReadConsistency =
        crate::connection::ReadConsistency::Strong;
}

impl InventoryLeaseStore {
    pub fn new(pool: &AnyPool, deployment_id: impl Into<String>) -> Self {
        Self {
            pool: pool.clone(),
            deployment_id: deployment_id.into(),
        }
    }

    fn key<'a>(&'a self, scope: &'a InventoryScope) -> [&'a str; 4] {
        [
            &scope.provider,
            &scope.account,
            &scope.region,
            &self.deployment_id,
        ]
    }

    pub async fn claim(
        &self,
        scope: &InventoryScope,
        node_id: &str,
        ttl_secs: i64,
    ) -> crate::Result<Option<LeaseTerm>> {
        INVENTORIES.claim(&self.pool, &self.key(scope), node_id, ttl_secs).await
    }

    pub async fn renew(
        &self,
        scope: &InventoryScope,
        node_id: &str,
        term: LeaseTerm,
        ttl_secs: i64,
    ) -> crate::Result<bool> {
        INVENTORIES.renew(&self.pool, &self.key(scope), node_id, term, ttl_secs).await
    }

    pub async fn release(
        &self,
        scope: &InventoryScope,
        node_id: &str,
        term: LeaseTerm,
    ) -> crate::Result<bool> {
        INVENTORIES.release(&self.pool, &self.key(scope), node_id, term).await
    }

    /// The account's shared list budget, per minute.
    pub async fn rate_budget_per_min(&self, scope: &InventoryScope) -> crate::Result<Option<i64>> {
        let sql = portable(
            &self.pool,
            "SELECT rate_budget_per_min FROM inventory_leases \
             WHERE provider = ? AND account = ? AND region = ? AND deployment_id = ?",
        )
        .await?;
        let mut query = sqlx::query(&sql);
        for value in self.key(scope) {
            query = query.bind(value);
        }
        Ok(query
            .fetch_optional(&self.pool)
            .await?
            .map(|row| row.get("rate_budget_per_min")))
    }
}

/// The outcome of [`PrewarmClaimStore::claim_fenced`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FencedClaim {
    /// This call claimed the key: warm it.
    Claimed,
    /// The key was claimed before: someone warms it already.
    AlreadyClaimed,
    /// The token no longer holds the job's lease: nothing was written.
    Fenced,
}

/// The `prewarm_claims` table: at most one warm per warm key (FHA-M8). The
/// pre-warmer claims a key before asking the cloud for capacity, instead of
/// listing the cloud's instances and creating one when none is found, which
/// two pre-warmers can both do at once.
pub struct PrewarmClaimStore {
    pool: AnyPool,
}

impl crate::connection::RoutedReads for PrewarmClaimStore {
    const READ_CONSISTENCY: crate::connection::ReadConsistency =
        crate::connection::ReadConsistency::Strong;
}

impl PrewarmClaimStore {
    pub fn new(pool: &AnyPool) -> Self {
        Self { pool: pool.clone() }
    }

    /// Claim `warm_key`. `true` when this call created the claim and the
    /// caller is to warm; `false` when the key was already claimed.
    pub async fn claim(&self, warm_key: &str, org_id: &str) -> crate::Result<bool> {
        let now = db_now_plus(&self.pool, 0).await?;
        let sql = portable(
            &self.pool,
            "INSERT INTO prewarm_claims (warm_key, org_id, claimed_at) VALUES (?, ?, ?) \
             ON CONFLICT (warm_key) DO NOTHING",
        )
        .await?;
        Ok(sqlx::query(&sql)
            .bind(warm_key)
            .bind(org_id)
            .bind(&now)
            .execute(&self.pool)
            .await?
            .rows_affected()
            == 1)
    }

    /// [`Self::claim`], fenced on the pre-warm job's lease: the claim, which
    /// gates the cloud create, is written only while `token` still holds the
    /// lease at its term ([`SingletonLeaseStore::begin_fenced`]). A replica
    /// that lost the job, even one that has not noticed yet, warms nothing.
    pub async fn claim_fenced(
        &self,
        leases: &SingletonLeaseStore,
        token: &FencingToken,
        warm_key: &str,
        org_id: &str,
    ) -> crate::Result<FencedClaim> {
        let Some(mut tx) = leases.begin_fenced(token).await? else {
            return Ok(FencedClaim::Fenced);
        };
        let now = crate::db_time::db_now_conn(tx.as_mut()).await?;
        let sql = crate::dialect::portable_conn(
            tx.as_mut(),
            "INSERT INTO prewarm_claims (warm_key, org_id, claimed_at) VALUES (?, ?, ?) \
             ON CONFLICT (warm_key) DO NOTHING",
        );
        let inserted = sqlx::query(&sql)
            .bind(warm_key)
            .bind(org_id)
            .bind(&now)
            .execute(tx.as_mut())
            .await?
            .rows_affected()
            == 1;
        tx.commit().await?;
        Ok(if inserted {
            FencedClaim::Claimed
        } else {
            FencedClaim::AlreadyClaimed
        })
    }

    /// Give a claim up after its warm failed, so a later tick retries it.
    pub async fn release(&self, warm_key: &str) -> crate::Result<()> {
        let sql = portable(&self.pool, "DELETE FROM prewarm_claims WHERE warm_key = ?").await?;
        sqlx::query(&sql).bind(warm_key).execute(&self.pool).await?;
        Ok(())
    }
}

/// The `effect_claims` table: effects a hub takes at most once, whichever
/// replica gets to them first (FHA-M8 G5). The first kind is
/// [`EffectClaimStore::CAMPAIGN_SPAN`].
pub struct EffectClaimStore {
    pool: AnyPool,
}

impl crate::connection::RoutedReads for EffectClaimStore {
    const READ_CONSISTENCY: crate::connection::ReadConsistency =
        crate::connection::ReadConsistency::Strong;
}

impl EffectClaimStore {
    /// The `ah.campaign` span of a campaign, keyed by its root session id.
    pub const CAMPAIGN_SPAN: &'static str = "campaign-span";

    pub fn new(pool: &AnyPool) -> Self {
        Self { pool: pool.clone() }
    }

    /// Claim the effect `(kind, key)`. `true` when this call created the
    /// claim and the caller is to take the effect; `false` when some replica
    /// claimed it before.
    pub async fn claim(&self, kind: &str, key: &str) -> crate::Result<bool> {
        let now = db_now_plus(&self.pool, 0).await?;
        let sql = portable(
            &self.pool,
            "INSERT INTO effect_claims (kind, claim_key, claimed_at) VALUES (?, ?, ?) \
             ON CONFLICT (kind, claim_key) DO NOTHING",
        )
        .await?;
        Ok(sqlx::query(&sql)
            .bind(kind)
            .bind(key)
            .bind(&now)
            .execute(&self.pool)
            .await?
            .rows_affected()
            == 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Database;

    async fn expire(db: &Database, table: &str) {
        let past = db_now_plus(db.pool(), -3600).await.unwrap();
        sqlx::query(&format!("UPDATE {table} SET lease_deadline = ?"))
            .bind(&past)
            .execute(db.pool())
            .await
            .unwrap();
    }

    /// Fails if two replicas can hold one singleton at once, if the holder's
    /// re-claim bumps its term, or if a peer cannot take an expired lease at
    /// a higher term.
    #[tokio::test]
    async fn one_holder_at_a_time_and_each_takeover_bumps_the_term() {
        let db = Database::open_in_memory().await.unwrap();
        let leases = SingletonLeaseStore::new(db.pool(), "d");
        let a = leases.claim("prewarm", "a", 30).await.unwrap().expect("a claims");
        assert_eq!(
            leases.claim("prewarm", "b", 30).await.unwrap(),
            None,
            "b is fenced out"
        );
        assert_eq!(
            leases.claim("prewarm", "a", 30).await.unwrap(),
            Some(a),
            "the holder keeps its term"
        );
        assert!(leases.renew("prewarm", "a", a, 30).await.unwrap());
        // Other jobs and deployments are independent leases.
        assert!(leases.claim("history-sync", "b", 30).await.unwrap().is_some());
        assert!(
            SingletonLeaseStore::new(db.pool(), "other")
                .claim("prewarm", "b", 30)
                .await
                .unwrap()
                .is_some()
        );

        expire(&db, "singleton_leases").await;
        assert!(
            !leases.renew("prewarm", "a", a, 30).await.unwrap(),
            "an expired lease is not renewed"
        );
        let b = leases.claim("prewarm", "b", 30).await.unwrap().expect("b takes over");
        assert!(b.0 > a.0, "the takeover bumps the term: {a:?} -> {b:?}");
        assert!(
            !leases.renew("prewarm", "a", a, 30).await.unwrap(),
            "a is fenced"
        );
        assert!(
            !leases.release("prewarm", "a", a).await.unwrap(),
            "a cannot release b's"
        );
        assert!(leases.release("prewarm", "b", b).await.unwrap());
        let a2 = leases.claim("prewarm", "a", 30).await.unwrap().expect("released: claimable");
        assert!(a2.0 > b.0);
    }

    /// Durable-HA M17: one inventory worker per (provider, account, region),
    /// reclaimed by a peer when the holder's lease expires.
    #[tokio::test]
    async fn inventory_lease_single_worker_per_account_region() {
        let db = Database::open_in_memory().await.unwrap();
        let leases = InventoryLeaseStore::new(db.pool(), "d");
        let scope = |region: &str| InventoryScope {
            provider: "aws".into(),
            account: "123".into(),
            region: region.into(),
        };
        let a = leases.claim(&scope("eu"), "a", 30).await.unwrap().expect("a lists eu");
        assert_eq!(leases.claim(&scope("eu"), "b", 30).await.unwrap(), None);
        assert!(leases.claim(&scope("us"), "b", 30).await.unwrap().is_some());
        assert_eq!(
            leases.rate_budget_per_min(&scope("eu")).await.unwrap(),
            Some(60)
        );
        expire(&db, "inventory_leases").await;
        let b = leases.claim(&scope("eu"), "b", 30).await.unwrap().expect("b reclaims");
        assert!(b.0 > a.0);
        assert!(!leases.renew(&scope("eu"), "a", a, 30).await.unwrap());
    }

    /// Fails if a warm key can be claimed twice, or a released claim cannot
    /// be claimed again.
    #[tokio::test]
    async fn a_warm_key_is_claimed_once_until_released() {
        let db = Database::open_in_memory().await.unwrap();
        let claims = PrewarmClaimStore::new(db.pool());
        assert!(claims.claim("task-1-100", "org").await.unwrap());
        assert!(!claims.claim("task-1-100", "org").await.unwrap());
        assert!(claims.claim("task-1-200", "org").await.unwrap());
        claims.release("task-1-100").await.unwrap();
        assert!(claims.claim("task-1-100", "org").await.unwrap());
    }

    /// FHA-AREQ8: a singleton job's effect carries its term, and a holder
    /// whose term is stale has its effect refused. Replica `a` held the
    /// pre-warm job at a term and stalled; `b` took the job over at a higher
    /// term. `a`'s claim, which would gate a cloud create, is refused and
    /// writes nothing; `b`'s, at the current term, goes through. A holder
    /// whose own lease lapsed with no successor yet is refused too.
    ///
    /// Fails if the fence is removed: `a`'s stale claim would be written and
    /// `a` would warm a fire that `b` warms as well.
    #[tokio::test]
    async fn a_stale_term_holders_effect_is_refused() {
        let db = Database::open_in_memory().await.unwrap();
        let leases = SingletonLeaseStore::new(db.pool(), "d");
        let claims = PrewarmClaimStore::new(db.pool());
        let token = |node: &str, term: LeaseTerm| FencingToken {
            job: "prewarm".into(),
            node_id: node.into(),
            term,
        };

        let a_term = leases.claim("prewarm", "a", 30).await.unwrap().expect("a holds");
        expire(&db, "singleton_leases").await;
        // `a`'s own lease lapsed and nobody took over: still refused.
        assert_eq!(
            claims
                .claim_fenced(&leases, &token("a", a_term), "fire-1", "org")
                .await
                .unwrap(),
            FencedClaim::Fenced,
            "a lapsed holder's effect is refused"
        );
        let b_term = leases.claim("prewarm", "b", 30).await.unwrap().expect("b takes over");
        assert!(b_term.0 > a_term.0);
        assert_eq!(
            claims
                .claim_fenced(&leases, &token("a", a_term), "fire-1", "org")
                .await
                .unwrap(),
            FencedClaim::Fenced,
            "the stale holder's effect is refused"
        );
        assert_eq!(
            claims
                .claim_fenced(&leases, &token("b", b_term), "fire-1", "org")
                .await
                .unwrap(),
            FencedClaim::Claimed,
            "the current holder's effect is written"
        );
        assert_eq!(
            claims
                .claim_fenced(&leases, &token("b", b_term), "fire-1", "org")
                .await
                .unwrap(),
            FencedClaim::AlreadyClaimed
        );
        // `a`'s refused attempts wrote nothing: the only claim is `b`'s.
        let rows: i64 = sqlx::query("SELECT COUNT(*) AS n FROM prewarm_claims")
            .fetch_one(db.pool())
            .await
            .unwrap()
            .get("n");
        assert_eq!(rows, 1);
    }

    /// Fails if an effect can be claimed twice across replicas, or if two
    /// kinds or keys share one claim.
    #[tokio::test]
    async fn an_effect_is_claimed_once_across_replicas() {
        let db = Database::open_in_memory().await.unwrap();
        // Two stores over one database stand for two replicas.
        let (on_a, on_b) = (
            EffectClaimStore::new(db.pool()),
            EffectClaimStore::new(db.pool()),
        );
        let kind = EffectClaimStore::CAMPAIGN_SPAN;
        assert!(on_a.claim(kind, "root-1").await.unwrap());
        assert!(
            !on_b.claim(kind, "root-1").await.unwrap(),
            "the peer skips it"
        );
        assert!(
            !on_a.claim(kind, "root-1").await.unwrap(),
            "and so does a retry"
        );
        assert!(
            on_b.claim(kind, "root-2").await.unwrap(),
            "another key is its own"
        );
        assert!(
            on_a.claim("other-kind", "root-1").await.unwrap(),
            "another kind too"
        );
    }
}
