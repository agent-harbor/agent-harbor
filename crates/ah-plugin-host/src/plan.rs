// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The immutable, digest-pinned [`HostPlan`].
//!
//! A plan is produced by the owner's management plane (the Extensions/plugin
//! manager for the daemon, the session launch plan for an Active Proxy) and
//! consumed by exactly one [`PluginHost`](crate::PluginHost). Building it
//! validates everything that can be validated without running plugin code:
//!
//! * identities are well formed and every `(plugin, isolation scope)` is unique;
//!   one plugin id never maps to two different packages/executables;
//! * the executable is a package-relative path that cannot escape the package
//!   root, lexically **or** through symlinks/junctions (checked on the
//!   canonical path);
//! * the executable's BLAKE3 digest equals the pinned digest (and the host
//!   re-verifies it before **every** spawn, so drift after planning is caught);
//! * the plugin's protocol range intersects the runtime adapter's;
//! * the manifest's limit requests only tighten the trusted policy and the
//!   resulting resource policy is satisfiable.
//!
//! Any failure rejects the whole plan before a single child is started. The
//! built plan has no setters; [`HostPlan::digest`] pins its exact content.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use serde::Serialize;

use crate::identity::{
    ChildKey, Digest, IsolationScope, OwnerInstance, PackageIdentity, PluginId, ProtocolRange,
};
use crate::policy::{Knob, PluginHostPolicy, PluginHostPolicyConfig, PolicyError, RestartPolicy};

/// One requested child: the input to [`HostPlanBuilder::child`].
///
/// `env` is the only channel through which an owner may hand a child
/// configuration or credentials; its values are redacted from `Debug` output
/// (keys are shown). Arguments come from the verified package and must not
/// carry secrets.
#[derive(Clone)]
pub struct ChildSpec {
    /// The plugin to run.
    pub plugin: PluginId,
    /// The isolation scope this child serves.
    pub scope: IsolationScope,
    /// The verified package the executable belongs to.
    pub package: PackageIdentity,
    /// The installed package root directory.
    pub package_root: PathBuf,
    /// The executable, relative to `package_root`.
    pub executable: PathBuf,
    /// The pinned BLAKE3 digest of the executable.
    pub executable_digest: Digest,
    /// Arguments (frozen from the verified package).
    pub args: Vec<String>,
    /// The complete child environment. Nothing is inherited from the owner.
    pub env: BTreeMap<String, String>,
    /// Protocol versions the plugin declares.
    pub protocol: ProtocolRange,
    /// Capabilities granted to this child (the installer's effective grant).
    pub capabilities: BTreeSet<String>,
    /// Limit requests from the plugin manifest (may only tighten).
    pub limit_requests: PluginHostPolicyConfig,
}

impl fmt::Debug for ChildSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChildSpec")
            .field("plugin", &self.plugin)
            .field("scope", &self.scope)
            .field("package", &self.package)
            .field("package_root", &self.package_root)
            .field("executable", &self.executable)
            .field("executable_digest", &self.executable_digest)
            .field("args", &self.args)
            .field("env_keys", &self.env.keys().collect::<Vec<_>>())
            .field("protocol", &self.protocol)
            .field("capabilities", &self.capabilities)
            .field("limit_requests", &self.limit_requests)
            .finish()
    }
}

