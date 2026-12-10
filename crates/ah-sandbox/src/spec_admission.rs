// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Backend admission of a resolved [`SandboxSpec`] on a Linux host
//! (`specs/Sandboxing/Sandbox-Spec.md` § "Backend admission").
//!
//! Before anything is launched, the backend the spec names decides whether it
//! can enforce every field the spec sets. A backend that cannot enforce a
//! field refuses the spec and names the field; it never ignores it. The
//! decision is the spec's capability matrix, encoded once here as
//! [`linux_host_cell`], for the three backends a Linux host runs:
//!
//! - `local`: the native namespace sandbox (sandbox-core). Its admitted cells
//!   were measured end to end from inside the sandbox
//!   (`crates/ah-sandbox/tests/spec_admission_linux.rs`; the path classes by
//!   `crates/ah-cli/tests/sandbox_path_classes.rs`, `mode` by
//!   `crates/ah-cli/tests/sandbox_isolation_linux.rs`); admission returns
//!   its lowering ([`LinuxLocalLowering`]), which every Linux `local` launch
//!   path consumes. Its `tmpfs_size`, nesting and `process` cells are
//!   [`Cell::UntilEnforced`]: a value other than the field's default is
//!   admitted only where its launch path ([`LinuxLocalLaunchPath`]) was
//!   measured to enforce it, and refused otherwise. Its `escape` cell is
//!   still admitted unenforced ([`Cell::AdmittedUnmeasured`]).
//! - `devcontainer` and `vm`: guests whose launchers no test has measured
//!   any matrix field in. Each such cell is [`Cell::Refused`]: the backend
//!   admits a spec only when every matrix field holds the value the kind's
//!   built-in profile resolves to on this host, and refuses one that sets a
//!   field to anything else.
//!
//! A backend's *defaults* are the spec its kind's built-in profile resolves
//! to on the launching host with nothing set; the caller resolves them
//! ([`LinuxHostAdmission::defaults`]), since this crate has no configuration.
//!
//! `confinement` is [`Cell::Gated`] on Linux `local`: admitted only with a
//! [`NativeRoutingWitness`] from the grant router for exactly the spec's
//! profile and version. Without one it is refused, on every backend.
//!
//! `disabled` runs on the host and enforces nothing; it admits every spec
//! (the catalog gives its overrides no effect on the host).

use std::fmt;
use std::path::PathBuf;

use ah_domain_types::sandbox::{
    ConfinementProfile, HostPath, MmapExecPolicy, NetworkPolicy, SandboxKind, SandboxSpec,
};

use crate::conformance::ThirdPartyProfile;
use crate::grant_router::NativeRoutingWitness;
use crate::linux_local::LinuxLocalLowering;

/// One row of the backend admission matrix.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MatrixRow {
    /// `filesystem` path classes: `rw_paths`, `overlay_paths`, `hidden_paths`.
    PathClasses,
    /// `filesystem.host_view` other than `full`.
    HostView,
    /// `filesystem.access` (`mode`): `static` or `dynamic`.
    Mode,
    /// `filesystem.tmpfs_size`: the private `/tmp`.
    TmpfsSize,
    /// `network: Allowlist`.
    NetworkAllowlist,
    /// `network: Brokered`.
    NetworkBrokered,
    /// `nesting`: `containers`, `vms`, `kvm`.
    Nesting,
    /// `process`: `debug` and `mmap_exec`.
    Process,
    /// `escape`.
    Escape,
    /// `limits`: `pids_max`, `memory_max`, `memory_high`, `cpu_max`.
    Limits,
    /// `limits.io_max`.
    IoMax,
    /// `confinement`.
    Confinement,
}

impl MatrixRow {
    /// Every row, in the spec's table order.
    pub const ALL: [Self; 12] = [
        Self::PathClasses,
        Self::HostView,
        Self::Mode,
        Self::TmpfsSize,
        Self::NetworkAllowlist,
        Self::NetworkBrokered,
        Self::Nesting,
        Self::Process,
        Self::Escape,
        Self::Limits,
        Self::IoMax,
        Self::Confinement,
    ];
}

