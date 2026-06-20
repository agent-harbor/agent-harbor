// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Internal owner routing — Durable-Execution-State-and-HA M5 (§4
//! "Routing — any-replica ingress + internal owner routing").
//!
//! Correctness must NOT depend on sticky load-balancer sessions or
//! client-facing `307` redirects. **Any replica may accept any request**; the
//! real request path is:
//!
//! 1. the receiving replica authenticates and authorizes the request;
//! 2. it looks up the current shard `owner_node` + `epoch` ([`crate`]'s
//!    [`ah_local_db::ShardStore`]);
//! 3. if it is not the owner, it **proxies over authenticated internal RPC** to
//!    the owner — NOT a client redirect ([`InternalTransport`]);
//! 4. on a **stale-owner** response it refreshes ownership and **retries once**.
//!
//! Sticky LB hashing on the shard key is allowed only as an optimization; the
//! durable owner lookup is the reliability mechanism.
//!
//! **The internal forward is itself authenticated.** The proxied call carries a
//! [`SignedServicePrincipal`] (a service-key HMAC over the request context) +
//! the original authorization context — **not a user-controlled forwarded
//! header**. For **destructive/privileged** actions the receiving owner
//! re-checks current membership/permissions against the DB
//! ([`MembershipChecker`]), not a cached role or the forwarded claim — a
//! forwarded request is an authenticated *hint*, never the authorization.

use std::sync::Arc;

use ah_local_db::{AnyPool, ShardStore, TeamMembershipStore};
use async_trait::async_trait;
use hmac::{Hmac, Mac};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

/// The authorization context carried with an internal forward (§4 "the original
/// authorization context"). It is an authenticated *hint*: the receiving owner
/// re-checks membership for destructive actions rather than trusting it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizationContext {
    pub tenant_id: String,
    pub org_id: String,
    /// The acting user/principal (e.g. platform user id).
    pub user_id: String,
    /// The team the mutation targets.
    pub team_id: String,
    /// The role the receiving replica believes the user holds — a HINT only,
    /// never the authorization for a destructive action.
    pub claimed_role: String,
}

/// Whether an internal request is a destructive/privileged action that triggers
/// a live membership re-check at the owner (§4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionKind {
    /// A read or non-privileged action: the signed principal is sufficient.
    ReadOnly,
    /// A destructive/privileged action: the owner re-checks live membership.
    Destructive,
}

/// A team-scoped mutation request proxied to the shard owner.
#[derive(Debug, Clone)]
pub struct OwnerRequest {
    pub cell_id: String,
    pub shard_id: String,
    pub authz: AuthorizationContext,
    pub action: ActionKind,
    /// The action verb (e.g. "delete_session", "list_sessions").
    pub verb: String,
    /// JSON request body.
    pub body: Option<String>,
    /// The shard epoch the caller believes is current (used to detect a
    /// stale-owner race on the owner side).
    pub expected_epoch: i64,
}

/// The owner's response to a proxied request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnerResponse {
    /// The owner executed the action; JSON result.
    Ok(String),
    /// The receiving node is no longer the owner / the epoch moved on — the
    /// caller must refresh ownership and retry once (§4).
    StaleOwner,
    /// The forwarded request did not carry a valid signed service principal.
    Unauthenticated,
    /// The live membership re-check failed for a destructive action.
    Forbidden,
}

/// A signed service principal (§4): an HMAC over the request context with the
/// fleet's shared service key. It proves the forward came from a fleet replica,
/// not a user-controlled forwarded header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedServicePrincipal {
    /// The signing replica's node id.
    pub from_node: String,
    /// Hex HMAC-SHA256 over the canonical request context.
    pub signature: String,
}

/// Signs + verifies [`SignedServicePrincipal`]s with the fleet's shared service
/// key. The key is a short-lived/rotated fleet secret (NOT a user credential and
/// NOT carried in any durable payload).
#[derive(Clone)]
pub struct ServiceKey {
    key: Arc<Vec<u8>>,
}

impl ServiceKey {
    pub fn new(key: impl Into<Vec<u8>>) -> Self {
        Self { key: Arc::new(key.into()) }
    }

    /// The canonical string the HMAC covers — binds the principal to the exact
    /// tenant/org/user/team/action/shard so a signature cannot be replayed for a
    /// different request.
    fn canonical(req: &OwnerRequest) -> String {
        format!(
            "{}|{}|{}|{}|{}|{}|{}|{}|{}",
            req.cell_id,
            req.shard_id,
            req.authz.tenant_id,
            req.authz.org_id,
            req.authz.user_id,
            req.authz.team_id,
            req.verb,
            match req.action {
                ActionKind::ReadOnly => "ro",
                ActionKind::Destructive => "destructive",
            },
            req.expected_epoch,
        )
    }

    /// Sign the request context, producing the principal a forward carries.
    pub fn sign(&self, from_node: &str, req: &OwnerRequest) -> SignedServicePrincipal {
        let mut mac = HmacSha256::new_from_slice(&self.key).expect("HMAC accepts any key length");
        mac.update(Self::canonical(req).as_bytes());
        let sig = mac.finalize().into_bytes();
        SignedServicePrincipal {
            from_node: from_node.to_string(),
            signature: hex::encode(sig),
        }
    }

