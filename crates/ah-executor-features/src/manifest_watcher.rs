// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hot-reloading wrapper around [`ProbeRunner`] and
//! [`FeatureManifest`].
//!
//! A [`ManifestWatcher`] owns:
//!
//! * a `ProbeRunner` (probe library output),
//! * a manifest path (`FeatureManifest` source), and
//! * a `RwLock`-guarded snapshot of the merged result.
//!
//! Calling [`ManifestWatcher::refresh`] re-runs every probe and re-reads
//! the manifest, then merges the two and replaces the shared snapshot
//! atomically. The result is always either the old full snapshot or
//! the new full snapshot — never a partial set.
//!
//! On Unix, [`ManifestWatcher::spawn_hot_reload`] also installs a
//! `SIGHUP` handler that triggers a refresh on every signal. On
//! Windows, where SIGHUP has no equivalent, the same task polls the
//! manifest's mtime every 30 seconds and refreshes when it changes.
//!
//! Background tasks log progress via `tracing`: info on successful
//! refresh, warn on failure (the previous snapshot is retained).

use crate::manifest::{FeatureManifest, MergedFeatures, merge_with_manifest};
use crate::runner::{ProbeOutcome, ProbeRunner};
use ah_domain_types::executor_features::{
    FeatureDescriptor, FeatureName, FeatureSetHash, feature_set_hash,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;

/// Snapshot of probe output + manifest + merged feature list.
#[derive(Debug, Clone, Default)]
pub struct ProbeOutcomeWithManifest {
    /// Merged feature list (probes + manifest features + overrides).
    pub features: Vec<FeatureDescriptor>,
    /// Canonical hash over `features`.
    pub hash: FeatureSetHash,
    /// The raw probe outcome (skipped / errored / timed_out lists).
    pub probe_outcome: ProbeOutcome,
    /// The loaded manifest at the time of this snapshot.
    pub manifest: FeatureManifest,
    /// Manifest override entries that did not match any feature in the
    /// merged set. Useful for executor startup diagnostics.
    pub unmatched_overrides: Vec<FeatureName>,
}

/// Hot-reloading wrapper around a [`ProbeRunner`] + manifest file.
pub struct ManifestWatcher {
    path: PathBuf,
    runner: Arc<ProbeRunner>,
    state: RwLock<ProbeOutcomeWithManifest>,
}

impl ManifestWatcher {
    /// Builds a new watcher. The shared state starts empty; call
    /// [`refresh`](Self::refresh) at startup to populate it.
    pub fn new(path: PathBuf, runner: Arc<ProbeRunner>) -> Self {
        Self {
            path,
            runner,
            state: RwLock::new(ProbeOutcomeWithManifest::default()),
        }
    }

    /// Path to the manifest file that this watcher reads.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Re-runs every probe, re-reads the manifest, merges them, and
    /// stores the result in the shared snapshot. Returns the new
    /// snapshot to the caller for convenience.
    pub async fn refresh(&self) -> anyhow::Result<ProbeOutcomeWithManifest> {
        let probe_outcome = self.runner.run_all().await;
        let manifest = FeatureManifest::load_from(&self.path).await?;
        let MergedFeatures {
            features,
            unmatched_overrides,
        } = merge_with_manifest(probe_outcome.features.clone(), &manifest);
        let hash = feature_set_hash(&features);
        let new_state = ProbeOutcomeWithManifest {
            features,
            hash,
            probe_outcome,
            manifest,
            unmatched_overrides,
        };
        {
            let mut guard = self.state.write().await;
            *guard = new_state.clone();
        }
        Ok(new_state)
    }

    /// Snapshot the current state without triggering a refresh.
    pub async fn current(&self) -> ProbeOutcomeWithManifest {
        self.state.read().await.clone()
    }

    /// Spawns a background task that calls [`refresh`](Self::refresh):
    ///
    /// * On Unix, whenever the process receives `SIGHUP`.
    /// * On Windows (and other non-Unix targets), every 30 seconds,
    ///   but only when the manifest's modification time changed since
    ///   the previous tick.
    ///
    /// Returns the task's [`JoinHandle`](tokio::task::JoinHandle) so
    /// callers can `abort()` it on shutdown.
    pub fn spawn_hot_reload(self: Arc<Self>) -> tokio::task::JoinHandle<()> {
        #[cfg(unix)]
        {
            tokio::spawn(async move {
                let mut sig = match tokio::signal::unix::signal(
                    tokio::signal::unix::SignalKind::hangup(),
                ) {
                    Ok(s) => s,
                    Err(e) => {
                        tracing::warn!(
                            error = %e,
                            "executor-features manifest watcher: failed to install SIGHUP handler; \
                             hot-reload disabled"
                        );
                        return;
                    }
                };
                tracing::info!(
                    path = %self.path.display(),
                    "executor-features manifest watcher: SIGHUP-triggered hot-reload installed"
                );
                loop {
                    match sig.recv().await {
                        Some(()) => match self.refresh().await {
                            Ok(state) => {
                                tracing::info!(
                                    path = %self.path.display(),
                                    hash = state.hash,
                                    features = state.features.len(),
                                    "executor-features manifest watcher: refreshed on SIGHUP"
                                );
                            }
                            Err(e) => {
                                tracing::warn!(
                                    path = %self.path.display(),
                                    error = %e,
                                    "executor-features manifest watcher: refresh on SIGHUP failed; \
                                     retaining previous snapshot"
                                );
                            }
                        },
                        None => {
                            tracing::warn!(
                                "executor-features manifest watcher: SIGHUP stream closed; \
                                 hot-reload task exiting"
                            );
                            break;
                        }
                    }
                }
            })
        }

        #[cfg(not(unix))]
        {
            // No SIGHUP equivalent on Windows: poll mtime every 30s
            // and refresh on change. Documented in module-level docs.
            tokio::spawn(async move {
                let mut last_mtime: Option<std::time::SystemTime> = self.read_mtime().await;
                let mut interval = tokio::time::interval(std::time::Duration::from_secs(30));
                // Skip the immediate tick: the caller is expected to
                // have already called `refresh()` once at startup.
                interval.tick().await;
                tracing::info!(
                    path = %self.path.display(),
                    "executor-features manifest watcher: polling-based hot-reload installed (30s)"
                );
                loop {
                    interval.tick().await;
                    let current_mtime = self.read_mtime().await;
                    if current_mtime != last_mtime {
                        last_mtime = current_mtime;
                        match self.refresh().await {
                            Ok(state) => {
                                tracing::info!(
                                    path = %self.path.display(),
                                    hash = state.hash,
                                    features = state.features.len(),
                                    "executor-features manifest watcher: refreshed on mtime change"
                                );
                            }
                            Err(e) => {
                                tracing::warn!(
                                    path = %self.path.display(),
                                    error = %e,
                                    "executor-features manifest watcher: refresh on mtime change failed"
                                );
                            }
                        }
                    }
                }
            })
        }
    }

    /// Best-effort mtime lookup. Returns `None` if the manifest file
    /// does not exist (or its metadata is unavailable for any reason).
    #[allow(dead_code)] // only used on non-Unix in spawn_hot_reload.
    async fn read_mtime(&self) -> Option<std::time::SystemTime> {
        match tokio::fs::metadata(&self.path).await {
            Ok(md) => md.modified().ok(),
            Err(_) => None,
        }
    }
}

// Re-exporting Duration for downstream tests/doctests.
#[allow(dead_code)]
const _DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(30);

// ---------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Probe;
    use ah_domain_types::executor_features::{FeatureHealth, FeatureName, FeatureScope};
    use async_trait::async_trait;
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use tempfile::TempDir;

    fn make_feature(name: &str) -> FeatureDescriptor {
        FeatureDescriptor {
            name: FeatureName::new(name).unwrap(),
            version: "1.0.0".to_string(),
            attributes: BTreeMap::new(),
            scope: FeatureScope::SystemWide,
            health: FeatureHealth::Available,
        }
    }

    struct FixedProbe {
        id: &'static str,
        feature_name: &'static str,
    }

    #[async_trait]
    impl Probe for FixedProbe {
        fn id(&self) -> &str {
            self.id
        }
        async fn run(&self) -> anyhow::Result<Option<FeatureDescriptor>> {
            Ok(Some(make_feature(self.feature_name)))
        }
    }

    fn fixed_runner(feature: &'static str) -> Arc<ProbeRunner> {
        let mut runner = ProbeRunner::new();
        runner.register(Arc::new(FixedProbe {
            id: "fixed",
            feature_name: feature,
        }));
        Arc::new(runner)
    }

    #[tokio::test]
    async fn watcher_refresh_uses_current_manifest() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("executor-features.yaml");

        // Initial manifest with one health override.
        let initial = r#"
overrides:
  - name: browser.automation
    health:
      unavailable:
        reason: "initial"
"#;
        tokio::fs::write(&path, initial).await.unwrap();

        let watcher = ManifestWatcher::new(path.clone(), fixed_runner("browser.automation"));
        let snap1 = watcher.refresh().await.unwrap();
        assert_eq!(snap1.features.len(), 1);
        match &snap1.features[0].health {
            FeatureHealth::Unavailable { reason } => assert_eq!(reason, "initial"),
            other => panic!("expected Unavailable initial, got {other:?}"),
        }

        // Modify the manifest and refresh again.
        let updated = r#"
overrides:
  - name: browser.automation
    health:
      unavailable:
        reason: "updated"
"#;
        tokio::fs::write(&path, updated).await.unwrap();

        let snap2 = watcher.refresh().await.unwrap();
        match &snap2.features[0].health {
            FeatureHealth::Unavailable { reason } => assert_eq!(reason, "updated"),
            other => panic!("expected Unavailable updated, got {other:?}"),
        }
        assert_ne!(
            snap1.hash, snap2.hash,
            "hash should differ between manifest revisions"
        );
    }

    #[tokio::test]
    async fn watcher_current_returns_last_refreshed() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("executor-features.yaml");
        tokio::fs::write(
            &path,
            r#"
overrides:
  - name: vm.kvm
    health:
      degraded:
        reason: "smoke test"
"#,
        )
        .await
        .unwrap();

        let watcher = ManifestWatcher::new(path.clone(), fixed_runner("vm.kvm"));
        let refreshed = watcher.refresh().await.unwrap();
        let current = watcher.current().await;
        assert_eq!(refreshed.features.len(), current.features.len());
        assert_eq!(refreshed.hash, current.hash);
        assert_eq!(refreshed.features[0].name, current.features[0].name);
    }

    #[cfg(target_family = "unix")]
    mod unix {
        use super::*;
        use std::sync::Arc;
        use std::time::Duration;

        /// Sends SIGHUP to the current process. Used to exercise the
        /// hot-reload signal handler from inside the test process.
        fn raise_sighup() {
            // SAFETY: `libc::raise` is async-signal-safe; we are
            // calling it from a normal test context, not a signal
            // handler. The signal is delivered to the current process.
            unsafe {
                libc::raise(libc::SIGHUP);
            }
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn hot_reload_on_sighup() {
            let dir = TempDir::new().unwrap();
            let path = dir.path().join("executor-features.yaml");

            // Initial manifest.
            tokio::fs::write(
                &path,
                r#"
overrides:
  - name: browser.automation
    health:
      unavailable:
        reason: "before"
"#,
            )
            .await
            .unwrap();

            let watcher = Arc::new(ManifestWatcher::new(
                path.clone(),
                fixed_runner("browser.automation"),
            ));
            // Populate initial state and install the hot-reload task
            // BEFORE we raise SIGHUP. The watcher's SIGHUP handler is
            // installed inside the spawned task, so we need a brief
            // yield to let it run before sending the signal.
            let snap_initial = watcher.refresh().await.unwrap();
            match &snap_initial.features[0].health {
                FeatureHealth::Unavailable { reason } => assert_eq!(reason, "before"),
                other => panic!("expected Unavailable before, got {other:?}"),
            }
            let handle = Arc::clone(&watcher).spawn_hot_reload();
            // Give the spawned task a chance to install the SIGHUP
            // handler. `tokio::task::yield_now` plus a small sleep is
            // sufficient on stable runtimes.
            tokio::time::sleep(Duration::from_millis(100)).await;

            // Modify the manifest and raise SIGHUP.
            tokio::fs::write(
                &path,
                r#"
overrides:
  - name: browser.automation
    health:
      unavailable:
        reason: "after"
"#,
            )
            .await
            .unwrap();
            raise_sighup();

            // Wait for the watcher to reflect the new manifest.
            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            let mut last = snap_initial.clone();
            loop {
                if tokio::time::Instant::now() > deadline {
                    panic!(
                        "watcher did not pick up new manifest within 2s; \
                         last seen health = {:?}",
                        last.features.first().map(|f| f.health.clone())
                    );
                }
                let snap = watcher.current().await;
                if let Some(f) = snap.features.first() {
                    if let FeatureHealth::Unavailable { reason } = &f.health {
                        if reason == "after" {
                            break;
                        }
                    }
                }
                last = snap;
                tokio::time::sleep(Duration::from_millis(25)).await;
            }

            handle.abort();
            let _ = handle.await;
        }
    }
}