/// Why a plan was rejected. Every variant is detected before any child starts.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PlanError {
    /// Two children share a `(plugin, isolation scope)`.
    #[error("duplicate child identity {0}")]
    DuplicateChild(ChildKey),
    /// One plugin id names two different packages or executables.
    #[error("plugin {plugin} is planned from conflicting packages or executables")]
    ConflictingPlugin {
        /// The plugin id.
        plugin: PluginId,
    },
    /// The executable path escapes (or could escape) the package root.
    #[error("{key}: executable path escapes the package root ({reason})")]
    PathEscape {
        /// The offending child.
        key: ChildKey,
        /// Which rule was violated.
        reason: &'static str,
    },
    /// The package root or executable cannot be resolved or read.
    #[error("{key}: executable unavailable ({kind:?})")]
    ExecutableUnavailable {
        /// The offending child.
        key: ChildKey,
        /// The I/O error kind.
        kind: std::io::ErrorKind,
    },
    /// The verified executable changed (in place, or its path was replaced)
    /// between verification and execution; nothing was executed.
    #[error("{key}: executable changed after it was verified")]
    ExecutableChanged {
        /// The offending child.
        key: ChildKey,
    },
    /// The executable's digest does not match the pinned digest.
    #[error("{key}: executable digest drift (pinned {expected}, found {actual})")]
    DigestDrift {
        /// The offending child.
        key: ChildKey,
        /// The pinned digest.
        expected: Digest,
        /// The digest of the file on disk.
        actual: Digest,
    },
    /// The plugin's protocol range does not intersect the runtime's.
    #[error("{key}: protocol {requested} is not supported by the runtime {supported}")]
    UnsupportedProtocol {
        /// The offending child.
        key: ChildKey,
        /// The plugin's range.
        requested: ProtocolRange,
        /// The runtime's range.
        supported: ProtocolRange,
    },
    /// A manifest's limit requests widen, exceed or break the trusted policy.
    #[error("{key}: {error}")]
    Policy {
        /// The child whose request failed.
        key: ChildKey,
        /// The policy error.
        error: PolicyError,
    },
    /// An argument, environment entry or capability is malformed.
    #[error("{key}: invalid launch input ({reason})")]
    InvalidLaunchInput {
        /// The offending child.
        key: ChildKey,
        /// Which rule was violated.
        reason: &'static str,
    },
}

/// One validated, immutable child entry of a [`HostPlan`].
#[derive(Clone, PartialEq, Eq)]
pub struct ChildPlan {
    key: ChildKey,
    owner: OwnerInstance,
    package: PackageIdentity,
    package_root: PathBuf,
    executable: PathBuf,
    executable_relative: PathBuf,
    executable_digest: Digest,
    args: Vec<String>,
    env: BTreeMap<String, String>,
    protocol: ProtocolRange,
    capabilities: BTreeSet<String>,
    policy: PluginHostPolicy,
    revision: Digest,
}

impl fmt::Debug for ChildPlan {
    // Environment values may carry owner-constructed configuration; keep them
    // out of Debug output so a logged plan never leaks one.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChildPlan")
            .field("key", &self.key)
            .field("owner", &self.owner)
            .field("package", &self.package)
            .field("executable", &self.executable_relative)
            .field("executable_digest", &self.executable_digest)
            .field("protocol", &self.protocol)
            .field("capabilities", &self.capabilities)
            .field("env_keys", &self.env.keys().collect::<Vec<_>>())
            .field("policy", &self.policy)
            .field("revision", &self.revision)
            .finish()
    }
}

impl ChildPlan {
    /// The `(plugin, isolation scope)` key.
    pub fn key(&self) -> &ChildKey {
        &self.key
    }
    /// The owner this child belongs to.
    pub fn owner(&self) -> &OwnerInstance {
        &self.owner
    }
    /// The verified package.
    pub fn package(&self) -> &PackageIdentity {
        &self.package
    }
    /// The canonical package root (also the child's working directory).
    pub fn package_root(&self) -> &Path {
        &self.package_root
    }
    /// The canonical absolute executable path.
    pub fn executable(&self) -> &Path {
        &self.executable
    }
    /// The executable path relative to the package root, as planned.
    pub fn executable_relative(&self) -> &Path {
        &self.executable_relative
    }
    /// The pinned executable digest.
    pub fn executable_digest(&self) -> Digest {
        self.executable_digest
    }
    /// Frozen arguments.
    pub fn args(&self) -> &[String] {
        &self.args
    }
    /// The complete constructed environment.
    pub fn env(&self) -> &BTreeMap<String, String> {
        &self.env
    }
    /// The effective protocol range (plugin ∩ runtime).
    pub fn protocol(&self) -> ProtocolRange {
        self.protocol
    }
    /// Granted capabilities.
    pub fn capabilities(&self) -> &BTreeSet<String> {
        &self.capabilities
    }
    /// The effective (trusted ∩ requested) policy.
    pub fn policy(&self) -> &PluginHostPolicy {
        &self.policy
    }
    /// The effective restart/circuit policy.
    pub fn restart_policy(&self) -> RestartPolicy {
        self.policy.restart_policy()
    }
    /// Digest of this child's complete planned launch + policy: the
    /// restart-policy revision reported in health generations.
    pub fn revision(&self) -> Digest {
        self.revision
    }