/// The state of one cell of the matrix for one backend.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Cell {
    /// Enforcement was observed from inside the sandbox by an end-to-end
    /// test; the backend admits any value of the field.
    Admitted,
    /// Admitted only with a [`NativeRoutingWitness`] for the spec's profile.
    Gated,
    /// Linux `local`'s `escape`: no end-to-end test observes it inside the
    /// sandbox (no Linux `local` launcher reads it), yet both values are
    /// admitted. Refusing `denied` (`--no-escape`) waits on the REST
    /// `local-sandbox` substrate, whose specification
    /// (`specs/REST-Service/Direct-Sandbox-Launch.md`) has every job pass it;
    /// see SBP-M4 in `milestones/2026-09-29-Sandbox-Profiles.milestones.org`.
    AdmittedUnmeasured,
    /// Linux `local`'s `tmpfs_size`, nesting and `process`: the field's
    /// default is admitted, and so is each other value the launch path was
    /// measured to enforce; any other value is refused, naming the field and
    /// the value (`sandbox_field_not_enforced`), never ignored. What each
    /// launch path enforces is [`linux_local_unenforced`]'s table.
    UntilEnforced,
    /// The backend refuses a spec that sets the field to a value other than
    /// its default.
    Refused,
}

/// A backend a Linux host runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LinuxHostBackend {
    /// The native namespace sandbox.
    Local,
    /// A devcontainer on the host's container runtime.
    Devcontainer,
    /// A virtual machine.
    Vm,
}

impl LinuxHostBackend {
    /// The backend that hosts `kind` (`None` for `disabled`, which is not a
    /// sandbox).
    pub const fn for_kind(kind: SandboxKind) -> Option<Self> {
        match kind {
            SandboxKind::Disabled => None,
            SandboxKind::Local => Some(Self::Local),
            SandboxKind::Devcontainer => Some(Self::Devcontainer),
            SandboxKind::Vm => Some(Self::Vm),
        }
    }

    /// The spec's kind for this backend.
    pub const fn kind(self) -> SandboxKind {
        match self {
            Self::Local => SandboxKind::Local,
            Self::Devcontainer => SandboxKind::Devcontainer,
            Self::Vm => SandboxKind::Vm,
        }
    }
}

/// A Linux `local` launch path: a command that builds the native sandbox
/// from an admitted spec. The paths apply different fields of the spec, so
/// a [`Cell::UntilEnforced`] cell admits a value on one and refuses it on the
/// other.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LinuxLocalLaunchPath {
    /// `ah sandbox`, and the REST `local-sandbox` substrate, which runs it.
    Sandbox,
    /// `ah agent start`, and what launches through it (the direct launchers,
    /// `ah task create`).
    AgentStart,
}

/// The matrix's Linux-host cells (`specs/Sandboxing/Sandbox-Spec.md` §
/// "Backend admission"); changing a cell here must follow the spec's table,
/// and an [`Cell::Admitted`] cell must have an end-to-end test that observes
/// the enforcement. Linux `local`'s `mode` cell is observed by
/// `static_mode_filesystem_default_deny`
/// (`crates/ah-cli/tests/sandbox_isolation_linux.rs`: writes outside the
/// workspace denied under `static`, reaching the host under `dynamic`).
pub const fn linux_host_cell(backend: LinuxHostBackend, row: MatrixRow) -> Cell {
    match (backend, row) {
        (
            LinuxHostBackend::Local,
            MatrixRow::PathClasses
            | MatrixRow::HostView
            | MatrixRow::Mode
            | MatrixRow::NetworkAllowlist
            | MatrixRow::NetworkBrokered
            | MatrixRow::Limits,
        ) => Cell::Admitted,
        (LinuxHostBackend::Local, MatrixRow::Confinement) => Cell::Gated,
        // The values each launch path does not enforce are refused; see
        // [`linux_local_unenforced`].
        (
            LinuxHostBackend::Local,
            MatrixRow::TmpfsSize | MatrixRow::Nesting | MatrixRow::Process,
        ) => Cell::UntilEnforced,
        (LinuxHostBackend::Local, MatrixRow::Escape) => Cell::AdmittedUnmeasured,
        // io.max needs the `io` controller in the delegated cgroup and a
        // device to throttle; no Linux launch path enforces it.
        (LinuxHostBackend::Local, MatrixRow::IoMax) => Cell::Refused,
        // No end-to-end test has observed any matrix field inside a
        // devcontainer or a VM launched by Agent Harbor.
        (LinuxHostBackend::Devcontainer | LinuxHostBackend::Vm, _) => Cell::Refused,
    }
}

/// A spec a backend refused before anything was launched, naming the field
/// it cannot enforce.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    /// The backend that refused.
    pub backend: SandboxKind,
    /// The spec field, as its dotted JSON path (`network`,
    /// `filesystem.host_view`, `limits.io_max`, `backend`, …).
    pub field: String,
    /// Why, for the operator.
    pub reason: String,
}

impl Refusal {
    fn new(backend: SandboxKind, field: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            backend,
            field: field.into(),
            reason: reason.into(),
        }
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the {} backend cannot enforce `{}`: {}",
            self.backend, self.field, self.reason
        )
    }
}

