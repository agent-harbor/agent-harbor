// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Policy-driven selection among registered authenticator providers.
//!
//! Multiple [`AuthenticatorService`]s may be registered. When a
//! [`FactorChallenge`] arrives, the registry picks, among the providers that
//! advertise the challenge's [`FactorKind`], the one with the highest
//! configured [`TrustLevel`] (and registration order as a stable tiebreak),
//! then delegates to its [`AuthenticatorService::satisfy`].
//!
//! The trust ordering encodes the design's "increasing trust/automation"
//! spectrum: a human-attention provider is the highest-assurance fallback, a
//! hardware-backed WebAuthn provider is preferred over a stored TOTP seed where
//! both can answer, and so on. Operators tune this per deployment.

use crate::error::AuthenticatorError;
use crate::factor::{AuthenticatorService, FactorChallenge, FactorResponse};
use std::sync::Arc;

/// Relative trust / preference of a registered provider. Higher wins when more
/// than one provider can satisfy a challenge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TrustLevel {
    /// Stored software secret (e.g. a TOTP seed in the vault). Lowest, because
    /// it collapses factor separation the most.
    StoredSecret,
    /// Hardware-bound assertion (WebAuthn passkey / security key).
    Hardware,
    /// A human in the loop. Highest assurance.
    Human,
}

struct Entry {
    provider: Arc<dyn AuthenticatorService>,
    trust: TrustLevel,
    /// Registration order, used as a stable tiebreak so selection is
    /// deterministic when two providers share a trust level.
    order: usize,
}

/// A registry of authenticator providers with policy-driven selection.
#[derive(Default)]
pub struct AuthenticatorRegistry {
    entries: Vec<Entry>,
}

impl AuthenticatorRegistry {
    /// An empty registry.
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    /// Register `provider` at the given `trust` level. Returns `self` for
    /// builder-style chaining.
    pub fn register(mut self, provider: Arc<dyn AuthenticatorService>, trust: TrustLevel) -> Self {
        let order = self.entries.len();
        self.entries.push(Entry {
            provider,
            trust,
            order,
        });
        self
    }

    /// The provider that would be selected for `challenge`, if any: among those
    /// advertising the challenge's kind, the highest trust level wins, with
    /// earliest registration as a tiebreak.
    pub fn select(&self, challenge: &FactorChallenge) -> Option<&Arc<dyn AuthenticatorService>> {
        self.entries
            .iter()
            .filter(|e| e.provider.supports(challenge.kind))
            // Prefer higher trust; on a tie prefer earlier registration (lower
            // order). `max_by_key` keeps the last max on ties, so negate order.
            .max_by_key(|e| (e.trust, std::cmp::Reverse(e.order)))
            .map(|e| &e.provider)
    }

    /// Satisfy `challenge` with the selected provider, or
    /// [`AuthenticatorError::NoProvider`] when none advertises its kind.
    pub async fn satisfy(
        &self,
        challenge: &FactorChallenge,
    ) -> Result<FactorResponse, AuthenticatorError> {
        let provider =
            self.select(challenge).ok_or(AuthenticatorError::NoProvider(challenge.kind))?;
        provider.satisfy(challenge).await
    }
}
