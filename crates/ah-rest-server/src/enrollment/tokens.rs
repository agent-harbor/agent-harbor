// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Bootstrap-token JWT minting + validation (M13).
//!
//! See `specs/Cloud-VM-Bootstrap-Wire.md §2` for the on-the-wire
//! shape and `specs/Executor-Enrollment.md §3.7` for the
//! enrollment semantics.
//!
//! Bootstrap tokens are signed with HS256 against a service secret (same
//! logical hosted service mints and validates across replicas), with a short budget
//! (≤ 15 minutes per spec; default 10 minutes). The `jti` claim
//! is registered in the shared `enrollment_jtis` database table on successful
//! redemption, preventing replays across replicas.

use chrono::Utc;
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, encode};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use uuid::Uuid;

/// Scope passed by the operator's provisioner when minting a token.
#[derive(Debug, Clone)]
pub struct BootstrapTokenScope {
    pub vm_id: String,
    pub org_id: String,
    /// Org/Team separation OT5: the team this enrollment is scoped to.
    /// `None` ⇒ ORG-ENROLLED — the executor joins the org-wide shared pool and
    /// is available to every team in the org. `Some(team)` ⇒ enrolled for that
    /// one team. Enrollment verifies team membership before honoring a team
    /// scope. NULL is the default so pre-OT5 callers stay org-enrolled.
    pub team_id: Option<String>,
    /// Fleet Connect M1 (§2.4.5): the enrolling user for a **self-enrolled**
    /// executor, propagated onto the `issued_svids` row at redemption so
    /// placement can keep the executor owner-scoped. `None` for the operator
    /// and cloud-VM flows, which produce executors nobody personally owns.
    ///
    /// Carrying the owner on the *server-minted, server-validated* token — as
    /// opposed to letting the redeeming daemon assert it — is what makes the
    /// binding trustworthy: the daemon never gets to nominate its own owner.
    pub owner_user_id: Option<String>,
    pub project_id: Option<String>,
    /// Executor-Enrollment §3.1.1: the session a **per-session VM** enrolls
    /// for. `Some` makes the issued SVID session-scoped (never a placement
    /// candidate, delivered only that session's work, renewed only while the
    /// session is live); `None` for every executor of an organization's
    /// fleet. Carried on the server-minted token for the reason
    /// `owner_user_id` is: the redeeming daemon never chooses its own scope.
    pub session: Option<ah_local_db::SvidSessionScope>,
    /// Executor-Enrollment §3.1.1, K2, decision D4: the managed class of a
    /// platform-provisioned host. `Some` only from
    /// [`super::ManagedHostTokenMinter`], the enrollment authority the
    /// platform's orchestrator mints through; every REST mint (the operator
    /// bootstrap token, self-enrollment, `/vm-sessions/launch`) passes `None`,
    /// so no request and no executor can obtain a managed-class issuance.
    pub managed: Option<ah_local_db::ManagedExecutorClass>,
    /// Hint about which capabilities the VM is expected to
    /// advertise once it comes up. The server treats it as
    /// opaque for now (recorded in the JWT claims, surfaced in
    /// telemetry); a future milestone will use it to gate which
    /// SPIFFE roles the issued SVID is allowed to assume.
    pub feature_set_hint: Vec<String>,
    /// Wall-clock at which the token MUST stop being accepted.
    /// If `None`, the issuer applies its configured default TTL.
    pub expires_at: Option<chrono::DateTime<Utc>>,
}

