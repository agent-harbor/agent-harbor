// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Backend and circuit breaker types for local inference servers.
//!
//! Adapted from vLLM Router's worker/circuit_breaker design (Apache-2.0).

use std::fmt;
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use tracing::info;

// ---------------------------------------------------------------------------
// CircuitBreaker
// ---------------------------------------------------------------------------

/// Configuration for the circuit breaker state machine.
#[derive(Debug, Clone)]
pub struct CircuitBreakerConfig {
    /// Consecutive failures before opening the circuit.
    pub failure_threshold: u32,
    /// Consecutive successes (in half-open) before closing the circuit.
    pub success_threshold: u32,
    /// Time to wait in the open state before transitioning to half-open.
    pub timeout_duration: Duration,
}

impl Default for CircuitBreakerConfig {
    fn default() -> Self {
        Self {
            failure_threshold: 3,
            success_threshold: 2,
            timeout_duration: Duration::from_secs(30),
        }
    }
}

/// Circuit breaker states.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CircuitState {
    /// Normal operation — requests are allowed.
    Closed,
    /// Too many failures — requests are rejected.
    Open,
    /// Testing recovery — limited requests allowed.
    HalfOpen,
}

impl fmt::Display for CircuitState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Closed => write!(f, "closed"),
            Self::Open => write!(f, "open"),
            Self::HalfOpen => write!(f, "half_open"),
        }
    }
}

/// Circuit breaker that tracks backend health via request outcomes.
#[derive(Debug)]
pub struct CircuitBreaker {
    state: RwLock<CircuitState>,
    consecutive_failures: AtomicU32,
    consecutive_successes: AtomicU32,
    last_state_change: RwLock<Instant>,
    config: CircuitBreakerConfig,
}

impl CircuitBreaker {
    pub fn new(config: CircuitBreakerConfig) -> Self {
        Self {
            state: RwLock::new(CircuitState::Closed),
            consecutive_failures: AtomicU32::new(0),
            consecutive_successes: AtomicU32::new(0),
            last_state_change: RwLock::new(Instant::now()),
            config,
        }
    }

    /// Whether a request should be attempted through this circuit.
    pub fn can_execute(&self) -> bool {
        self.check_and_update_state();
        let state = *self.state.read().unwrap();
        !matches!(state, CircuitState::Open)
    }

    pub fn state(&self) -> CircuitState {
        self.check_and_update_state();
        *self.state.read().unwrap()
    }

    /// Record the outcome of a request (or health check).
    pub fn record_outcome(&self, success: bool) {
        if success {
            self.record_success();
        } else {
            self.record_failure();
        }
    }

    fn record_success(&self) {
        self.consecutive_failures.store(0, Ordering::Release);
        let successes = self.consecutive_successes.fetch_add(1, Ordering::AcqRel) + 1;

        let current = *self.state.read().unwrap();
        if current == CircuitState::HalfOpen && successes >= self.config.success_threshold {
            self.transition_to(CircuitState::Closed);
        }
    }

    fn record_failure(&self) {
        self.consecutive_successes.store(0, Ordering::Release);
        let failures = self.consecutive_failures.fetch_add(1, Ordering::AcqRel) + 1;

        let current = *self.state.read().unwrap();
        match current {
            CircuitState::Closed => {
                if failures >= self.config.failure_threshold {
                    self.transition_to(CircuitState::Open);
                }
            }
            CircuitState::HalfOpen => {
                // Single failure in half-open reopens immediately.
                self.transition_to(CircuitState::Open);
            }
            CircuitState::Open => {}
        }
    }

    fn check_and_update_state(&self) {
        let current = *self.state.read().unwrap();
        if current == CircuitState::Open {
            let elapsed = self.last_state_change.read().unwrap().elapsed();
            if elapsed >= self.config.timeout_duration {
                self.transition_to(CircuitState::HalfOpen);
            }
        }
    }

    fn transition_to(&self, new_state: CircuitState) {
        let mut state = self.state.write().unwrap();
        let old = *state;
        if old == new_state {
            return;
        }
        *state = new_state;
        *self.last_state_change.write().unwrap() = Instant::now();

        // Reset counters on transition.
        self.consecutive_failures.store(0, Ordering::Release);
        self.consecutive_successes.store(0, Ordering::Release);

        info!("Circuit breaker: {} -> {}", old, new_state);
    }

    /// Reset to closed (e.g. after a successful health check restores a backend).
    pub fn reset(&self) {
        self.transition_to(CircuitState::Closed);
    }
}

impl Default for CircuitBreaker {
    fn default() -> Self {
        Self::new(CircuitBreakerConfig::default())
    }
}

// ---------------------------------------------------------------------------
// Backend
// ---------------------------------------------------------------------------

/// A local OpenAI-compatible inference backend (vLLM, llama-server, Ollama).
#[derive(Debug)]
pub struct Backend {
    /// Display name (e.g. "gpu-server-001-vllm").
    pub name: String,
    /// Base URL without trailing slash (e.g. "http://gpu-server-001:8000").
    pub url: String,
    /// Health check endpoint path (default: "/health").
    pub health_endpoint: String,
    /// Whether the last health probe succeeded.
    healthy: AtomicBool,
    /// Circuit breaker tracking request outcomes.
    circuit_breaker: CircuitBreaker,
    /// Models currently served, discovered via `/v1/models`.
    models: RwLock<Vec<String>>,
    /// Number of in-flight requests (for load-aware routing).
    active_requests: AtomicUsize,
}

