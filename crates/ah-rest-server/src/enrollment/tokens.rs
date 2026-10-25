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
    /// Opaque hint about expected capability set.
    #[serde(default)]
    pub feature_set_hint: Vec<String>,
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
        let now = Utc::now().timestamp();
        let exp = scope.expires_at.map(|t| t.timestamp()).unwrap_or(now + self.default_ttl_secs);
        let jti = Uuid::new_v4().to_string();
        let claims = BootstrapTokenClaims {
            jti: jti.clone(),
            iss: ISS.to_string(),
            aud: AUD.to_string(),
            exp,
            iat: now,
            vm_id: scope.vm_id,
            org_id: scope.org_id,
            team_id: scope.team_id,
            owner_user_id: scope.owner_user_id,
            project_id: scope.project_id,
            feature_set_hint: scope.feature_set_hint,
        };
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
        let claims = BootstrapTokenClaims {
            jti: jti.clone(),
            iss: ISS.to_string(),
            aud: AUD.to_string(),
            exp: exp_unix,
            iat: now,
            vm_id: scope.vm_id,
            org_id: scope.org_id,
            team_id: scope.team_id,
            owner_user_id: scope.owner_user_id,
            project_id: scope.project_id,
            feature_set_hint: scope.feature_set_hint,
        };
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
            feature_set_hint: vec!["browser.automation".to_string()],
            expires_at: None,
        }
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
}
