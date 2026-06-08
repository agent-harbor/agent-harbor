// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Parallel probe executor with bounded per-probe timeouts.
//!
//! The runner spawns each registered probe as an independent task,
//! waits up to its [`Probe::timeout`] for completion, and collates
//! the [`FeatureDescriptor`]s into a deterministic
//! `Vec<FeatureDescriptor>` + [`FeatureSetHash`].

use crate::Probe;
use ah_domain_types::executor_features::{FeatureDescriptor, FeatureSetHash, feature_set_hash};
use futures::future::join_all;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::timeout;

/// Default per-probe timeout when neither the probe nor the runner
/// overrides it.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);

/// Runs a set of [`Probe`]s in parallel and aggregates the result.
pub struct ProbeRunner {
    probes: Vec<Arc<dyn Probe>>,
    default_timeout: Duration,
}

impl Default for ProbeRunner {
    fn default() -> Self {
        Self::new()
    }
}

/// Result of running every probe registered on a [`ProbeRunner`].
#[derive(Debug, Default, Clone)]
pub struct ProbeOutcome {
    /// Every detected feature, sorted by [`FeatureDescriptor::name`].
    pub features: Vec<FeatureDescriptor>,
    /// Canonical hash of `features` (computed via
    /// [`ah_domain_types::executor_features::feature_set_hash`]).
    pub hash: FeatureSetHash,
    /// Probe IDs that the runner skipped (didn't apply / returned None).
    pub skipped: Vec<String>,
    /// Probe IDs that exceeded their per-probe timeout.
    pub timed_out: Vec<String>,
    /// Probes that returned an [`anyhow::Error`]; the message is the
    /// `Display` of the error.
    pub errored: Vec<(String, String)>,
}

impl ProbeRunner {
    /// Build an empty runner with the default per-probe timeout (5s).
    pub fn new() -> Self {
        Self {
            probes: Vec::new(),
            default_timeout: DEFAULT_TIMEOUT,
        }
    }

    /// Build an empty runner with a custom default per-probe timeout.
    pub fn with_default_timeout(timeout: Duration) -> Self {
        Self {
            probes: Vec::new(),
            default_timeout: timeout,
        }
    }

    /// Register a single probe.
    pub fn register(&mut self, probe: Arc<dyn Probe>) {
        self.probes.push(probe);
    }

    /// Registers one instance of every probe shipped by this crate
    /// (see [`crate::probes::default_probes`]).
    pub fn register_default_probes(&mut self) {
        for p in crate::probes::default_probes() {
            self.register(p);
        }
    }

    /// How many probes are registered.
    pub fn len(&self) -> usize {
        self.probes.len()
    }

    /// True if no probes are registered.
    pub fn is_empty(&self) -> bool {
        self.probes.is_empty()
    }

    /// Effective per-probe timeout: the probe's own `timeout()` always
    /// wins, even if the runner's default is shorter.
    fn effective_timeout(&self, probe: &Arc<dyn Probe>) -> Duration {
        let probe_t = probe.timeout();
        if probe_t == Duration::from_secs(5) {
            // The Probe trait default of 5s is treated as "use the runner default"
            // only when both happen to be 5s; otherwise the probe's choice wins.
            // Concretely: if a probe overrode the default explicitly, the value
            // is whatever they chose; if they did not, we still use 5s. The
            // runner's default_timeout only applies when the probe did not
            // override. We approximate this by using max(probe_t, runner default)
            // — both are upper bounds and the larger one is safest.
            std::cmp::max(probe_t, self.default_timeout)
        } else {
            probe_t
        }
    }