/// JWT claims wire shape.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BootstrapTokenClaims {
    /// JWT ID — registered in the replay-prevention table on consume.
    pub jti: String,
    /// Issuer. Currently fixed to `"ah-enrollment"`.
    pub iss: String,
    /// Audience. Currently fixed to `"ah-executors-enroll"`.
    pub aud: String,
    /// Expiry (unix seconds).
    pub exp: i64,
    /// Issued-at (unix seconds).
    pub iat: i64,
    /// VM identifier the token is scoped to.
    pub vm_id: String,
    /// Tenant identifier the token is scoped to.
    pub org_id: String,
    /// Org/Team separation OT5: the team scope (NULL ⇒ org-enrolled). Absent on
    /// pre-OT5 tokens, which decode as `None` (org-enrolled).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub team_id: Option<String>,
    /// Fleet Connect M1: the self-enrolling user this executor belongs to.
    /// Absent on every pre-M1 token and on the operator/cloud flows, which
    /// decode as `None` (not owner-scoped).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub owner_user_id: Option<String>,
    /// Optional project identifier.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub project_id: Option<String>,
    /// Executor-Enrollment §3.1.1: `"session"` for a per-session VM's token,
    /// absent (or `"executor"`) for an executor of the organization's fleet.
    /// A token minted before the field decodes as the latter.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub scope: Option<String>,
    /// The session a `"session"`-scoped token enrolls for.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub session_id: Option<String>,
    /// The session's instance lease, when one records the VM.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub lease_id: Option<String>,
    /// The session's hard deadline (Unix seconds; K2, decision D5): the SVID
    /// the token redeems never outlives it. Absent on a token minted before
    /// the deadline existed.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub session_deadline: Option<i64>,
    /// `"managed"` for a platform-provisioned host's token (K2, decision D4),
    /// absent (or `"standard"`) for every other.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub executor_class: Option<String>,
    /// The operating system the platform provisioned a managed host with.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub managed_os: Option<String>,
    /// Whether the platform bound a managed host to a single principal, its
    /// `owner_user_id` (K2, decision D6).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub single_principal: Option<bool>,
    /// Opaque hint about expected capability set.
    #[serde(default)]
    pub feature_set_hint: Vec<String>,
}

impl BootstrapTokenClaims {
    /// The session this token binds the SVID it redeems to, if it is a
    /// per-session VM's (Executor-Enrollment §3.1.1). A scope this binary
    /// does not know, or a session scope naming no session, is an invalid
    /// token: it must never redeem into an executor of the pool.
    pub fn session_scope(
        &self,
    ) -> Result<Option<ah_local_db::SvidSessionScope>, BootstrapTokenError> {
        match (self.scope.as_deref(), self.session_id.as_deref()) {
            (None | Some(ah_local_db::SVID_SCOPE_EXECUTOR), _) => Ok(None),
            (Some(ah_local_db::SVID_SCOPE_SESSION), Some(session_id))
                if !session_id.trim().is_empty() =>
            {
                Ok(Some(ah_local_db::SvidSessionScope {
                    session_id: session_id.to_string(),
                    lease_id: self.lease_id.clone().filter(|lease| !lease.trim().is_empty()),
                    deadline: self.session_deadline,
                }))
            }
            (Some(scope), _) => Err(BootstrapTokenError::InvalidToken(format!(
                "token scope {scope:?} names no usable session"
            ))),
        }
    }
}

impl BootstrapTokenClaims {
    /// The managed class this token's issuance records
    /// (Executor-Enrollment §3.1.1, K2, decision D4), or `None` for a
    /// standard executor. A class this binary does not know, a managed claim
    /// without a known operating system, a managed claim on a per-session
    /// VM's token, a single-principal binding with no principal, or any
    /// managed field on a standard token is an invalid token: an issuance
    /// this server cannot classify must never be recorded.
    pub fn managed_class(
        &self,
    ) -> Result<Option<ah_local_db::ManagedExecutorClass>, BootstrapTokenError> {
        let invalid = |detail: &str| Err(BootstrapTokenError::InvalidToken(detail.to_string()));
        match self.executor_class.as_deref() {
            None | Some(ah_local_db::EXECUTOR_CLASS_STANDARD) => {
                if self.managed_os.is_some() || self.single_principal.is_some() {
                    return invalid("a standard token carries managed-class fields");
                }
                Ok(None)
            }
            Some(ah_local_db::EXECUTOR_CLASS_MANAGED) => {
                let Some(os) =
                    self.managed_os.as_deref().and_then(ah_local_db::ManagedHostOs::parse)
                else {
                    return invalid("a managed-class token names no known operating system");
                };
                if self.scope.as_deref() == Some(ah_local_db::SVID_SCOPE_SESSION) {
                    return invalid("a per-session VM's token cannot be managed-class");
                }
                let single_principal = self.single_principal.unwrap_or(false);
                let names_principal =
                    self.owner_user_id.as_deref().is_some_and(|owner| !owner.trim().is_empty());
                if single_principal && !names_principal {
                    return invalid("a single-principal managed token names no principal");
                }
                Ok(Some(ah_local_db::ManagedExecutorClass {
                    os,
                    single_principal,
                }))
            }
            Some(_) => invalid("the token's executor class is unknown"),
        }
    }
}