    /// Verify a principal against the request context. Constant-time via the
    /// `hmac` crate's `verify_slice`.
    pub fn verify(&self, principal: &SignedServicePrincipal, req: &OwnerRequest) -> bool {
        let Ok(expected) = hex::decode(&principal.signature) else {
            return false;
        };
        let mut mac = HmacSha256::new_from_slice(&self.key).expect("HMAC accepts any key length");
        mac.update(Self::canonical(req).as_bytes());
        mac.verify_slice(&expected).is_ok()
    }
}

/// Live membership/permission authority (§4): the owner re-checks this against
/// the DB for destructive actions rather than trusting a forwarded role.
#[async_trait]
pub trait MembershipChecker: Send + Sync {
    /// `true` iff `user_id` is currently a member of `team_id` (within
    /// `tenant_id`) with sufficient privilege for a destructive action.
    async fn is_authorized_member(
        &self,
        tenant_id: &str,
        team_id: &str,
        user_id: &str,
    ) -> bool;
}

/// Production membership checker backed by the `vault_team_members` directory —
/// the platform's team-membership metadata authority. A user is an authorized
/// member iff a current row exists for `(tenant_id, team_id, member_id=user_id)`.
/// This is a LIVE DB read, not a cached role.
pub struct DbMembershipChecker {
    pool: AnyPool,
}