    /// Re-hash the executable by path and compare with the pinned digest.
    ///
    /// This is an advisory check for owners (for example before reporting a
    /// package as healthy): the file can change right after it returns. The
    /// host never spawns on the strength of it — every spawn re-verifies the
    /// exact bytes it executes (see the `process` module documentation).
    pub fn verify_executable(&self) -> Result<(), PlanError> {
        let actual = Digest::of_file(&self.executable).map_err(|error| self.unavailable(&error))?;
        self.check_digest(actual)
    }

    /// The typed error for an executable that cannot be opened or read.
    pub(crate) fn unavailable(&self, error: &std::io::Error) -> PlanError {
        PlanError::ExecutableUnavailable {
            key: self.key.clone(),
            kind: error.kind(),
        }
    }

    /// The executable changed after it was verified.
    #[cfg_attr(windows, allow(dead_code))]
    pub(crate) fn changed(&self) -> PlanError {
        PlanError::ExecutableChanged {
            key: self.key.clone(),
        }
    }

    /// Compare a computed digest with the pin.
    pub(crate) fn check_digest(&self, actual: Digest) -> Result<(), PlanError> {
        if actual != self.executable_digest {
            return Err(PlanError::DigestDrift {
                key: self.key.clone(),
                expected: self.executable_digest,
                actual,
            });
        }
        Ok(())
    }
}

#[derive(PartialEq, Eq)]
struct PlanInner {
    owner: OwnerInstance,
    runtime_protocols: ProtocolRange,
    policy: PluginHostPolicy,
    children: BTreeMap<ChildKey, Arc<ChildPlan>>,
    digest: Digest,
}

/// An immutable, validated, digest-pinned plan for one owner's children.
/// Cheap to clone; there are no mutators.
#[derive(Clone, PartialEq, Eq)]
pub struct HostPlan {
    inner: Arc<PlanInner>,
}

