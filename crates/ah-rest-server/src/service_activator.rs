// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Service activator trait (LR1 — Legacy-Retirement-Integration plan).
//!
//! When a REST handler is about to dispatch a session-launch or a pull
//! RPC to an executor that is not currently `Available` in the
//! [`crate::executor_presence::ExecutorPresenceRegistry`], it consults
//! a `ServiceActivator` to nudge the platform's service supervisor
//! (systemd/launchd/SCM) into materializing the executor process.
//!
//! The trait deliberately lives in `ah-rest-server` (so `AppState` can
//! own it without cross-crate coupling), but the production
//! implementations — [`LinuxSystemdActivator`],
//! [`MacosLaunchdActivator`], [`WindowsScmActivator`] — live in
//! `ah-cli/src/server/service_activator.rs`, which is where the
//! cross-platform process-spawn glue is centralized. The default in
//! `dependencies.rs` is [`NullActivator`], which returns a clear "not
//! configured" error so untyped paths fail loud rather than silently
//! dropping activations on the floor.

use async_trait::async_trait;
use std::sync::Arc;

/// Pluggable hook the REST dispatch path uses to materialize an
/// enrolled-but-currently-offline executor.
///
/// The contract is intentionally narrow: `activate(service_name)` is
/// idempotent and best-effort. The dispatcher polls the
/// [`crate::executor_presence::ExecutorPresenceRegistry`] afterwards;
/// the activator's job is only to *initiate* the wake-up, not to
/// confirm that the executor has actually come online.
#[async_trait]
pub trait ServiceActivator: Send + Sync {
    /// Trigger a start of the named service (`service_name` is the
    /// executor id; production maps it onto e.g.
    /// `ah-enrollment-daemon@<executor>.service`). Returns `Ok(())` if
    /// the wake-up was issued (or already-running / already-pending),
    /// and an error string otherwise. The dispatcher logs the error
    /// and surfaces the existing `503 executor_unreachable`.
    async fn activate(&self, service_name: &str) -> Result<(), String>;
}

/// Default activator used by the production dependency builder when
/// the caller doesn't override it. Always returns a "not configured"
/// error so misconfigured deployments fail loudly. Test code uses
/// [`MockActivator`] instead.
pub struct NullActivator;

#[async_trait]
impl ServiceActivator for NullActivator {
    async fn activate(&self, service_name: &str) -> Result<(), String> {
        Err(format!(
            "no ServiceActivator configured; cannot activate '{service_name}'"
        ))
    }
}

/// Test activator: records each `activate()` invocation so assertions
/// can prove the dispatcher requested a wake-up with the right
/// executor id. Lives in the production crate (not behind `#[cfg(test)]`)
/// because the integration tests in `ah-rest-server/tests/` need it
/// without going through `dev-dependencies`.
#[derive(Default)]
pub struct MockActivator {
    calls: tokio::sync::Mutex<Vec<String>>,
}

impl MockActivator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns a clone of every `service_name` the dispatcher passed
    /// to `activate()`, in call order.
    pub async fn calls(&self) -> Vec<String> {
        self.calls.lock().await.clone()
    }
}

#[async_trait]
impl ServiceActivator for MockActivator {
    async fn activate(&self, service_name: &str) -> Result<(), String> {
        self.calls.lock().await.push(service_name.to_string());
        Ok(())
    }
}

/// Convenience: build a default [`Arc<dyn ServiceActivator>`] that
/// surfaces a clear "not configured" error. The production wiring in
/// `ah-cli` replaces it with the platform-specific impl.
pub fn null_activator() -> Arc<dyn ServiceActivator> {
    Arc::new(NullActivator)
}
