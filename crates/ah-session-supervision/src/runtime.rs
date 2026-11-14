// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Central, non-downgrading runtime resolution for managed production launch.
//!
//! A process with no installed-runtime markers is an explicit source/development
//! runtime: its absolute executable path and SHA-256 identity are persisted and
//! it owns no activation pins. Once any installed marker is present, resolution
//! must complete through the activation store; missing or inconsistent markers
//! are errors and never silently fall back to development mode.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use ah_activation_store::{ActivationStore, RuntimeRootSource};
use ah_domain_types::{
    ActivationPayloadIdentity, ActivationPayloadSource, session_obligation_payload_reference_id,
};
use ah_local_db::RuntimePayloadClassification;
use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};

/// Environment variables only an installed runtime sets.
///
/// `AH_DAEMON_PAYLOAD_VERSION` is deliberately absent. It is the daemon's
/// PID-file identity (a fingerprint of the executable a client compares
/// against, `specs/Live-Upgrades.md` § "Daemon identity"), and every CLI spawn
/// of a daemon passes it, a source build's included. Counting it as a marker
/// made every daemon a source-built `ah` started refuse every session it
/// launched ("may not downgrade to development mode"). The activation store's
/// version id is carried by `AH_RUNTIME_VERSION` and `AH_RUNNER_VERSION`.
const INSTALLED_RUNTIME_MARKERS: &[&str] = &[
    "AH_ACTIVATION_STORE",
    "AH_RUNTIME_ROOT",
    "AH_RUNTIME_ROOT_CHANNEL",
    "AH_RUNTIME_GC_ROOT",
    "AH_RUNTIME_VERSION",
    "AH_RUNNER_VERSION",
];

/// Runtime identity collected once before the canonical intent is built.
#[derive(Debug)]
pub struct ResolvedManagedRuntime {
    store: Option<ActivationStore>,
    payloads: Vec<ActivationPayloadIdentity>,
    classification: RuntimePayloadClassification,
    executable_path: PathBuf,
    executable_identity: String,
}

impl ResolvedManagedRuntime {
    /// Activation store used for installed payload pins. Development/source
    /// runtimes intentionally return `None`.
    pub fn store(&self) -> Option<&ActivationStore> {
        self.store.as_ref()
    }

    pub fn payloads(&self) -> &[ActivationPayloadIdentity] {
        &self.payloads
    }

    pub fn classification(&self) -> &RuntimePayloadClassification {
        &self.classification
    }

    pub fn executable_path(&self) -> &Path {
        &self.executable_path
    }

    pub fn executable_identity(&self) -> &str {
        &self.executable_identity
    }
}

/// Resolve an installed runtime with complete live-reference inputs, or an
/// explicit source/development runtime only when no installed marker exists.
pub fn resolve_current_managed_runtime(
    session_id: &str,
    component: &str,
) -> Result<ResolvedManagedRuntime> {
    let executable_path = std::env::current_exe().context("resolve current AH executable")?;
    resolve_managed_runtime_for_executable(session_id, component, executable_path)
}