impl fmt::Debug for HostPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostPlan")
            .field("owner", &self.inner.owner)
            .field("digest", &self.inner.digest)
            .field(
                "children",
                &self.inner.children.values().collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl HostPlan {
    /// Start building a plan for `owner` under the trusted `policy`.
    pub fn builder(owner: OwnerInstance, policy: PluginHostPolicy) -> HostPlanBuilder {
        HostPlanBuilder {
            owner,
            policy,
            children: Vec::new(),
        }
    }
    /// The owning instance.
    pub fn owner(&self) -> &OwnerInstance {
        &self.inner.owner
    }
    /// The runtime protocol range the plan was validated against.
    pub fn runtime_protocols(&self) -> ProtocolRange {
        self.inner.runtime_protocols
    }
    /// The trusted policy the plan was built under.
    pub fn trusted_policy(&self) -> &PluginHostPolicy {
        &self.inner.policy
    }
    /// The planned children, ordered by key.
    pub fn children(&self) -> impl Iterator<Item = &ChildPlan> {
        self.inner.children.values().map(AsRef::as_ref)
    }
    /// One planned child.
    pub fn child(&self, key: &ChildKey) -> Option<&ChildPlan> {
        self.inner.children.get(key).map(AsRef::as_ref)
    }
    pub(crate) fn child_arcs(&self) -> impl Iterator<Item = &Arc<ChildPlan>> {
        self.inner.children.values()
    }
    /// The BLAKE3 digest of the complete plan content.
    pub fn digest(&self) -> Digest {
        self.inner.digest
    }
}

/// Builder for a [`HostPlan`]; all validation happens in [`Self::build`].
/// Its `Debug` output shows each [`ChildSpec`] with environment values
/// redacted.
#[derive(Debug)]
pub struct HostPlanBuilder {
    owner: OwnerInstance,
    policy: PluginHostPolicy,
    children: Vec<ChildSpec>,
}

impl HostPlanBuilder {
    /// Add a child.
    pub fn child(mut self, spec: ChildSpec) -> Self {
        self.children.push(spec);
        self
    }

    /// Validate every child against `runtime_protocols` (the adapter's
    /// [`supported_protocols`](crate::RuntimeAdapter::supported_protocols)) and
    /// freeze the plan. Fails on the first violation; nothing is started.
    ///
    /// Building canonicalizes paths and hashes every executable: blocking
    /// file I/O, so async owners should call it from a blocking context
    /// (`tokio::task::spawn_blocking`).
    pub fn build(self, runtime_protocols: ProtocolRange) -> Result<HostPlan, PlanError> {
        let mut children = BTreeMap::new();
        // plugin id -> (package, executable digest, relative executable)
        let mut identities: BTreeMap<PluginId, (PackageIdentity, Digest, PathBuf)> =
            BTreeMap::new();
        for spec in self.children {
            let key = ChildKey::new(spec.plugin.clone(), spec.scope.clone());
            if children.contains_key(&key) {
                return Err(PlanError::DuplicateChild(key));
            }
            let identity = (
                spec.package.clone(),
                spec.executable_digest,
                spec.executable.clone(),
            );
            match identities.get(&spec.plugin) {
                Some(existing) if *existing != identity => {
                    return Err(PlanError::ConflictingPlugin {
                        plugin: spec.plugin.clone(),
                    });
                }
                Some(_) => {}
                None => {
                    identities.insert(spec.plugin.clone(), identity);
                }
            }
            let child = validate_child(&self.owner, &self.policy, runtime_protocols, key, spec)?;
            children.insert(child.key.clone(), Arc::new(child));
        }
        let digest = plan_digest(&self.owner, runtime_protocols, &self.policy, &children);
        Ok(HostPlan {
            inner: Arc::new(PlanInner {
                owner: self.owner,
                runtime_protocols,
                policy: self.policy,
                children,
                digest,
            }),
        })
    }
}

/// Lexical containment: a relative path of only normal components.
pub(crate) fn check_relative(path: &Path) -> Result<(), &'static str> {
    if path.as_os_str().is_empty() {
        return Err("empty path");
    }
    if path.is_absolute() || path.has_root() {
        return Err("absolute or rooted path");
    }
    for component in path.components() {
        match component {
            Component::Normal(_) => {}
            Component::ParentDir => return Err("parent-directory component"),
            Component::CurDir => return Err("current-directory component"),
            Component::Prefix(_) | Component::RootDir => return Err("drive or root prefix"),
        }
    }
    Ok(())
}

