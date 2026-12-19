// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! render: the pure function from a declared environment and its access
//! fragment to one service's artifacts (`specs/Cloud-Environments.md` §
//! Layers, § Rendered artifacts per service).
//!
//! A [`RenderedEnvironment`] is what provision writes (setup text, committed
//! files, service settings) plus what it names (secrets, network hosts). It
//! carries no credential. Its [`RenderedEnvironment::digest`] is what a
//! binding records, so `ah cloud env status` reports drift and `apply`
//! changes nothing when the digest is unchanged.

mod antigravity;
mod claude;
mod codex;
mod copilot;
mod cursor;

use std::collections::BTreeMap;
use std::path::{Component, Path};

use serde::Serialize;
use sha2::{Digest as _, Sha256};

use crate::access::AccessFragment;
use crate::declaration::{BundleRef, DeclarationError, DeclaredEnvironment, NetworkLevel};
use crate::service::{CredentialTier, ServiceId};

/// The manifest file [`RenderedEnvironment::write_to_dir`] writes beside the
/// artifacts.
pub const MANIFEST_FILE: &str = "render.json";

/// The first line of every rendered text artifact that can carry a comment.
pub const GENERATED_NOTICE: &str = "Rendered by `ah cloud env render` from .agents/cloud-environments.toml; edit the declaration, not this file.";

/// Where provision puts an artifact.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(tag = "kind", content = "setting", rename_all = "kebab-case")]
pub enum Destination {
    /// Committed to the repository at the artifact's path.
    Commit,
    /// Written into the named setting of the service's environment (through
    /// its API, CLI or browser route).
    Setting(String),
}

/// One rendered artifact.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RenderedArtifact {
    /// Its content.
    #[serde(skip)]
    pub content: String,
    /// Where provision puts it.
    pub destination: Destination,
}

/// One service's rendering of one environment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RenderedEnvironment {
    /// The service.
    pub service: ServiceId,
    /// The declared environment.
    pub environment: String,
    /// The environment's name on the service (or the project, for
    /// Antigravity; the repository, for Copilot).
    pub service_name: String,
    /// The bundle selection the setup restores.
    pub bundle: BundleRef,
    /// The repositories attached to tasks.
    pub repos: Vec<String>,
    /// The network level.
    pub network_level: NetworkLevel,
    /// The hosts beyond the package registries.
    pub network_hosts: Vec<String>,
    /// The secret names the service must hold (values come from the
    /// operator's credential store at provision).
    pub secret_names: Vec<String>,
    /// The credential tier the setup was rendered for.
    pub credential_tier: CredentialTier,
    /// The secret the setup reads the artifact-reader credential from.
    pub credential_secret: Option<String>,
    /// The artifacts, by path relative to the render's output directory
    /// (for a `Commit` artifact, also its path in the repository).
    pub artifacts: BTreeMap<String, RenderedArtifact>,
}

/// The manifest's view of an artifact: its destination and content digest.
#[derive(Serialize)]
struct ManifestArtifact<'a> {
    destination: &'a Destination,
    sha256: String,
}

/// The manifest without the digest: what the digest is computed over.
#[derive(Serialize)]
struct ManifestBody<'a> {
    service: ServiceId,
    environment: &'a str,
    service_name: &'a str,
    bundle: &'a BundleRef,
    repos: &'a [String],
    network_level: NetworkLevel,
    network_hosts: &'a [String],
    secret_names: &'a [String],
    credential_tier: CredentialTier,
    credential_secret: Option<&'a str>,
    artifacts: BTreeMap<&'a str, ManifestArtifact<'a>>,
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

impl RenderedEnvironment {
    fn manifest_body(&self) -> ManifestBody<'_> {
        ManifestBody {
            service: self.service,
            environment: &self.environment,
            service_name: &self.service_name,
            bundle: &self.bundle,
            repos: &self.repos,
            network_level: self.network_level,
            network_hosts: &self.network_hosts,
            secret_names: &self.secret_names,
            credential_tier: self.credential_tier,
            credential_secret: self.credential_secret.as_deref(),
            artifacts: self
                .artifacts
                .iter()
                .map(|(path, artifact)| {
                    (
                        path.as_str(),
                        ManifestArtifact {
                            destination: &artifact.destination,
                            sha256: sha256_hex(artifact.content.as_bytes()),
                        },
                    )
                })
                .collect(),
        }
    }

    /// The rendered digest, `sha256:<hex>`, over the manifest (every
    /// artifact's destination and content digest, the secret names, the
    /// network, the repositories and the names). Two renderings with the
    /// same digest provision the same environment.
    pub fn digest(&self) -> String {
        let body = serde_json::to_value(self.manifest_body())
            .and_then(|value| serde_json::to_vec(&canonical_json(&value)))
            .expect("the manifest is plain data and always serializes");
        format!("sha256:{}", sha256_hex(&body))
    }

    /// The manifest as JSON: the digest, then the body.
    pub fn manifest_json(&self) -> serde_json::Value {
        let mut value = serde_json::to_value(self.manifest_body())
            .expect("the manifest is plain data and always serializes");
        if let serde_json::Value::Object(map) = &mut value {
            map.insert("digest".into(), serde_json::Value::String(self.digest()));
        }
        canonical_json(&value)
    }

    /// Write every artifact under `dir` at its path, and the manifest as
    /// [`MANIFEST_FILE`]. Existing files at those paths are replaced;
    /// nothing else in `dir` is touched.
    pub fn write_to_dir(&self, dir: &Path) -> std::io::Result<()> {
        for (path, artifact) in &self.artifacts {
            let target = dir.join(path);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&target, &artifact.content)?;
        }
        std::fs::create_dir_all(dir)?;
        std::fs::write(dir.join(MANIFEST_FILE), json_text(&self.manifest_json()))
    }
}