impl std::error::Error for Refusal {}

/// A spec a backend admitted, with what its launch path consumes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Admitted {
    /// `disabled`: the launch runs on the host.
    Host,
    /// Linux `local`: the lowering onto the native sandbox.
    LinuxLocal(Box<LinuxLocalLowering>),
    /// A `devcontainer` or `vm` guest whose matrix fields all hold their
    /// defaults; its launcher reads the backend fields of the spec.
    Guest(SandboxKind),
}

/// The inputs of [`admit_on_linux_host`] that are not the spec.
#[derive(Debug, Default)]
pub struct LinuxHostAdmission<'w> {
    /// The Agent Harbor state the resolver appended to
    /// `filesystem.hidden_paths` (the request's `sensitive_data_paths`); the
    /// `local` lowering hands it to the sandbox's own always-hidden set
    /// rather than to the user's hidden paths.
    pub sensitive_paths: Vec<PathBuf>,
    /// The spec the kind's built-in profile resolves to on this host with
    /// nothing set: the default of every cell that admits only it (and of
    /// the defaults a [`Cell::UntilEnforced`] cell always admits). Its
    /// `tmpfs_size` is the default for the spec's own `limits.memory_max`,
    /// since `tmpfs-size` defaults relative to it. Required for every kind
    /// but `disabled`; without it, or with another kind's, the spec is
    /// refused naming `backend`.
    pub defaults: Option<SandboxSpec>,
    /// The Linux `local` launch path that will run the spec. `None` when the
    /// caller cannot say: a value either path leaves unenforced is then
    /// refused.
    pub launch_path: Option<LinuxLocalLaunchPath>,
    /// The grant router's witness for the spec's confinement profile, when
    /// the launch went through the gate.
    pub witness: Option<&'w NativeRoutingWitness>,
}

/// Admit `spec` on a Linux host: the backend it names decides, before
/// anything is started.
///
/// # Errors
///
/// [`Refusal`] naming the first field (in the matrix's order) the backend
/// cannot enforce.
pub fn admit_on_linux_host(
    spec: &SandboxSpec,
    admission: &LinuxHostAdmission<'_>,
) -> Result<Admitted, Refusal> {
    let Some(backend) = LinuxHostBackend::for_kind(spec.backend.kind()) else {
        return Ok(Admitted::Host);
    };
    let defaults = admission
        .defaults
        .as_ref()
        .filter(|defaults| defaults.backend.kind() == backend.kind())
        .ok_or_else(|| {
            Refusal::new(
                backend.kind(),
                "backend",
                "the launch named no defaults for this kind's matrix fields",
            )
        })?;
    for row in MatrixRow::ALL {
        check_row(spec, backend, row, defaults, admission)?;
    }
    Ok(match backend {
        LinuxHostBackend::Local => Admitted::LinuxLocal(Box::new(LinuxLocalLowering::lower(
            spec,
            &admission.sensitive_paths,
        ))),
        LinuxHostBackend::Devcontainer | LinuxHostBackend::Vm => Admitted::Guest(backend.kind()),
    })
}

/// Check one row: whether the spec sets the row's field, and if so whether
/// the backend's cell admits it.
fn check_row(
    spec: &SandboxSpec,
    backend: LinuxHostBackend,
    row: MatrixRow,
    defaults: &SandboxSpec,
    admission: &LinuxHostAdmission<'_>,
) -> Result<(), Refusal> {
    let kind = backend.kind();
    let cell = linux_host_cell(backend, row);
    if cell == Cell::UntilEnforced {
        return match linux_local_unenforced(spec, row, defaults, admission.launch_path) {
            Some(unenforced) => Err(Refusal::new(kind, unenforced.field, unenforced.reason())),
            None => Ok(()),
        };
    }
    let Some(field) = non_default_field(spec, row, defaults) else {
        return Ok(());
    };
    match cell {
        Cell::Admitted | Cell::AdmittedUnmeasured | Cell::UntilEnforced => Ok(()),
        Cell::Gated => match (&spec.confinement, admission.witness) {
            (Some(ConfinementProfile::ThirdPartyNativeMinimal { version }), Some(witness))
                if witness.profile() == ThirdPartyProfile::MinimalV1
                    && witness.profile_version() == version.as_str() =>
            {
                Ok(())
            }
            (_, Some(_)) => Err(Refusal::new(
                kind,
                field,
                "the grant router's witness is for another confinement profile or version",
            )),
            (_, None) => Err(Refusal::new(
                kind,
                field,
                "a confinement profile runs only with the grant router's witness for it, and \
                 this launch did not go through the router",
            )),
        },
        Cell::Refused => Err(Refusal::new(kind, field, refused_reason(backend, row))),
    }
}