fn validate_child(
    owner: &OwnerInstance,
    trusted: &PluginHostPolicy,
    runtime: ProtocolRange,
    key: ChildKey,
    spec: ChildSpec,
) -> Result<ChildPlan, PlanError> {
    check_relative(&spec.executable).map_err(|reason| PlanError::PathEscape {
        key: key.clone(),
        reason,
    })?;
    let unavailable = |error: std::io::Error| PlanError::ExecutableUnavailable {
        key: key.clone(),
        kind: error.kind(),
    };
    let root = spec.package_root.canonicalize().map_err(unavailable)?;
    let executable = root.join(&spec.executable).canonicalize().map_err(unavailable)?;
    // Canonicalization resolves symlinks/junctions; a link inside the package
    // that points outside it is an escape even though the path is lexically
    // contained.
    if !executable.starts_with(&root) {
        return Err(PlanError::PathEscape {
            key,
            reason: "resolves outside the package root",
        });
    }
    if !executable.is_file() {
        return Err(PlanError::ExecutableUnavailable {
            key,
            kind: std::io::ErrorKind::InvalidInput,
        });
    }
    let actual = Digest::of_file(&executable).map_err(unavailable)?;
    if actual != spec.executable_digest {
        return Err(PlanError::DigestDrift {
            key,
            expected: spec.executable_digest,
            actual,
        });
    }
    let Some(protocol) = spec.protocol.intersect(&runtime) else {
        return Err(PlanError::UnsupportedProtocol {
            key,
            requested: spec.protocol,
            supported: runtime,
        });
    };
    let invalid = |reason| PlanError::InvalidLaunchInput {
        key: key.clone(),
        reason,
    };
    if spec.args.iter().any(|arg| arg.contains('\0')) {
        return Err(invalid("argument contains NUL"));
    }
    for (name, value) in &spec.env {
        if name.is_empty() || name.contains('=') || name.contains('\0') || value.contains('\0') {
            return Err(invalid("environment entry is empty, contains '=' or NUL"));
        }
    }
    if spec
        .capabilities
        .iter()
        .any(|cap| cap.is_empty() || cap.len() > 256 || cap.chars().any(char::is_control))
    {
        return Err(invalid(
            "capability is empty, oversized or contains control characters",
        ));
    }
    let policy = trusted.tighten(&spec.limit_requests).map_err(|error| PlanError::Policy {
        key: key.clone(),
        error,
    })?;
    let mut child = ChildPlan {
        key,
        owner: owner.clone(),
        package: spec.package,
        package_root: root,
        executable,
        executable_relative: spec.executable,
        executable_digest: spec.executable_digest,
        args: spec.args,
        env: spec.env,
        protocol,
        capabilities: spec.capabilities,
        policy,
        revision: Digest::of_bytes(&[]),
    };
    child.revision = Digest::of_bytes(&canonical_json(&ChildRecord::of(&child)));
    Ok(child)
}

/// The canonical, ordered record a digest is computed over.
#[derive(Serialize)]
struct ChildRecord<'a> {
    key: &'a ChildKey,
    owner: &'a OwnerInstance,
    package: &'a PackageIdentity,
    package_root: String,
    executable: String,
    executable_digest: Digest,
    args: &'a [String],
    env: &'a BTreeMap<String, String>,
    protocol: ProtocolRange,
    capabilities: &'a BTreeSet<String>,
    policy: BTreeMap<&'static str, u64>,
}

impl<'a> ChildRecord<'a> {
    fn of(child: &'a ChildPlan) -> Self {
        Self {
            key: &child.key,
            owner: &child.owner,
            package: &child.package,
            package_root: child.package_root.to_string_lossy().into_owned(),
            executable: child.executable.to_string_lossy().into_owned(),
            executable_digest: child.executable_digest,
            args: &child.args,
            env: &child.env,
            protocol: child.protocol,
            capabilities: &child.capabilities,
            policy: policy_record(&child.policy),
        }
    }
}

fn policy_record(policy: &PluginHostPolicy) -> BTreeMap<&'static str, u64> {
    Knob::ALL.iter().map(|knob| (knob.key(), policy.get(*knob))).collect()
}

fn canonical_json(value: &impl Serialize) -> Vec<u8> {
    // Serialization of these plain records cannot fail (string keys, no
    // non-finite floats); an empty fallback would still be a stable digest.
    serde_json::to_vec(value).unwrap_or_default()
}

fn plan_digest(
    owner: &OwnerInstance,
    runtime: ProtocolRange,
    policy: &PluginHostPolicy,
    children: &BTreeMap<ChildKey, Arc<ChildPlan>>,
) -> Digest {
    #[derive(Serialize)]
    struct PlanRecord<'a> {
        owner: &'a OwnerInstance,
        runtime: ProtocolRange,
        policy: BTreeMap<&'static str, u64>,
        children: Vec<ChildRecord<'a>>,
    }
    let record = PlanRecord {
        owner,
        runtime,
        policy: policy_record(policy),
        children: children.values().map(|child| ChildRecord::of(child)).collect(),
    };
    Digest::of_bytes(&canonical_json(&record))
}