/// Render `env` for `service` with the family's access fragment (resolved
/// for the service's credential tier).
///
/// Pure: reads nothing and writes nothing. Refuses a service the
/// environment does not name.
pub fn render(
    service: ServiceId,
    env: &DeclaredEnvironment,
    access: &AccessFragment,
) -> Result<RenderedEnvironment, DeclarationError> {
    if !env.services.names(service) {
        return Err(DeclarationError::ServiceNotDeclared {
            environment: env.name.clone(),
            service,
        });
    }
    let (service_name, artifacts) = match service {
        ServiceId::Claude => claude::render(env, access),
        ServiceId::Codex => codex::render(env, access),
        ServiceId::Cursor => cursor::render(env, access),
        ServiceId::Copilot => copilot::render(env, access),
        ServiceId::Antigravity => antigravity::render(env, access),
    };
    debug_assert!(artifacts.keys().all(|p| is_relative_plain(p)));
    Ok(RenderedEnvironment {
        service,
        environment: env.name.clone(),
        service_name,
        bundle: env.bundle.clone(),
        repos: env.repos.clone(),
        network_level: env.network.level,
        network_hosts: env.network.hosts.clone(),
        secret_names: env.secrets.clone(),
        credential_tier: access.tier,
        credential_secret: access.secret.clone(),
        artifacts,
    })
}

fn is_relative_plain(path: &str) -> bool {
    Path::new(path).components().all(|c| matches!(c, Component::Normal(_)))
}

/// The default name of an environment on a service: `ah-<environment>`.
fn default_service_name(env: &DeclaredEnvironment, declared: Option<&String>) -> String {
    declared.cloned().unwrap_or_else(|| format!("ah-{}", env.name))
}

/// The bash setup script every service runs (spec § One setup fragment for
/// every service): the notice, strict mode, the access fragment and, when
/// `on_start` is given, the per-session commands.
fn setup_script(
    env: &DeclaredEnvironment,
    access: &AccessFragment,
    preamble: &[&str],
    on_start: bool,
) -> String {
    let mut out = String::from("#!/usr/bin/env bash\n");
    out.push_str(&format!("# {GENERATED_NOTICE}\n"));
    out.push_str(&format!(
        "# Environment {}: bundle {} (family {}).\n",
        env.name, env.bundle.selector, env.bundle.family
    ));
    for line in preamble {
        out.push_str(&format!("# {line}\n"));
    }
    out.push_str("set -euo pipefail\n\n");
    out.push_str(&access.text);
    if on_start && !env.on_start.is_empty() {
        out.push('\n');
        out.push_str(&on_start_lines(env));
    }
    out
}

/// The on-start commands as script lines, after a comment.
fn on_start_lines(env: &DeclaredEnvironment) -> String {
    let mut out = String::from("# ah: on-start, per session, after the restore.\n");
    for command in &env.on_start {
        out.push_str(command);
        out.push('\n');
    }
    out
}

/// A standalone on-start script (a per-session hook's body), or `None` when
/// nothing is declared.
fn on_start_script(env: &DeclaredEnvironment) -> Option<String> {
    if env.on_start.is_empty() {
        return None;
    }
    let mut out = String::from("#!/usr/bin/env bash\n");
    out.push_str(&format!("# {GENERATED_NOTICE}\n"));
    out.push_str("set -euo pipefail\n");
    out.push_str(&on_start_lines(env));
    Some(out)
}

/// `value` with every object's keys in sorted order.
///
/// serde_json keeps an object's insertion order when any crate in the build
/// enables its `preserve_order` feature (Cargo unifies features), and sorts
/// the keys otherwise. A rendering, and so its digest, must not depend on
/// which binary made it, so every JSON text is written from this form.
pub fn canonical_json(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = serde_json::Map::new();
            for key in keys {
                out.insert(key.clone(), canonical_json(&map[key]));
            }
            serde_json::Value::Object(out)
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(canonical_json).collect())
        }
        other => other.clone(),
    }
}

/// Pretty JSON, keys sorted ([`canonical_json`]), with a trailing newline.
fn json_text(value: &serde_json::Value) -> String {
    let mut text = serde_json::to_string_pretty(&canonical_json(value))
        .expect("a JSON value always serializes");
    text.push('\n');
    text
}

fn setting(name: &str) -> Destination {
    Destination::Setting(name.to_string())
}

fn artifact(content: String, destination: Destination) -> RenderedArtifact {
    RenderedArtifact {
        content,
        destination,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_json_sorts_nested_keys_whatever_the_map_order() {
        let mut inner = serde_json::Map::new();
        inner.insert("z".into(), serde_json::json!(1));
        inner.insert("a".into(), serde_json::json!([{"y": 1, "b": 2}]));
        let mut outer = serde_json::Map::new();
        outer.insert("m".into(), serde_json::Value::Object(inner));
        outer.insert("c".into(), serde_json::json!(null));
        let text = json_text(&serde_json::Value::Object(outer));
        let positions: Vec<usize> = ["\"c\"", "\"m\"", "\"a\"", "\"b\"", "\"y\"", "\"z\""]
            .iter()
            .map(|k| text.find(k).unwrap())
            .collect();
        assert!(positions.windows(2).all(|w| w[0] < w[1]), "{text}");
    }
}