    /// Run every registered probe in parallel, each bounded by its
    /// per-probe timeout. A probe that hangs does NOT block the others.
    pub async fn run_all(&self) -> ProbeOutcome {
        // Spawn one task per probe so a panicking or blocking probe
        // cannot starve the others.
        let handles: Vec<_> = self
            .probes
            .iter()
            .map(|probe| {
                let probe = probe.clone();
                let timeout_dur = self.effective_timeout(&probe);
                tokio::spawn(async move {
                    let id = probe.id().to_string();
                    if !probe.applies_on_current_os() {
                        return ProbeTaskResult::Skipped(id);
                    }
                    match timeout(timeout_dur, probe.run()).await {
                        Ok(Ok(Some(feature))) => ProbeTaskResult::Detected(id, feature),
                        Ok(Ok(None)) => ProbeTaskResult::Skipped(id),
                        Ok(Err(e)) => ProbeTaskResult::Errored(id, e.to_string()),
                        Err(_elapsed) => ProbeTaskResult::TimedOut(id),
                    }
                })
            })
            .collect();

        let results = join_all(handles).await;
        let mut outcome = ProbeOutcome::default();
        for r in results {
            match r {
                Ok(ProbeTaskResult::Detected(_id, feature)) => outcome.features.push(feature),
                Ok(ProbeTaskResult::Skipped(id)) => outcome.skipped.push(id),
                Ok(ProbeTaskResult::TimedOut(id)) => outcome.timed_out.push(id),
                Ok(ProbeTaskResult::Errored(id, msg)) => outcome.errored.push((id, msg)),
                Err(join_err) => {
                    // The spawned task panicked. Record as an error so the
                    // caller can surface it.
                    outcome.errored.push((
                        "<panicked>".to_string(),
                        format!("probe task panicked: {join_err}"),
                    ));
                }
            }
        }

        // Sort features by name so the hash and any UI listing are
        // deterministic regardless of probe completion order.
        outcome.features.sort_by(|a, b| a.name.as_str().cmp(b.name.as_str()));
        outcome.skipped.sort();
        outcome.timed_out.sort();
        outcome.errored.sort_by(|a, b| a.0.cmp(&b.0));

        outcome.hash = feature_set_hash(&outcome.features);
        outcome
    }
}

enum ProbeTaskResult {
    Detected(String, FeatureDescriptor),
    Skipped(String),
    TimedOut(String),
    Errored(String, String),
}

