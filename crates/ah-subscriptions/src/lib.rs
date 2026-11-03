// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Provider subscription model (specs/Subscription-Model.md).
//!
//! A subscription is the plan a provider login draws on. One subscription can
//! entitle several surfaces, and its tier, SKU, billing system and status
//! strings belong to the provider and change without notice. Everything here
//! is therefore built so that an unfamiliar value is kept verbatim rather than
//! dropped or defaulted.

pub mod account_plan;
pub mod classified;
pub mod coding_plan;
pub mod model;

pub use classified::{Classified, Vocabulary};
pub use model::{
    AuthState, BillingSystem, KnownTier, LimitShape, Observation, ProviderFamily, Subscription,
    SubscriptionStatus, Surface, SurfaceGrant, TierRef,
};
