// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Container runtime detection (Docker / Podman / gVisor).

use super::Probe;
use ah_domain_types::executor_features::{
    FeatureDescriptor, FeatureHealth, FeatureScope, canonical,
};
use async_trait::async_trait;
use std::collections::BTreeMap;

// ---------------------------------------------------------------------
// Docker
// ---------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct DockerProbe;

fn docker_version_command() -> tokio::process::Command {
    let mut command = tokio::process::Command::new("docker");
    // Its plugins are whatever the host installed.
    ah_proc_contain::server_secrets::scrub_tokio(&mut command);
    command.args(["version", "--format", "{{.Client.Version}}"]);
    command
}

async fn read_docker_version() -> Option<String> {
    let command = docker_version_command();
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
impl Probe for DockerProbe {
    fn id(&self) -> &str {
        "docker"
    }

    async fn run(&self) -> anyhow::Result<Option<FeatureDescriptor>> {
        if which::which("docker").is_err() {
            return Ok(None);
        }
        let mut attributes: BTreeMap<String, serde_json::Value> = BTreeMap::new();
        if let Some(v) = read_docker_version().await {
            attributes.insert("version".to_string(), serde_json::Value::String(v));
        }
        Ok(Some(FeatureDescriptor {
            name: (*canonical::CONTAINER_DOCKER).clone(),
            version: "1.0.0".to_string(),
            attributes,
            scope: FeatureScope::SystemWide,
            health: FeatureHealth::Available,
        }))
    }
}

// ---------------------------------------------------------------------
// Podman
// ---------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct PodmanProbe;

fn podman_version_command() -> tokio::process::Command {
    let mut command = tokio::process::Command::new("podman");
    // Its plugins are whatever the host installed.
    ah_proc_contain::server_secrets::scrub_tokio(&mut command);
    command.args(["version", "--format", "{{.Client.Version}}"]);
    command
}

async fn read_podman_version() -> Option<String> {
    let command = podman_version_command();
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
impl Probe for PodmanProbe {
    fn id(&self) -> &str {
        "podman"
    }

    async fn run(&self) -> anyhow::Result<Option<FeatureDescriptor>> {
        if which::which("podman").is_err() {
            return Ok(None);
        }
        let mut attributes: BTreeMap<String, serde_json::Value> = BTreeMap::new();
        if let Some(v) = read_podman_version().await {
            attributes.insert("version".to_string(), serde_json::Value::String(v));
        }
        Ok(Some(FeatureDescriptor {
            name: (*canonical::CONTAINER_PODMAN).clone(),
            version: "1.0.0".to_string(),
            attributes,
            scope: FeatureScope::SystemWide,
            health: FeatureHealth::Available,
        }))
    }
}

// ---------------------------------------------------------------------
// gVisor (runsc)
// ---------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct GvisorProbe;

#[async_trait]
impl Probe for GvisorProbe {
    fn id(&self) -> &str {
        "gvisor"
    }

    async fn run(&self) -> anyhow::Result<Option<FeatureDescriptor>> {
        if which::which("runsc").is_err() {
            return Ok(None);
        }
        Ok(Some(FeatureDescriptor {
            name: (*canonical::CONTAINER_GVISOR).clone(),
            version: "1.0.0".to_string(),
            attributes: BTreeMap::new(),
            scope: FeatureScope::SystemWide,
            health: FeatureHealth::Available,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_version_probes_inherit_no_server_secret() {
        use ah_proc_contain::server_secrets::command_is_scrubbed;
        assert!(
            command_is_scrubbed(docker_version_command().as_std()),
            "docker"
        );
        assert!(
            command_is_scrubbed(podman_version_command().as_std()),
            "podman"
        );
    }

    #[test]
    fn ids_non_empty() {
        assert!(!DockerProbe::default().id().is_empty());
        assert!(!PodmanProbe::default().id().is_empty());
        assert!(!GvisorProbe::default().id().is_empty());
    }

    #[tokio::test]
    async fn probes_do_not_panic_when_missing() {
        let _ = DockerProbe::default().run().await.expect("docker probe");
        let _ = PodmanProbe::default().run().await.expect("podman probe");
        let _ = GvisorProbe::default().run().await.expect("gvisor probe");
    }
}
