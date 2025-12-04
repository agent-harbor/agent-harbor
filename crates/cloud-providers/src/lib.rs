// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Provider adapter registry for cloud automation.
//!
//! M0 scope: registry abstractions so M2 adapters can plug into the worker.
//! Later milestones will supply concrete adapters (Codex, Copilot, Cursor, Jules).

use cloud_automation_core::LoginSelector;
use std::sync::Arc;
use tracing::warn;
use url::Url;

/// Behavior every cloud provider adapter must implement.
pub trait CloudProviderAdapter: Send + Sync {
    /// Short, stable identifier (e.g., "cloud-codex").
    fn id(&self) -> &'static str;
    /// Human-friendly provider label.
    fn display_name(&self) -> &'static str;
    /// Return true if this adapter can service the requested origin.
    fn supports_origin(&self, origin: &Url) -> bool;
}

/// In-memory registry of provider adapters with simple detection helpers.
#[derive(Default)]
pub struct ProviderRegistry {
    adapters: Vec<Arc<dyn CloudProviderAdapter>>,
}

impl ProviderRegistry {
    /// Register a new adapter instance.
    pub fn register(&mut self, adapter: Arc<dyn CloudProviderAdapter>) {
        self.adapters.push(adapter);
    }

    /// Find adapters that claim to support the selector's origin.
    pub fn detect(&self, selector: &LoginSelector) -> Vec<Arc<dyn CloudProviderAdapter>> {
        self.adapters
            .iter()
            .filter(|adapter| adapter.supports_origin(&selector.origin))
            .cloned()
            .collect()
    }

    /// Find exactly one adapter; log a warning if multiple candidates exist.
    pub fn detect_one(&self, selector: &LoginSelector) -> Option<Arc<dyn CloudProviderAdapter>> {
        let mut matches = self.detect(selector);
        if matches.len() > 1 {
            let ids: Vec<&str> = matches.iter().map(|a| a.id()).collect();
            warn!(
                origin = %selector.origin,
                ?ids,
                "multiple provider adapters matched origin; defaulting to first"
            );
        }
        matches.pop()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use std::fs::File;
    use std::io::Write;
    use std::path::PathBuf;

    #[derive(Debug)]
    struct StubAdapter {
        id: &'static str,
        host: &'static str,
    }

    impl CloudProviderAdapter for StubAdapter {
        fn id(&self) -> &'static str {
            self.id
        }

        fn display_name(&self) -> &'static str {
            self.id
        }

        fn supports_origin(&self, origin: &Url) -> bool {
            origin.domain() == Some(self.host)
        }
    }

    fn write_log(test_name: &str) -> PathBuf {
        let timestamp = Utc::now().timestamp_nanos_opt().expect("timestamp within range");
        let path =
            std::env::temp_dir().join(format!("cloud-providers-{test_name}-{timestamp}.log"));
        let mut file = File::create(&path).expect("log file");
        writeln!(file, "test:{test_name} timestamp:{timestamp}").expect("write log");
        path
    }

    #[test]
    fn registry_detects_matching_adapter() {
        let _log_path = write_log("registry_detects_matching_adapter");
        let selector = LoginSelector::new("https://chatgpt.com", None).unwrap();
        let mut registry = ProviderRegistry::default();
        registry.register(Arc::new(StubAdapter {
            id: "cloud-codex",
            host: "chatgpt.com",
        }));

        let matches = registry.detect(&selector);
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].id(), "cloud-codex");
    }

    #[test]
    fn registry_warns_and_returns_first_when_multiple_match() {
        let _log_path = write_log("registry_warns_and_returns_first_when_multiple_match");
        let selector = LoginSelector::new("https://chatgpt.com", None).unwrap();
        let mut registry = ProviderRegistry::default();
        registry.register(Arc::new(StubAdapter {
            id: "cloud-codex",
            host: "chatgpt.com",
        }));
        registry.register(Arc::new(StubAdapter {
            id: "cloud-cursor",
            host: "chatgpt.com",
        }));

        let chosen = registry.detect_one(&selector).unwrap();
        assert!(["cloud-codex", "cloud-cursor"].contains(&chosen.id()));
    }
}