impl Backend {
    pub fn new(name: String, url: String, health_endpoint: Option<String>) -> Self {
        // Strip trailing slash from URL for consistent joining.
        let url = url.trim_end_matches('/').to_string();
        Self {
            name,
            url,
            health_endpoint: health_endpoint.unwrap_or_else(|| "/health".to_string()),
            healthy: AtomicBool::new(false), // assume unhealthy until first probe
            circuit_breaker: CircuitBreaker::default(),
            models: RwLock::new(Vec::new()),
            active_requests: AtomicUsize::new(0),
        }
    }

    pub fn is_healthy(&self) -> bool {
        self.healthy.load(Ordering::Acquire)
    }

    pub fn set_healthy(&self, healthy: bool) {
        self.healthy.store(healthy, Ordering::Release);
    }

    /// A backend is available if it is healthy AND the circuit breaker allows requests.
    pub fn is_available(&self) -> bool {
        self.is_healthy() && self.circuit_breaker.can_execute()
    }

    pub fn circuit_breaker(&self) -> &CircuitBreaker {
        &self.circuit_breaker
    }

    pub fn models(&self) -> Vec<String> {
        self.models.read().unwrap().clone()
    }

    pub fn set_models(&self, models: Vec<String>) {
        *self.models.write().unwrap() = models;
    }

    pub fn active_requests(&self) -> usize {
        self.active_requests.load(Ordering::Acquire)
    }

    pub fn increment_load(&self) {
        self.active_requests.fetch_add(1, Ordering::AcqRel);
    }

    pub fn decrement_load(&self) {
        self.active_requests.fetch_sub(1, Ordering::AcqRel);
    }

    /// Full URL for the health check endpoint.
    pub fn health_url(&self) -> String {
        format!("{}{}", self.url, self.health_endpoint)
    }

    /// Full URL for the models endpoint.
    pub fn models_url(&self) -> String {
        format!("{}/v1/models", self.url)
    }

    /// Full URL for the chat completions endpoint.
    pub fn chat_completions_url(&self) -> String {
        format!("{}/v1/chat/completions", self.url)
    }
}

impl fmt::Display for Backend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}({}, healthy={}, cb={}, load={})",
            self.name,
            self.url,
            self.is_healthy(),
            self.circuit_breaker.state(),
            self.active_requests(),
        )
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn circuit_breaker_initial_state() {
        let cb = CircuitBreaker::default();
        assert_eq!(cb.state(), CircuitState::Closed);
        assert!(cb.can_execute());
    }

    #[test]
    fn circuit_opens_after_threshold() {
        let cb = CircuitBreaker::new(CircuitBreakerConfig {
            failure_threshold: 3,
            ..Default::default()
        });
        cb.record_outcome(false);
        cb.record_outcome(false);
        assert_eq!(cb.state(), CircuitState::Closed);
        cb.record_outcome(false);
        assert_eq!(cb.state(), CircuitState::Open);
        assert!(!cb.can_execute());
    }

    #[test]
    fn circuit_half_open_after_timeout() {
        let cb = CircuitBreaker::new(CircuitBreakerConfig {
            failure_threshold: 1,
            timeout_duration: Duration::from_millis(50),
            ..Default::default()
        });
        cb.record_outcome(false);
        assert_eq!(cb.state(), CircuitState::Open);
        thread::sleep(Duration::from_millis(80));
        assert_eq!(cb.state(), CircuitState::HalfOpen);
        assert!(cb.can_execute());
    }

    #[test]
    fn circuit_closes_on_success_in_half_open() {
        let cb = CircuitBreaker::new(CircuitBreakerConfig {
            failure_threshold: 1,
            success_threshold: 2,
            timeout_duration: Duration::from_millis(50),
        });
        cb.record_outcome(false);
        thread::sleep(Duration::from_millis(80));
        assert_eq!(cb.state(), CircuitState::HalfOpen);
        cb.record_outcome(true);
        cb.record_outcome(true);
        assert_eq!(cb.state(), CircuitState::Closed);
    }

    #[test]
    fn circuit_reopens_on_half_open_failure() {
        let cb = CircuitBreaker::new(CircuitBreakerConfig {
            failure_threshold: 1,
            timeout_duration: Duration::from_millis(50),
            ..Default::default()
        });
        cb.record_outcome(false);
        thread::sleep(Duration::from_millis(80));
        assert_eq!(cb.state(), CircuitState::HalfOpen);
        cb.record_outcome(false);
        assert_eq!(cb.state(), CircuitState::Open);
    }

    #[test]
    fn success_resets_failure_count() {
        let cb = CircuitBreaker::new(CircuitBreakerConfig {
            failure_threshold: 3,
            ..Default::default()
        });
        cb.record_outcome(false);
        cb.record_outcome(false);
        cb.record_outcome(true); // resets
        cb.record_outcome(false);
        cb.record_outcome(false);
        assert_eq!(cb.state(), CircuitState::Closed); // still closed, only 2 consecutive
    }

    #[test]
    fn backend_availability() {
        let b = Backend::new("test".into(), "http://localhost:8000".into(), None);
        assert!(!b.is_available()); // unhealthy by default
        b.set_healthy(true);
        assert!(b.is_available());
    }

    #[test]
    fn backend_load_tracking() {
        let b = Backend::new("test".into(), "http://localhost:8000".into(), None);
        assert_eq!(b.active_requests(), 0);
        b.increment_load();
        b.increment_load();
        assert_eq!(b.active_requests(), 2);
        b.decrement_load();
        assert_eq!(b.active_requests(), 1);
    }
}