/// The claims of a token minted for `scope`, under `jti`, issued at `iat`
/// and expiring at `exp`.
fn claims_for(scope: BootstrapTokenScope, jti: String, iat: i64, exp: i64) -> BootstrapTokenClaims {
    let (scope_claim, session_id, lease_id, session_deadline) = match scope.session {
        None => (None, None, None, None),
        Some(session) => (
            Some(ah_local_db::SVID_SCOPE_SESSION.to_string()),
            Some(session.session_id),
            session.lease_id,
            session.deadline,
        ),
    };
    let (executor_class, managed_os, single_principal) = match scope.managed {
        None => (None, None, None),
        Some(managed) => (
            Some(ah_local_db::EXECUTOR_CLASS_MANAGED.to_string()),
            Some(managed.os.as_str().to_string()),
            Some(managed.single_principal),
        ),
    };
    BootstrapTokenClaims {
        jti,
        iss: ISS.to_string(),
        aud: AUD.to_string(),
        exp,
        iat,
        vm_id: scope.vm_id,
        org_id: scope.org_id,
        team_id: scope.team_id,
        owner_user_id: scope.owner_user_id,
        project_id: scope.project_id,
        scope: scope_claim,
        session_id,
        lease_id,
        session_deadline,
        executor_class,
        managed_os,
        single_principal,
        feature_set_hint: scope.feature_set_hint,
    }
}

/// Successful mint result returned by [`BootstrapTokenIssuer::mint`].
#[derive(Debug, Clone)]
pub struct MintedToken {
    pub token: String,
    pub jti: String,
    pub exp_unix: i64,
}

/// Error returned by the validator when a token cannot be redeemed.
#[derive(Debug, thiserror::Error)]
pub enum BootstrapTokenError {
    #[error("invalid token: {0}")]
    InvalidToken(String),
    #[error("token expired")]
    Expired,
}

const ISS: &str = "ah-enrollment";
const AUD: &str = "ah-executors-enroll";

/// HS256 issuer + validator. The secret is held in an `Arc<Vec<u8>>`
/// so cloning is cheap.
pub struct BootstrapTokenIssuer {
    secret: Arc<Vec<u8>>,
    default_ttl_secs: i64,
}

impl BootstrapTokenIssuer {
    /// Generate a random secret. Each server process gets a fresh
    /// secret unless `ServerConfig` later wires one in.
    pub fn new_ephemeral() -> Self {
        let mut secret = Vec::with_capacity(32);
        secret.extend_from_slice(Uuid::new_v4().as_bytes());
        secret.extend_from_slice(Uuid::new_v4().as_bytes());
        Self {
            secret: Arc::new(secret),
            default_ttl_secs: super::DEFAULT_BOOTSTRAP_TOKEN_TTL_SECS,
        }
    }

    /// Construct an issuer with a deterministic secret. Tests use this
    /// to mint and validate against a known key.
    pub fn with_secret(secret: impl Into<Vec<u8>>) -> Self {
        Self {
            secret: Arc::new(secret.into()),
            default_ttl_secs: super::DEFAULT_BOOTSTRAP_TOKEN_TTL_SECS,
        }
    }

    /// Construct an issuer with a deterministic secret and TTL. Tests use this
    /// to exercise launch behavior near token expiry without waiting for the
    /// production default.
    pub fn with_secret_and_ttl_secs(secret: impl Into<Vec<u8>>, default_ttl_secs: i64) -> Self {
        Self {
            secret: Arc::new(secret.into()),
            default_ttl_secs,
        }
    }

    /// Mint a per-VM bootstrap token.
    pub fn mint(&self, scope: BootstrapTokenScope) -> Result<MintedToken, BootstrapTokenError> {
        self.mint_with_jti(scope, Uuid::new_v4().to_string())
    }

    /// [`Self::mint`] under a `jti` the caller chose, for a caller that names
    /// something after the token before minting it: `/vm-sessions/launch`
    /// derives the session id from the `jti`, and the session id is part of
    /// a per-session VM's token. The `jti` must be fresh and unguessable (a
    /// UUIDv4); its single use is enforced at redemption as for any token.
    pub fn mint_with_jti(
        &self,
        scope: BootstrapTokenScope,
        jti: String,
    ) -> Result<MintedToken, BootstrapTokenError> {
        let now = Utc::now().timestamp();
        let exp = scope.expires_at.map(|t| t.timestamp()).unwrap_or(now + self.default_ttl_secs);
        let claims = claims_for(scope, jti.clone(), now, exp);
        let token = encode(
            &Header::new(Algorithm::HS256),
            &claims,
            &EncodingKey::from_secret(&self.secret),
        )
        .map_err(|e| BootstrapTokenError::InvalidToken(format!("encode failed: {e}")))?;
        Ok(MintedToken {
            token,
            jti,
            exp_unix: exp,
        })
    }