impl DbMembershipChecker {
    pub fn new(pool: AnyPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl MembershipChecker for DbMembershipChecker {
    async fn is_authorized_member(
        &self,
        tenant_id: &str,
        team_id: &str,
        user_id: &str,
    ) -> bool {
        TeamMembershipStore::new(&self.pool)
            .is_member(tenant_id, team_id, user_id)
            .await
            .unwrap_or(false)
    }
}

/// The authenticated internal RPC transport (§4 step 3): proxies an owner
/// request to a peer node. Production wires this to the real internal RPC
/// endpoint (HTTP/QUIC over the fleet's mTLS mesh); tests inject an in-process
/// peer that runs [`OwnerHandler::handle`].
#[async_trait]
pub trait InternalTransport: Send + Sync {
    /// Send `req` (with the signed principal + authz context) to `owner_node`.
    async fn proxy_to_owner(
        &self,
        owner_node: &str,
        principal: SignedServicePrincipal,
        req: OwnerRequest,
    ) -> OwnerResponse;
}

/// The owner-side handler that EXECUTES a team-scoped mutation. It runs on the
/// shard owner after a forward arrives (or directly when the receiving replica
/// IS the owner). It (a) verifies the signed service principal, (b) re-checks
/// ownership/epoch (→ `StaleOwner`), and (c) for a destructive action re-checks
/// live membership against the DB (→ `Forbidden`).
pub struct OwnerHandler {
    pool: AnyPool,
    node_id: String,
    service_key: ServiceKey,
    membership: Arc<dyn MembershipChecker>,
}

impl OwnerHandler {
    pub fn new(
        pool: AnyPool,
        node_id: impl Into<String>,
        service_key: ServiceKey,
        membership: Arc<dyn MembershipChecker>,
    ) -> Self {
        Self {
            pool,
            node_id: node_id.into(),
            service_key,
            membership,
        }
    }

    /// Handle a proxied (or local) owner request. `action` runs ONLY after all
    /// the checks pass; it produces the JSON result. Returns the [`OwnerResponse`].
    pub async fn handle<F, Fut>(
        &self,
        principal: &SignedServicePrincipal,
        req: &OwnerRequest,
        action: F,
    ) -> OwnerResponse
    where
        F: FnOnce(OwnerRequest) -> Fut,
        Fut: std::future::Future<Output = String>,
    {
        // (a) The forward MUST carry a valid signed service principal — a
        // user-controlled forwarded header alone is rejected.
        if !self.service_key.verify(principal, req) {
            tracing::warn!(
                component = "internal-routing",
                from = %principal.from_node,
                "M5: rejecting internal forward without a valid signed service principal"
            );
            return OwnerResponse::Unauthenticated;
        }

        // (b) Re-check ownership + epoch: if we are not the current owner, or the
        // epoch moved on, signal StaleOwner so the caller refreshes + retries.
        let shards = ShardStore::new(&self.pool);
        match shards.get(&req.cell_id, &req.shard_id).await {
            Ok(Some(shard)) => {
                if shard.owner_node.as_deref() != Some(self.node_id.as_str())
                    || shard.epoch != req.expected_epoch
                {
                    return OwnerResponse::StaleOwner;
                }
            }
            // No shard row → treat as not-owner (stale); the caller refreshes.
            Ok(None) => return OwnerResponse::StaleOwner,
            Err(_) => return OwnerResponse::StaleOwner,
        }

        // (c) For a destructive/privileged action, re-check LIVE membership
        // against the DB — never the forwarded `claimed_role`.
        if matches!(req.action, ActionKind::Destructive)
            && !self
                .membership
                .is_authorized_member(&req.authz.tenant_id, &req.authz.team_id, &req.authz.user_id)
                .await
        {
            tracing::warn!(
                component = "internal-routing",
                user_id = %req.authz.user_id,
                team_id = %req.authz.team_id,
                "M5: destructive action denied — live membership re-check failed (forwarded role NOT trusted)"
            );
            return OwnerResponse::Forbidden;
        }

        OwnerResponse::Ok(action(req.clone()).await)
    }
}

/// The receiving-replica router (§4 steps 2–4). Any replica calls
/// [`OwnerRouter::route`]: it looks up the owner, runs the action locally if it
/// is the owner, otherwise signs a principal and proxies to the owner, retrying
/// exactly once on a `StaleOwner` response after refreshing ownership.
pub struct OwnerRouter {
    pool: AnyPool,
    node_id: String,
    service_key: ServiceKey,
    transport: Arc<dyn InternalTransport>,
}

impl OwnerRouter {
    pub fn new(
        pool: AnyPool,
        node_id: impl Into<String>,
        service_key: ServiceKey,
        transport: Arc<dyn InternalTransport>,
    ) -> Self {
        Self {
            pool,
            node_id: node_id.into(),
            service_key,
            transport,
        }
    }

    /// Route a team-scoped mutation to the shard owner.
    ///
    /// - When this replica owns the shard, `local` runs in-process (no proxy).
    /// - Otherwise the request is signed + proxied to the owner over the
    ///   authenticated internal RPC. On `StaleOwner` the owner is re-looked-up
    ///   and the proxy is retried **exactly once**.
    ///
    /// Returns the [`OwnerResponse`] and the number of internal proxy attempts
    /// made (0 when handled locally) for test/metric assertions.
    pub async fn route<F, Fut>(
        &self,
        mut req: OwnerRequest,
        local_owner: &OwnerHandler,
        local: F,
    ) -> (OwnerResponse, u32)
    where
        F: FnOnce(OwnerRequest) -> Fut,
        Fut: std::future::Future<Output = String>,
    {
        // (2) Look up the current owner + epoch.
        let (owner, epoch) = self.lookup_owner(&req.cell_id, &req.shard_id).await;
        req.expected_epoch = epoch;

        // We are the owner → run locally through the SAME owner handler (so the
        // membership re-check still applies even on the owner path).
        if owner.as_deref() == Some(self.node_id.as_str()) {
            let principal = self.service_key.sign(&self.node_id, &req);
            let resp = local_owner.handle(&principal, &req, local).await;
            return (resp, 0);
        }

        let Some(owner_node) = owner else {
            // Unowned shard: no one to proxy to; surface StaleOwner so the caller
            // can claim ownership and retry through its own path.
            return (OwnerResponse::StaleOwner, 0);
        };

        // (3) Sign + proxy to the owner.
        let principal = self.service_key.sign(&self.node_id, &req);
        let resp = self
            .transport
            .proxy_to_owner(&owner_node, principal, req.clone())
            .await;
        if !matches!(resp, OwnerResponse::StaleOwner) {
            return (resp, 1);
        }

        // (4) Stale owner → refresh ownership and retry EXACTLY ONCE.
        let (owner2, epoch2) = self.lookup_owner(&req.cell_id, &req.shard_id).await;
        req.expected_epoch = epoch2;
        match owner2 {
            Some(o2) => {
                let principal2 = self.service_key.sign(&self.node_id, &req);
                let resp2 = self.transport.proxy_to_owner(&o2, principal2, req).await;
                (resp2, 2)
            }
            None => (OwnerResponse::StaleOwner, 2),
        }
    }

    async fn lookup_owner(&self, cell_id: &str, shard_id: &str) -> (Option<String>, i64) {
        let shards = ShardStore::new(&self.pool);
        match shards.get(cell_id, shard_id).await {
            Ok(Some(s)) => (s.owner_node, s.epoch),
            _ => (None, 0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_req(shard_id: &str, action: ActionKind) -> OwnerRequest {
        OwnerRequest {
            cell_id: "default".to_string(),
            shard_id: shard_id.to_string(),
            authz: AuthorizationContext {
                tenant_id: "t".to_string(),
                org_id: "org".to_string(),
                user_id: "u".to_string(),
                team_id: "team".to_string(),
                claimed_role: "admin".to_string(),
            },
            action,
            verb: "delete_session".to_string(),
            body: None,
            expected_epoch: 0,
        }
    }

    #[tokio::test]
    async fn principal_signature_round_trips_and_rejects_tampering() {
        let key = ServiceKey::new(b"svc".to_vec());
        let req = mk_req("org:session:0", ActionKind::Destructive);
        let p = key.sign("node-a", &req);
        assert!(key.verify(&p, &req));
        // A different key rejects.
        assert!(!ServiceKey::new(b"other".to_vec()).verify(&p, &req));
        // A tampered request (different verb) rejects.
        let mut tampered = req.clone();
        tampered.verb = "evil".to_string();
        assert!(!key.verify(&p, &tampered));
    }
}