fn refused_reason(backend: LinuxHostBackend, row: MatrixRow) -> &'static str {
    match (backend, row) {
        (LinuxHostBackend::Local, MatrixRow::IoMax) => {
            "io.max throttling is not enforced by the Linux local sandbox"
        }
        (_, MatrixRow::Confinement) => {
            "a confinement profile runs only in the Linux local sandbox, through the grant router"
        }
        _ => {
            "no end-to-end test has observed this field enforced inside this backend, so it \
              admits only the kind's default value"
        }
    }
}

/// A value of a [`Cell::UntilEnforced`] field that a Linux `local` launch
/// path does not enforce.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Unenforced {
    /// The spec field, as its dotted JSON path.
    field: &'static str,
    /// The value the spec sets, as the spec's JSON form spells it.
    value: String,
    /// The field's default, spelled the same way.
    default: String,
    /// What the launch path does instead, for the operator.
    why: &'static str,
}

impl Unenforced {
    fn new(field: &'static str, value: String, default: String, why: &'static str) -> Self {
        Self {
            field,
            value,
            default,
            why,
        }
    }

    fn reason(&self) -> String {
        format!(
            "{} = {} is not enforced on this backend yet ({}), so it is refused rather than \
             ignored; only the default, {}, is admitted",
            self.field, self.value, self.why, self.default
        )
    }
}

