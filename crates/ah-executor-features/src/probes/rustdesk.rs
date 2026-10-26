// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! RustDesk remote-control daemon detection.

use super::Probe;
use ah_domain_types::executor_features::{
    FeatureDescriptor, FeatureHealth, FeatureScope, canonical,
};
use async_trait::async_trait;
use std::collections::BTreeMap;

#[derive(Debug, Default)]
pub struct RustDeskProbe;

async fn read_version() -> Option<String> {
    if which::which("rustdesk").is_err() {
        return None;
    }
    use tokio::process::Command;
    let mut command = Command::new("rustdesk");
    command.arg("--version");
    let out = super::tool_output(command, super::TOOL_COMMAND_TIMEOUT).await?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?;
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

#[async_trait]
impl Probe for RustDeskProbe {
    fn id(&self) -> &str {
        "rustdesk"
    }

    async fn run(&self) -> anyhow::Result<Option<FeatureDescriptor>> {
        let has_client = which::which("rustdesk").is_ok();
        let has_server = which::which("rustdesk-server").is_ok();
        if !has_client && !has_server {
            return Ok(None);
        }

        let mut attributes: BTreeMap<String, serde_json::Value> = BTreeMap::new();
        if let Some(v) = read_version().await {
            attributes.insert("version".to_string(), serde_json::Value::String(v));
        }

        Ok(Some(FeatureDescriptor {
            name: (*canonical::DESKTOP_RUSTDESK).clone(),
            version: "1.0.0".to_string(),
            attributes,
            scope: FeatureScope::Singleton,
            health: FeatureHealth::Available,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_non_empty() {
        assert!(!RustDeskProbe::default().id().is_empty());
    }

    #[tokio::test]
    async fn probe_does_not_panic_when_missing() {
        let _ = RustDeskProbe::default().run().await.expect("probe must not error");
    }
}
