// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Bindings: which rendered digest each service environment carries
//! (`specs/Cloud-Environments.md` § Layers, "The binding").
//!
//! `ah cloud env apply` writes an environment only when its rendered digest
//! differs from its binding's, because on Claude Code and Codex any change
//! to the setup text rebuilds the environment's cache; `ah cloud env status`
//! compares the bindings with a fresh rendering and reports drift without
//! opening a service.
//!
//! The bindings are kept on this device in one JSON file
//! ([`BindingStore`]), written atomically (a temporary file renamed over
//! it). No binding holds a credential.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::cloud_service::{Account, Binding, CloudService, ServiceError};
use crate::render::RenderedEnvironment;
use crate::service::ServiceId;

/// The binding file's name under the state directory.
pub const BINDINGS_FILE: &str = "cloud-env-bindings.json";

/// Why the binding file could not be read or written.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the cloud-environment bindings at {path}: {reason}")]
pub struct BindingStoreError {
    /// The file.
    pub path: PathBuf,
    /// Why.
    pub reason: String,
}

#[derive(Default, Serialize, Deserialize)]
struct BindingFile {
    version: u32,
    bindings: Vec<Binding>,
}

/// The device's bindings, one JSON file.
#[derive(Clone, Debug)]
pub struct BindingStore {
    path: PathBuf,
}

impl BindingStore {
    /// The store at `path` (created on the first write).
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// The file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn fail(&self, reason: impl ToString) -> BindingStoreError {
        BindingStoreError {
            path: self.path.clone(),
            reason: reason.to_string(),
        }
    }

    /// Every binding, sorted by service, account and environment.
    pub fn load(&self) -> Result<Vec<Binding>, BindingStoreError> {
        let text = match std::fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(self.fail(e)),
        };
        let file: BindingFile = serde_json::from_str(&text).map_err(|e| self.fail(e))?;
        if file.version != 1 {
            return Err(self.fail(format!("unknown version {}", file.version)));
        }
        let mut bindings = file.bindings;
        bindings.sort_by(|a, b| key(a).cmp(&key(b)));
        Ok(bindings)
    }

    /// The binding of `(service, account, environment)`.
    pub fn get(
        &self,
        service: ServiceId,
        account: &str,
        environment: &str,
    ) -> Result<Option<Binding>, BindingStoreError> {
        Ok(self.load()?.into_iter().find(|b| key(b) == (service, account, environment)))
    }

    /// Insert or replace `binding` (by service, account and environment).
    pub fn put(&self, binding: Binding) -> Result<(), BindingStoreError> {
        let mut bindings = self.load()?;
        bindings.retain(|b| key(b) != key(&binding));
        bindings.push(binding);
        bindings.sort_by(|a, b| key(a).cmp(&key(b)));
        let mut text = serde_json::to_string_pretty(&BindingFile {
            version: 1,
            bindings,
        })
        .map_err(|e| self.fail(e))?;
        text.push('\n');
        write_atomically(&self.path, &text).map_err(|e| self.fail(e))
    }
}

/// Write `text` to `path` atomically: a temporary file beside it, renamed
/// over it (the parent is created). Shared by every device-side JSON store
/// of the crate.
pub fn write_atomically(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(
        ".tmp-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let tmp = path.with_file_name(name);
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

fn key(b: &Binding) -> (ServiceId, &str, &str) {
    (b.service, b.account.as_str(), b.environment.as_str())
}

/// Whether a service environment carries a rendering.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Drift {
    /// Its binding's digest is the rendering's.
    InSync,
    /// Its binding's digest differs: the declaration (or the renderer)
    /// changed since it was applied.
    Drifted,
    /// It has no binding: never applied from this device.
    NotApplied,
}

/// The drift of `rendered` against `binding`.
pub fn drift(rendered: &RenderedEnvironment, binding: Option<&Binding>) -> Drift {
    match binding {
        None => Drift::NotApplied,
        Some(b) if b.digest == rendered.digest() => Drift::InSync,
        Some(_) => Drift::Drifted,
    }
}

/// What `apply` did for one (service, account).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "kebab-case")]
pub enum ApplyOutcome {
    /// The binding already carried the digest; the service was not called.
    Unchanged {
        /// The binding.
        binding: Binding,
    },
    /// `--dry-run`: the service would be written.
    WouldApply {
        /// The digest it would carry.
        digest: String,
        /// The current binding, if any.
        current: Option<Binding>,
    },
    /// The service was written and the binding recorded.
    Applied {
        /// The new binding.
        binding: Binding,
    },
}

/// Why apply failed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ApplyError {
    /// The service refused or cannot.
    #[error(transparent)]
    Service(#[from] ServiceError),
    /// The bindings could not be read or written.
    #[error(transparent)]
    Store(#[from] BindingStoreError),
}

/// Apply `rendered` to `account` on `service`: call its write path only when
/// the binding's digest differs, then record the binding (spec § Layers:
/// "apply changes nothing when the digest is unchanged").
pub async fn apply(
    service: &dyn CloudService,
    store: &BindingStore,
    account: &Account,
    rendered: &RenderedEnvironment,
    dry_run: bool,
    allow_unfit: bool,
    now_ms: i64,
) -> Result<ApplyOutcome, ApplyError> {
    let current = store.get(service.id(), &account.0, &rendered.environment)?;
    let digest = rendered.digest();
    if let Some(binding) = &current {
        if binding.digest == digest {
            return Ok(ApplyOutcome::Unchanged {
                binding: binding.clone(),
            });
        }
    }
    if dry_run {
        return Ok(ApplyOutcome::WouldApply { digest, current });
    }
    let mut binding = service.apply_environment(account, rendered, current.as_ref()).await?;
    // The binding records what was rendered, whatever the service echoes.
    binding.service = service.id();
    binding.account = account.0.clone();
    binding.environment = rendered.environment.clone();
    binding.digest = digest;
    binding.applied_at_ms = now_ms;
    binding.allow_unfit = allow_unfit;
    store.put(binding.clone())?;
    Ok(ApplyOutcome::Applied { binding })
}