/// The first field of `row` that `spec` sets to a value other than its
/// default which the Linux `local` launch path `path` does not enforce
/// (`None`: neither path's enforcement may be assumed, so a value either
/// leaves unenforced). Measured through the real `ah` binary from inside
/// the sandbox against an unconfined control
/// (SBP-M4, `milestones/2026-09-29-Sandbox-Profiles.milestones.org`):
///
/// | Field                  | Not enforced by `ah sandbox` | Not enforced by `ah agent start` |
/// | ---------------------- | ---------------------------- | -------------------------------- |
/// | `filesystem.tmpfs_size`| (enforced)                   | every value                      |
/// | `nesting.containers`   | `false`                      | every value                      |
/// | `nesting.vms`          | every value                  | every value                      |
/// | `nesting.kvm`          | `false`                      | `false`                          |
/// | `process.debug`        | `false`                      | `false`                          |
/// | `process.mmap_exec`    | a policy other than `allow`, any allowlist | the same           |
///
/// A default that is itself in the table (`kvm = false`, `vms = true`,
/// `containers = true` under `ah agent start`, `ah agent start`'s default
/// `tmpfs_size`) cannot be refused: it is what a spec that sets nothing
/// holds.
fn linux_local_unenforced(
    spec: &SandboxSpec,
    row: MatrixRow,
    defaults: &SandboxSpec,
    path: Option<LinuxLocalLaunchPath>,
) -> Option<Unenforced> {
    let agent_start = path != Some(LinuxLocalLaunchPath::Sandbox);
    match row {
        MatrixRow::TmpfsSize => {
            let (size, default) = (spec.filesystem.tmpfs_size, defaults.filesystem.tmpfs_size);
            (size != default && agent_start).then(|| {
                Unenforced::new(
                    "filesystem.tmpfs_size",
                    size.bytes().to_string(),
                    default.bytes().to_string(),
                    "ah agent start mounts its private /tmp at a fixed size",
                )
            })
        }
        MatrixRow::Nesting => {
            let (nesting, default) = (&spec.nesting, &defaults.nesting);
            if nesting.containers != default.containers && (!nesting.containers || agent_start) {
                Some(Unenforced::new(
                    "nesting.containers",
                    nesting.containers.to_string(),
                    default.containers.to_string(),
                    if nesting.containers {
                        "ah agent start hides /dev/fuse whatever it says"
                    } else {
                        "the sandbox still creates nested user namespaces"
                    },
                ))
            } else if nesting.vms != default.vms {
                Some(Unenforced::new(
                    "nesting.vms",
                    nesting.vms.to_string(),
                    default.vms.to_string(),
                    "no Linux local launcher reads it",
                ))
            } else if nesting.kvm != default.kvm && !nesting.kvm {
                Some(Unenforced::new(
                    "nesting.kvm",
                    nesting.kvm.to_string(),
                    default.kvm.to_string(),
                    "the host's /dev/kvm stays reachable",
                ))
            } else {
                None
            }
        }
        MatrixRow::Process => {
            let (process, default) = (&spec.process, &defaults.process);
            let (policy, default_policy) = (process.mmap_exec.policy, default.mmap_exec.policy);
            if process.debug != default.debug && !process.debug {
                Some(Unenforced::new(
                    "process.debug",
                    process.debug.to_string(),
                    default.debug.to_string(),
                    "no seccomp filter denies ptrace in the Linux local launch paths",
                ))
            } else if policy != default_policy && policy != MmapExecPolicy::Allow {
                Some(Unenforced::new(
                    "process.mmap_exec.policy",
                    policy.as_str().to_string(),
                    default_policy.as_str().to_string(),
                    "no Linux local launcher reads it",
                ))
            } else if process.mmap_exec.allowlist != default.mmap_exec.allowlist {
                let paths = |list: &[HostPath]| {
                    format!(
                        "[{}]",
                        list.iter().map(HostPath::as_str).collect::<Vec<_>>().join(", ")
                    )
                };
                Some(Unenforced::new(
                    "process.mmap_exec.allowlist",
                    paths(&process.mmap_exec.allowlist),
                    paths(&default.mmap_exec.allowlist),
                    "no Linux local launcher reads it",
                ))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// The spec field `row` covers, when the spec sets it to a value other than
/// the backend's default (`defaults`). Linux `local`'s defaults have
/// `host_view = full`, no allowlist, no broker, no io.max and no
/// confinement, so those rows name their field only when the spec restricts
/// it; its path classes, `mode` and limits are admitted whatever their value,
/// and its [`Cell::UntilEnforced`] rows are decided by
/// [`linux_local_unenforced`] instead.
fn non_default_field(
    spec: &SandboxSpec,
    row: MatrixRow,
    defaults: &SandboxSpec,
) -> Option<&'static str> {
    let fs = &spec.filesystem;
    match row {
        MatrixRow::PathClasses => {
            if fs.rw_paths != defaults.filesystem.rw_paths {
                Some("filesystem.rw_paths")
            } else if fs.overlay_paths != defaults.filesystem.overlay_paths {
                Some("filesystem.overlay_paths")
            } else if fs.hidden_paths != defaults.filesystem.hidden_paths {
                Some("filesystem.hidden_paths")
            } else {
                None
            }
        }
        MatrixRow::HostView => {
            (fs.host_view != defaults.filesystem.host_view).then_some("filesystem.host_view")
        }
        MatrixRow::Mode => (fs.access != defaults.filesystem.access).then_some("filesystem.access"),
        MatrixRow::TmpfsSize => {
            (fs.tmpfs_size != defaults.filesystem.tmpfs_size).then_some("filesystem.tmpfs_size")
        }
        MatrixRow::Nesting => {
            let (nesting, default) = (&spec.nesting, &defaults.nesting);
            if nesting.containers != default.containers {
                Some("nesting.containers")
            } else if nesting.vms != default.vms {
                Some("nesting.vms")
            } else if nesting.kvm != default.kvm {
                Some("nesting.kvm")
            } else {
                None
            }
        }
        MatrixRow::Process => {
            let (process, default) = (&spec.process, &defaults.process);
            if process.debug != default.debug {
                Some("process.debug")
            } else if process.mmap_exec.policy != default.mmap_exec.policy {
                Some("process.mmap_exec.policy")
            } else if process.mmap_exec.allowlist != default.mmap_exec.allowlist {
                Some("process.mmap_exec.allowlist")
            } else {
                None
            }
        }
        MatrixRow::Escape => (spec.escape != defaults.escape).then_some("escape"),
        MatrixRow::NetworkAllowlist => (matches!(spec.network, NetworkPolicy::Allowlist(_))
            && defaults.network != spec.network)
            .then_some("network"),
        MatrixRow::NetworkBrokered => (spec.network == NetworkPolicy::Brokered
            && defaults.network != spec.network)
            .then_some("network"),
        MatrixRow::Limits => {
            let (limits, default) = (&spec.limits, &defaults.limits);
            if limits.pids_max() != default.pids_max() {
                Some("limits.pids_max")
            } else if limits.memory_max() != default.memory_max() {
                Some("limits.memory_max")
            } else if limits.memory_high() != default.memory_high() {
                Some("limits.memory_high")
            } else if limits.cpu_max() != default.cpu_max() {
                Some("limits.cpu_max")
            } else {
                None
            }
        }
        MatrixRow::IoMax => {
            (spec.limits.io_max() != defaults.limits.io_max()).then_some("limits.io_max")
        }
        MatrixRow::Confinement => (spec.confinement.is_some()
            && spec.confinement != defaults.confinement)
            .then_some("confinement"),
    }
}

#[cfg(test)]
#[path = "spec_admission_tests.rs"]
mod tests;
