// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Bootstrap-pickup token minting + payload staging (M13).
//!
//! See `specs/Public/Cloud-VM-Bootstrap-Wire.md §5` — when the
//! rendered bootstrap payload exceeds the platform's user-data ceiling,
//! the adapter stages the full payload here and embeds only a
//! pickup-descriptor in the first-stage user-data.
//!
//! Pickup tokens are HS256-signed with the same secret used for
//! bootstrap tokens but carry a distinct `kind` claim so the validator
//! refuses cross-class redemption.

use chrono::Utc;
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, encode};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use uuid::Uuid;

const ISS: &str = "ah-enrollment";
const AUD: &str = "ah-executors-pickup";

/// JWT claims for a pickup token (distinct from bootstrap tokens).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PickupTokenClaims {
    pub jti: String,
    pub iss: String,
    pub aud: String,
    pub exp: i64,
    pub iat: i64,
    pub vm_id: String,
}

#[derive(Debug, Clone)]
pub struct MintedPickupToken {
    pub token: String,
    pub jti: String,
    pub exp_unix: i64,
}

#[derive(Debug, thiserror::Error)]
pub enum PickupTokenError {
    #[error("invalid pickup token: {0}")]
    InvalidToken(String),
    #[error("pickup token expired")]
    Expired,
}

pub struct PickupTokenIssuer {
    secret: Arc<Vec<u8>>,
    default_ttl_secs: i64,
}

impl PickupTokenIssuer {
    pub fn with_secret(secret: impl Into<Vec<u8>>) -> Self {
        Self {
            secret: Arc::new(secret.into()),
            default_ttl_secs: super::DEFAULT_PICKUP_TOKEN_TTL_SECS,
        }
    }

    pub fn mint(&self, vm_id: &str) -> Result<MintedPickupToken, PickupTokenError> {
        let now = Utc::now().timestamp();
        let exp = now + self.default_ttl_secs;
        let jti = Uuid::new_v4().to_string();
        let claims = PickupTokenClaims {
            jti: jti.clone(),
            iss: ISS.to_string(),
            aud: AUD.to_string(),
            exp,
            iat: now,
            vm_id: vm_id.to_string(),
        };
        let token = encode(
            &Header::new(Algorithm::HS256),
            &claims,
            &EncodingKey::from_secret(&self.secret),
        )
        .map_err(|e| PickupTokenError::InvalidToken(format!("encode failed: {e}")))?;
        Ok(MintedPickupToken {
            token,
            jti,
            exp_unix: exp,
        })
    }

    pub fn validate(&self, token: &str) -> Result<PickupTokenClaims, PickupTokenError> {
        let mut validation = Validation::new(Algorithm::HS256);
        validation.set_audience(&[AUD]);
        validation.set_issuer(&[ISS]);
        validation.validate_exp = true;
        validation.leeway = 30;
        validation.set_required_spec_claims(&["exp", "iss", "aud"]);

        match decode::<PickupTokenClaims>(
            token,
            &DecodingKey::from_secret(&self.secret),
            &validation,
        ) {
            Ok(data) => Ok(data.claims),
            Err(err) => {
                use jsonwebtoken::errors::ErrorKind;
                if matches!(err.kind(), ErrorKind::ExpiredSignature) {
                    Err(PickupTokenError::Expired)
                } else {
                    Err(PickupTokenError::InvalidToken(err.to_string()))
                }
            }
        }
    }
}