/// [`resolve_current_managed_runtime`] for a launcher executable other than the
/// current process: an adapter that starts `ah` from a path it resolved
/// records and hashes *that* executable. The installed-runtime classification
/// still comes from the process environment and activation store, because the
/// payload a launch is pinned to is the installation, not a file.
pub fn resolve_managed_runtime_for_executable(
    session_id: &str,
    component: &str,
    executable_path: PathBuf,
) -> Result<ResolvedManagedRuntime> {
    ensure!(
        !session_id.trim().is_empty(),
        "managed runtime session ID is empty"
    );
    ensure!(
        !component.trim().is_empty(),
        "managed runtime component is empty"
    );
    ensure!(
        executable_path.is_absolute(),
        "AH executable path is not absolute"
    );
    let executable_identity = sha256_file(&executable_path)?;
    let present_markers: Vec<_> = INSTALLED_RUNTIME_MARKERS
        .iter()
        .filter(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
        .copied()
        .collect();

    if present_markers.is_empty() {
        return Ok(ResolvedManagedRuntime {
            store: None,
            payloads: Vec::new(),
            classification: RuntimePayloadClassification::DevelopmentSource {
                executable_path: executable_path.to_string_lossy().into_owned(),
                artifact_identity: executable_identity.clone(),
            },
            executable_path,
            executable_identity,
        });
    }

    let store_root = required_absolute_environment_path("AH_ACTIVATION_STORE").with_context(|| {
        format!(
            "installed runtime markers are present ({}) and may not downgrade to development mode",
            present_markers.join(", ")
        )
    })?;
    let store = ActivationStore::open(&store_root)
        .with_context(|| format!("open activation store {}", store_root.display()))?;
    let current = store
        .current_runtime()
        .context("read current managed runtime")?
        .context("AH activation store has no current runtime")?;
    ensure!(
        current.root.is_absolute(),
        "current managed runtime root is not absolute: {}",
        current.root.display()
    );

    let (version, source) = match current.source {
        RuntimeRootSource::ActivationStoreVersion { version } => (
            version.as_str().to_string(),
            ActivationPayloadSource::ActivationStoreVersion,
        ),
        RuntimeRootSource::ImmutablePackageRoot { channel } => {
            ensure!(
                !channel.trim().is_empty(),
                "immutable runtime channel is empty"
            );
            let version = first_non_empty_environment(&[
                "AH_RUNTIME_VERSION",
                "AH_DAEMON_PAYLOAD_VERSION",
                "AH_RUNNER_VERSION",
            ])
            .or_else(|| current.metadata.get("version_id").cloned())
            .context(
                "immutable current runtime has no AH runtime version or version_id metadata",
            )?;
            let gc_root = std::env::var_os("AH_RUNTIME_GC_ROOT")
                .map(PathBuf::from)
                .map(|daemon_gc_root| {
                    ensure!(
                        daemon_gc_root.is_absolute(),
                        "AH_RUNTIME_GC_ROOT must be an absolute path"
                    );
                    let gc_parent = daemon_gc_root.parent().context(
                        "AH_RUNTIME_GC_ROOT has no parent for a session-owned immutable payload pin",
                    )?;
                    let reference_id = session_obligation_payload_reference_id(session_id, component)
                        .context("derive managed runtime payload reference identity")?;
                    Ok::<_, anyhow::Error>(gc_parent.join(reference_id))
                })
                .transpose()?;
            ensure!(
                channel != "nix" || gc_root.is_some(),
                "nix managed runtime requires AH_RUNTIME_GC_ROOT"
            );
            (
                version,
                ActivationPayloadSource::ImmutablePackageRoot {
                    channel,
                    gc_root: gc_root.map(|path| path.to_string_lossy().into_owned()),
                },
            )
        }
        RuntimeRootSource::NixStorePath | RuntimeRootSource::ExternalDependency => {
            bail!("legacy current runtime source cannot authorize a managed launch")
        }
    };

    Ok(ResolvedManagedRuntime {
        store: Some(store),
        payloads: vec![ActivationPayloadIdentity {
            component: component.to_string(),
            version,
            root: current.root.to_string_lossy().into_owned(),
            source,
        }],
        classification: RuntimePayloadClassification::InstalledManaged,
        executable_path,
        executable_identity,
    })
}

fn required_absolute_environment_path(name: &str) -> Result<PathBuf> {
    let value = std::env::var_os(name).with_context(|| format!("{name} is required"))?;
    let path = PathBuf::from(value);
    ensure!(path.is_absolute(), "{name} must be an absolute path");
    Ok(path)
}

fn first_non_empty_environment(names: &[&str]) -> Option<String> {
    names
        .iter()
        .filter_map(|name| std::env::var(name).ok())
        .find(|value| !value.trim().is_empty())
}

fn sha256_file(path: &Path) -> Result<String> {
    let mut file =
        File::open(path).with_context(|| format!("open runtime executable {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .with_context(|| format!("hash runtime executable {}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("sha256:{:x}", hasher.finalize()))
}