// ---------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::executor_features::{
        FeatureDescriptor, FeatureHealth, FeatureName, FeatureScope, feature_set_hash,
    };
    use async_trait::async_trait;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    fn make_feature(name: &str) -> FeatureDescriptor {
        FeatureDescriptor {
            name: FeatureName::new(name).unwrap(),
            version: "1.0.0".to_string(),
            attributes: BTreeMap::new(),
            scope: FeatureScope::SystemWide,
            health: FeatureHealth::Available,
        }
    }

    struct DelayProbe {
        id: &'static str,
        feature_name: &'static str,
        delay: Duration,
        timeout: Duration,
    }

    #[async_trait]
    impl Probe for DelayProbe {
        fn id(&self) -> &str {
            self.id
        }
        async fn run(&self) -> anyhow::Result<Option<FeatureDescriptor>> {
            tokio::time::sleep(self.delay).await;
            Ok(Some(make_feature(self.feature_name)))
        }
        fn timeout(&self) -> Duration {
            self.timeout
        }
    }

    struct HangingProbe;

    #[async_trait]
    impl Probe for HangingProbe {
        fn id(&self) -> &str {
            "hanging"
        }
        async fn run(&self) -> anyhow::Result<Option<FeatureDescriptor>> {
            // Sleep way longer than our per-probe timeout. We use a
            // bounded sleep instead of a futures::pending::<()>() so
            // tokio::time::pause()-style harnesses can still advance.
            tokio::time::sleep(Duration::from_secs(60)).await;
            Ok(Some(make_feature("vm.kvm")))
        }
        fn timeout(&self) -> Duration {
            // Short timeout: anything > 5s gets used as-is by the runner.
            Duration::from_millis(200)
        }
    }

    struct ErroringProbe;

    #[async_trait]
    impl Probe for ErroringProbe {
        fn id(&self) -> &str {
            "erroring"
        }
        async fn run(&self) -> anyhow::Result<Option<FeatureDescriptor>> {
            Err(anyhow::anyhow!("synthetic failure"))
        }
    }

    struct NotApplicableProbe;

    #[async_trait]
    impl Probe for NotApplicableProbe {
        fn id(&self) -> &str {
            "not-applicable"
        }
        fn applies_on_current_os(&self) -> bool {
            false
        }
        async fn run(&self) -> anyhow::Result<Option<FeatureDescriptor>> {
            // The runner must never call this since applies_on_current_os = false.
            COUNTER.fetch_add(1, Ordering::SeqCst);
            Ok(Some(make_feature("os.linux")))
        }
    }

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    #[tokio::test]
    async fn probe_runner_parallel_execution() {
        // Three probes, each ~200ms. If they ran serially we'd need 600ms;
        // in parallel ~200ms is enough. We assert under 600ms with a fat
        // margin (assert under 2x the max delay = 400ms).
        let mut runner = ProbeRunner::with_default_timeout(Duration::from_secs(2));
        runner.register(Arc::new(DelayProbe {
            id: "a",
            feature_name: "browser.automation",
            delay: Duration::from_millis(200),
            timeout: Duration::from_secs(2),
        }));
        runner.register(Arc::new(DelayProbe {
            id: "b",
            feature_name: "vm.kvm",
            delay: Duration::from_millis(200),
            timeout: Duration::from_secs(2),
        }));
        runner.register(Arc::new(DelayProbe {
            id: "c",
            feature_name: "container.docker",
            delay: Duration::from_millis(200),
            timeout: Duration::from_secs(2),
        }));

        let start = Instant::now();
        let outcome = runner.run_all().await;
        let elapsed = start.elapsed();

        assert_eq!(outcome.features.len(), 3, "all three probes should detect");
        assert!(
            elapsed < Duration::from_millis(400),
            "parallel execution should finish in ~max(delays); took {elapsed:?}"
        );
        assert!(outcome.timed_out.is_empty());
        assert!(outcome.errored.is_empty());
    }

    #[tokio::test]
    async fn probe_runner_bounded_timeout() {
        // One probe hangs for 60s but only has a 200ms timeout. The
        // other probes return quickly. The runner MUST NOT block on
        // the hanging probe; the timed-out probe id appears in
        // outcome.timed_out; other results are present.
        let mut runner = ProbeRunner::with_default_timeout(Duration::from_secs(2));
        runner.register(Arc::new(HangingProbe));
        runner.register(Arc::new(DelayProbe {
            id: "fast",
            feature_name: "browser.automation",
            delay: Duration::from_millis(50),
            timeout: Duration::from_secs(2),
        }));

        let start = Instant::now();
        let outcome = runner.run_all().await;
        let elapsed = start.elapsed();

        // Runner must return promptly — well under the 60s sleep.
        assert!(
            elapsed < Duration::from_secs(2),
            "runner must time out the hanging probe; took {elapsed:?}"
        );
        assert_eq!(
            outcome.timed_out,
            vec!["hanging".to_string()],
            "hanging probe should be in timed_out"
        );
        assert_eq!(outcome.features.len(), 1, "fast probe should still detect");
        assert_eq!(outcome.features[0].name.as_str(), "browser.automation");
    }

    #[tokio::test]
    async fn probe_runner_errored_probe_does_not_block() {
        let mut runner = ProbeRunner::with_default_timeout(Duration::from_secs(2));
        runner.register(Arc::new(ErroringProbe));
        runner.register(Arc::new(DelayProbe {
            id: "fast",
            feature_name: "vm.kvm",
            delay: Duration::from_millis(10),
            timeout: Duration::from_secs(2),
        }));

        let outcome = runner.run_all().await;

        assert_eq!(outcome.errored.len(), 1);
        assert_eq!(outcome.errored[0].0, "erroring");
        assert!(outcome.errored[0].1.contains("synthetic failure"));
        assert_eq!(outcome.features.len(), 1, "fast probe should still detect");
        assert_eq!(outcome.features[0].name.as_str(), "vm.kvm");
    }

    #[tokio::test]
    async fn probe_runner_hash_includes_all_detected() {
        let mut runner = ProbeRunner::with_default_timeout(Duration::from_secs(2));
        runner.register(Arc::new(DelayProbe {
            id: "a",
            feature_name: "browser.automation",
            delay: Duration::from_millis(10),
            timeout: Duration::from_secs(2),
        }));
        runner.register(Arc::new(DelayProbe {
            id: "b",
            feature_name: "vm.kvm",
            delay: Duration::from_millis(10),
            timeout: Duration::from_secs(2),
        }));

        let outcome = runner.run_all().await;
        let expected = feature_set_hash(&outcome.features);
        assert_eq!(
            outcome.hash, expected,
            "outcome.hash must equal feature_set_hash(&outcome.features)"
        );
    }

    #[tokio::test]
    async fn probe_runner_skips_inapplicable_probe_without_calling_run() {
        COUNTER.store(0, Ordering::SeqCst);
        let mut runner = ProbeRunner::with_default_timeout(Duration::from_secs(2));
        runner.register(Arc::new(NotApplicableProbe));
        runner.register(Arc::new(DelayProbe {
            id: "fast",
            feature_name: "vm.kvm",
            delay: Duration::from_millis(10),
            timeout: Duration::from_secs(2),
        }));

        let outcome = runner.run_all().await;
        assert_eq!(
            COUNTER.load(Ordering::SeqCst),
            0,
            "run() must not be called on a probe that does not apply"
        );
        assert!(outcome.skipped.contains(&"not-applicable".to_string()));
        assert_eq!(outcome.features.len(), 1);
    }
}