    /// Mint a token with an arbitrary (possibly past) expiry. Tests
    /// use this to exercise the expired-token rejection path.
    pub fn mint_with_explicit_exp(
        &self,
        scope: BootstrapTokenScope,
        exp_unix: i64,
    ) -> Result<MintedToken, BootstrapTokenError> {
        let jti = Uuid::new_v4().to_string();
        let now = Utc::now().timestamp();
        let claims = claims_for(scope, jti.clone(), now, exp_unix);
        let token = encode(
            &Header::new(Algorithm::HS256),
            &claims,
            &EncodingKey::from_secret(&self.secret),
        )
        .map_err(|e| BootstrapTokenError::InvalidToken(format!("encode failed: {e}")))?;
        Ok(MintedToken {
            token,
            jti,
            exp_unix,
        })
    }

    /// Validate a token's signature + audience + issuer + expiry, and
    /// return the decoded claims on success.
    ///
    /// Distinguishes the `Expired` failure mode so the handler can
    /// return the spec's `401 token_expired` shape vs the generic
    /// `401 invalid_token`.
    pub fn validate(&self, token: &str) -> Result<BootstrapTokenClaims, BootstrapTokenError> {
        let mut validation = Validation::new(Algorithm::HS256);
        validation.set_audience(&[AUD]);
        validation.set_issuer(&[ISS]);
        validation.validate_exp = true;
        validation.leeway = 30; // 30s slack for minor clock skew
        validation.set_required_spec_claims(&["exp", "iss", "aud"]);

        match decode::<BootstrapTokenClaims>(
            token,
            &DecodingKey::from_secret(&self.secret),
            &validation,
        ) {
            Ok(data) => Ok(data.claims),
            Err(err) => {
                use jsonwebtoken::errors::ErrorKind;
                if matches!(err.kind(), ErrorKind::ExpiredSignature) {
                    Err(BootstrapTokenError::Expired)
                } else {
                    Err(BootstrapTokenError::InvalidToken(err.to_string()))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope() -> BootstrapTokenScope {
        BootstrapTokenScope {
            owner_user_id: None,
            vm_id: "vm-foo".to_string(),
            org_id: "tenant-bar".to_string(),
            team_id: None,
            project_id: Some("proj".to_string()),
            session: None,
            feature_set_hint: vec!["browser.automation".to_string()],
            expires_at: None,
            managed: None,
        }
    }

    /// A per-session VM's token carries its session, and a token's scope
    /// claims decide the scope at redemption; an unknown scope or a session
    /// scope without a session is refused rather than read as a pool
    /// executor's.
    #[test]
    #[serial_test::parallel(env)]
    fn a_session_scoped_token_carries_its_session_and_a_bad_scope_is_refused() {
        let issuer = BootstrapTokenIssuer::with_secret(b"deterministic-secret".to_vec());
        let session = ah_local_db::SvidSessionScope {
            session_id: "vm-session-1".to_string(),
            lease_id: Some("lease-1".to_string()),
            deadline: None,
        };
        let minted = issuer
            .mint_with_jti(
                BootstrapTokenScope {
                    session: Some(session.clone()),
                    ..scope()
                },
                "jti-1".to_string(),
            )
            .expect("mint");
        assert_eq!(minted.jti, "jti-1");
        let claims = issuer.validate(&minted.token).expect("validate");
        assert_eq!(claims.session_scope().expect("scope"), Some(session));
        let pool = issuer.validate(&issuer.mint(scope()).expect("mint").token).expect("valid");
        assert_eq!(pool.session_scope().expect("scope"), None);
        let mut bad = claims.clone();
        bad.scope = Some("tenant-wide".to_string());
        assert!(bad.session_scope().is_err());
        let mut sessionless = claims;
        sessionless.session_id = None;
        assert!(sessionless.session_scope().is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn mint_then_validate_roundtrips() {
        let issuer = BootstrapTokenIssuer::with_secret(b"deterministic-secret".to_vec());
        let minted = issuer.mint(scope()).expect("mint");
        let claims = issuer.validate(&minted.token).expect("validate");
        assert_eq!(claims.jti, minted.jti);
        assert_eq!(claims.vm_id, "vm-foo");
        assert_eq!(claims.org_id, "tenant-bar");
        assert_eq!(claims.iss, ISS);
        assert_eq!(claims.aud, AUD);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn expired_token_returns_expired_error() {
        let issuer = BootstrapTokenIssuer::with_secret(b"deterministic-secret".to_vec());
        // 1h in the past.
        let past = Utc::now().timestamp() - 3600;
        let minted = issuer.mint_with_explicit_exp(scope(), past).expect("mint past");
        match issuer.validate(&minted.token) {
            Err(BootstrapTokenError::Expired) => {}
            other => panic!("expected Expired, got {:?}", other),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn tampered_token_rejected_with_invalid() {
        let issuer = BootstrapTokenIssuer::with_secret(b"sec".to_vec());
        let minted = issuer.mint(scope()).expect("mint");
        let bad = format!("{}x", minted.token);
        match issuer.validate(&bad) {
            Err(BootstrapTokenError::InvalidToken(_)) => {}
            other => panic!("expected InvalidToken, got {:?}", other),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn wrong_secret_rejected() {
        let issuer_a = BootstrapTokenIssuer::with_secret(b"sec-a".to_vec());
        let issuer_b = BootstrapTokenIssuer::with_secret(b"sec-b".to_vec());
        let minted = issuer_a.mint(scope()).expect("mint");
        assert!(issuer_b.validate(&minted.token).is_err());
    }

    /// K2b (Executor-Enrollment §3.1.1, D4, D5): a managed host's token
    /// carries its class, OS and binding, and a per-session VM's carries its
    /// deadline; all survive the round trip. A token whose class this server
    /// cannot place is refused rather than read as a standard executor's.
    #[test]
    #[serial_test::parallel(env)]
    fn a_managed_class_claim_and_a_session_deadline_round_trip_and_bad_claims_are_refused() {
        let issuer = BootstrapTokenIssuer::with_secret(b"deterministic-secret".to_vec());
        let class = ah_local_db::ManagedExecutorClass {
            os: ah_local_db::ManagedHostOs::Windows,
            single_principal: true,
        };
        let managed = issuer
            .mint(BootstrapTokenScope {
                owner_user_id: Some("user-alice".to_string()),
                managed: Some(class),
                ..scope()
            })
            .expect("mint");
        let claims = issuer.validate(&managed.token).expect("validate");
        assert_eq!(claims.managed_class().expect("a known class"), Some(class));
        assert_eq!(claims.session_scope().expect("a known scope"), None);

        let standard = issuer.validate(&issuer.mint(scope()).expect("mint").token).expect("ok");
        assert_eq!(standard.managed_class().expect("standard"), None);
        assert_eq!(
            standard.executor_class, None,
            "a standard token carries no class"
        );

        let session = ah_local_db::SvidSessionScope {
            session_id: "vm-session-1".to_string(),
            lease_id: Some("lease-1".to_string()),
            deadline: Some(1_900_000_000),
        };
        let claims = issuer
            .validate(
                &issuer
                    .mint(BootstrapTokenScope {
                        session: Some(session.clone()),
                        ..scope()
                    })
                    .expect("mint")
                    .token,
            )
            .expect("validate");
        assert_eq!(claims.session_deadline, Some(1_900_000_000));
        assert_eq!(claims.session_scope().expect("session"), Some(session));

        let refused = |claims: BootstrapTokenClaims, what: &str| {
            assert!(
                matches!(
                    claims.managed_class(),
                    Err(BootstrapTokenError::InvalidToken(_))
                ),
                "{what} must be refused: {claims:?}"
            );
        };
        let base = issuer.validate(&managed.token).expect("validate");
        refused(
            BootstrapTokenClaims {
                executor_class: Some("platinum".to_string()),
                ..base.clone()
            },
            "an unknown class",
        );
        refused(
            BootstrapTokenClaims {
                managed_os: Some("plan9".to_string()),
                ..base.clone()
            },
            "an unknown OS",
        );
        refused(
            BootstrapTokenClaims {
                owner_user_id: None,
                ..base.clone()
            },
            "a single-principal binding with no principal",
        );
        refused(
            BootstrapTokenClaims {
                scope: Some(ah_local_db::SVID_SCOPE_SESSION.to_string()),
                session_id: Some("vm-session-1".to_string()),
                ..base.clone()
            },
            "a managed per-session VM",
        );
        refused(
            BootstrapTokenClaims {
                executor_class: None,
                ..base
            },
            "managed fields on a standard token",
        );
    }
}
