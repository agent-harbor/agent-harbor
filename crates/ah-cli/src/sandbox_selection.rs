// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The sandbox selection and override flags every launching command shares,
//! and their reduction to one [`SandboxSpec`] through
//! [`ah_config_types::sandbox_profiles::resolve_sandbox_spec`].
//!
//! `specs/CLI/sandbox.md` § "Sandbox Profile Selection" defines the flags;
//! `specs/Sandboxing/Sandbox-Spec.md` § "Reduction at the edge" the reduction
//! and § "Crossing process boundaries" the hand-over of an already-resolved
//! spec to a child process (`--resolved-sandbox-spec`).
//!
//! Every launching command (`ah sandbox`, `ah agent start`, the direct
//! launchers, `ah task`, `ah ssh` / `ah winrm`) flattens the same two clap
//! groups, [`SandboxSelectionArgs`] and [`SandboxOverrideArgs`], and calls
//! [`resolve_invocation`]. That is what makes the same inputs produce the same
//! spec on every command (SBP-AREQ4): there is one parser, one environment
//! mapping, one default and one resolver.
//!
//! Before a launch, [`admit_sandbox`] has the spec's backend admit it
//! (`Sandbox-Spec.md` § Backend admission): on a Linux host through
//! `ah_sandbox::spec_admission`, whose Linux `local` lowering
//! (`ah_sandbox::linux_local`) the Linux launch paths apply. What remains here
//! is the translation of an admitted spec into the `[sandbox]` settings those
//! launch paths read; macOS and Windows admission is SBP-M5/M6, and until
//! then their launch paths refuse, naming the field, every spec value they do
//! not enforce.

use std::path::{Path, PathBuf};

use ah_config_types::policy_floor::SessionPolicy;
use ah_config_types::sandbox::{
    PathListLauncher, SandboxConfig, SandboxLimits, SandboxMode, path_lists_refusal,
};
use ah_config_types::sandbox_defaults::SandboxHostCapacity;
use ah_config_types::sandbox_profiles::{
    CatalogWarning, EffectiveConfig, FlagOverride, FlagValue, ResolutionErrorKind,
    SandboxProfileCatalog, SandboxRequest, SandboxResolutionError, SandboxResolutionErrors,
    resolve_sandbox_spec,
};
use ah_domain_types::sandbox::{
    EscapePolicy, FsAccessMode, NetworkPolicy, SandboxKind, SandboxSpec,
};
use serde_json::Value;

/// The Linux `local` launch path a spec is admitted for
/// ([`admit_sandbox`]): `ah sandbox` and `ah agent start` apply different
/// fields of a spec.
pub use ah_sandbox::spec_admission::LinuxLocalLaunchPath;

use crate::sandbox::{MmapExecPolicyArg, SandboxModeArg};

/// The built-in profile `--no-sandbox` selects.
pub const DISABLED_PROFILE: &str = "disabled";

/// The profile a command runs under when nothing selects one, and the
/// remote-session commands' exception to it.
pub use ah_config_types::sandbox_profiles::{DEFAULT_PROFILE, REMOTE_SESSION_DEFAULT_PROFILE};

/// The environment variable that selects a profile, after the flags
/// (`Sandbox-Spec.md` § Reduction at the edge, step 1).
pub const PROFILE_ENV: &str = "AH_SANDBOX_PROFILE";

/// Set once a deprecation warning was printed, so the children a launch
/// re-executes (the recorder's `--no-record` child, a detached run) do not
/// print it again: the alias warns once per invocation.
const DEPRECATION_WARNED_ENV: &str = "AH_SANDBOX_DEPRECATION_WARNED";

/// The documented `AH_SANDBOX_*` override variables and the profile field each
/// sets (`specs/CLI/sandbox.md` § Environment Variables). Lower precedence
/// than the flags.
const ENV_OVERRIDES: &[(&str, &str, EnvValue)] = &[
    ("AH_SANDBOX_MODE", "mode", EnvValue::Text),
    ("AH_SANDBOX_DEBUG", "debug", EnvValue::Bool),
    ("AH_SANDBOX_ALLOW_NETWORK", "allow-network", EnvValue::Bool),
    ("AH_SANDBOX_CONTAINERS", "containers", EnvValue::Bool),
    ("AH_SANDBOX_VM", "vm", EnvValue::Bool),
    ("AH_SANDBOX_ALLOW_KVM", "allow-kvm", EnvValue::Bool),
    ("AH_SANDBOX_TMPFS_SIZE", "tmpfs-size", EnvValue::Text),
    (
        "AH_SANDBOX_LIMITS_PIDS_MAX",
        "limits.pids-max",
        EnvValue::Text,
    ),
    (
        "AH_SANDBOX_LIMITS_MEMORY_MAX",
        "limits.memory-max",
        EnvValue::Text,
    ),
    (
        "AH_SANDBOX_LIMITS_MEMORY_HIGH",
        "limits.memory-high",
        EnvValue::Text,
    ),
    (
        "AH_SANDBOX_LIMITS_CPU_MAX",
        "limits.cpu-max",
        EnvValue::Text,
    ),
];

#[derive(Clone, Copy)]
enum EnvValue {
    Bool,
    Text,
}

/// The selection flags (`specs/CLI/sandbox.md` § Sandbox Profile Selection).
///
/// `--sandbox` takes its value with `=` (`--sandbox=public-intake`), so a bare
/// `--sandbox` before a prompt or a positional argument never swallows it.
/// `ah task` and `ah ssh`, whose `--sandbox` always took a value, also accept
/// it as a separate word (they `mut_arg` it).
#[derive(clap::Args, Clone, Debug, Default, PartialEq, Eq)]
pub struct SandboxSelectionArgs {
    /// Select a sandbox profile by name (a built-in: local, disabled,
    /// devcontainer, vm, default-tight; or one from [sandbox-profiles.<name>])
    #[arg(long = "sandbox-profile", value_name = "NAME")]
    pub sandbox_profile: Option<String>,

    /// Same as --sandbox-profile; a bare --sandbox asks for a sandbox and
    /// selects the default profile
    #[arg(
        long = "sandbox",
        value_name = "NAME",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = ""
    )]
    pub sandbox: Option<String>,

    /// Run without a sandbox (same as --sandbox-profile disabled)
    #[arg(long = "no-sandbox")]
    pub no_sandbox: bool,

    /// Deprecated: use --sandbox-profile <KIND> (the built-in of that name)
    #[arg(long = "sandbox-type", value_name = "KIND")]
    pub sandbox_type: Option<String>,

    /// Print the resolved sandbox spec as JSON on stdout and exit without
    /// launching anything
    #[arg(long = "print-sandbox-spec")]
    pub print_sandbox_spec: bool,

    /// Internal: run under this already-resolved sandbox spec (a file the
    /// launching parent wrote); conflicts with every selection and override flag
    #[arg(long = "resolved-sandbox-spec", value_name = "PATH", hide = true)]
    pub resolved_sandbox_spec: Option<PathBuf>,
}

/// The override flags, applied over the selected profile under its
/// `overrides` policy (`Sandbox-Profile-Catalog.md` § Resolution). Each sets
/// one profile field; none has a default, so an absent flag leaves the
/// profile's (or the configuration's) value in force.
#[derive(clap::Args, Clone, Debug, Default, PartialEq, Eq)]
pub struct SandboxOverrideArgs {
    /// Filesystem access mode: dynamic (approval-gated reads) or static
    /// (read-only host view with hidden paths)
    #[arg(long = "mode", value_enum, alias = "sandbox-mode")]
    pub mode: Option<SandboxModeArg>,

    /// Allow network egress (yes/no)
    #[arg(long = "allow-network", value_name = "BOOL", value_parser = crate::agent::start::parse_bool)]
    pub allow_network: Option<bool>,

    /// Allow rootless container devices (/dev/fuse, storage dirs) (yes/no)
    #[arg(long = "allow-containers", value_name = "BOOL", value_parser = crate::agent::start::parse_bool)]
    pub allow_containers: Option<bool>,

    /// Allow nested VM workloads (yes/no)
    #[arg(long = "allow-vms", value_name = "BOOL", value_parser = crate::agent::start::parse_bool)]
    pub allow_vms: Option<bool>,

    /// Expose /dev/kvm (yes/no)
    #[arg(long = "allow-kvm", value_name = "BOOL", value_parser = crate::agent::start::parse_bool)]
    pub allow_kvm: Option<bool>,

    /// Allow in-sandbox debugging (ptrace) (yes/no)
    #[arg(long = "debug", value_name = "BOOL", value_parser = crate::agent::start::parse_bool)]
    pub debug: Option<bool>,

    /// Disable the supervisor-mediated escape hatch
    #[arg(long = "no-escape")]
    pub no_escape: bool,

    /// Policy for executable memory mappings
    #[arg(long = "mmap-exec-policy", value_enum)]
    pub mmap_exec_policy: Option<MmapExecPolicyArg>,

    /// Executables allowed to be mapped executable under deny-with-allowlist (repeatable)
    #[arg(long = "mmap-exec-allow", value_name = "PATH")]
    pub mmap_exec_allow: Vec<PathBuf>,

    /// Additional writable path (repeatable)
    #[arg(long = "mount-rw", value_name = "PATH")]
    pub mount_rw: Vec<PathBuf>,

    /// Path given a copy-on-write overlay (repeatable)
    #[arg(long = "overlay", value_name = "PATH")]
    pub overlay: Vec<PathBuf>,

    /// Path hidden inside the sandbox (repeatable)
    #[arg(long = "blacklist", value_name = "PATH")]
    pub blacklist: Vec<PathBuf>,

    /// Size of the private /tmp (e.g. 256m, 1G; 0 disables /tmp isolation)
    #[arg(long = "tmpfs-size", value_name = "SIZE")]
    pub tmpfs_size: Option<String>,

    /// Maximum number of processes
    #[arg(long = "pids-max", value_name = "N")]
    pub pids_max: Option<u32>,

    /// Hard memory ceiling (e.g. 512m, 4G)
    #[arg(long = "memory-max", value_name = "SIZE")]
    pub memory_max: Option<String>,

    /// Memory reclaim watermark (e.g. 256m, 1G)
    #[arg(long = "memory-high", value_name = "SIZE")]
    pub memory_high: Option<String>,

    /// CPU quota and period in microseconds ("400000 100000")
    #[arg(long = "cpu-max", value_name = "QUOTA PERIOD")]
    pub cpu_max: Option<String>,

    /// Internal: the paths of this command line come from a configuration or
    /// a task, not from the user; set by a program that builds the command
    #[arg(long = "configured-paths", hide = true)]
    pub configured_paths: bool,
}

impl SandboxOverrideArgs {
    /// Whether no override flag was given.
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    /// The writable and overlay paths that the user named on the command
    /// line, as given. A path that only the configuration, a profile or the
    /// environment sets is not among them, and none is when a program filled
    /// this command line from such a source.
    pub fn paths_named_by_the_user(&self) -> Vec<PathBuf> {
        if self.configured_paths {
            return Vec::new();
        }
        self.mount_rw.iter().chain(&self.overlay).cloned().collect()
    }

    /// The overrides as profile field overrides, in a fixed order, each
    /// naming the flag that set it.
    pub fn to_flag_overrides(&self) -> Vec<FlagOverride> {
        let mut out = Vec::new();
        let mut push = |key: &str, value: Value, flag: &str| {
            out.push(FlagOverride {
                key: key.to_string(),
                value,
                flag: flag.to_string(),
            });
        };
        let paths = |paths: &[PathBuf]| {
            Value::Array(
                paths.iter().map(|p| Value::String(p.to_string_lossy().into_owned())).collect(),
            )
        };
        if let Some(mode) = self.mode {
            let mode = match mode {
                SandboxModeArg::Dynamic => "dynamic",
                SandboxModeArg::Static => "static",
            };
            push("mode", Value::String(mode.into()), "--mode");
        }
        if let Some(value) = self.allow_network {
            push("allow-network", Value::Bool(value), "--allow-network");
        }
        if let Some(value) = self.allow_containers {
            push("containers", Value::Bool(value), "--allow-containers");
        }
        if let Some(value) = self.allow_vms {
            push("vm", Value::Bool(value), "--allow-vms");
        }
        if let Some(value) = self.allow_kvm {
            push("allow-kvm", Value::Bool(value), "--allow-kvm");
        }
        if let Some(value) = self.debug {
            push("debug", Value::Bool(value), "--debug");
        }
        if self.no_escape {
            push("allow-escape", Value::Bool(false), "--no-escape");
        }
        if let Some(policy) = self.mmap_exec_policy {
            let policy = match policy {
                MmapExecPolicyArg::Allow => "allow",
                MmapExecPolicyArg::DenyWithAllowlist => "deny-with-allowlist",
                MmapExecPolicyArg::Deny => "deny",
            };
            push(
                "mmap-exec-policy",
                Value::String(policy.into()),
                "--mmap-exec-policy",
            );
        }
        if !self.mmap_exec_allow.is_empty() {
            push(
                "mmap-exec-allowlist",
                paths(&self.mmap_exec_allow),
                "--mmap-exec-allow",
            );
        }
        if !self.mount_rw.is_empty() {
            push("rw-paths", paths(&self.mount_rw), "--mount-rw");
        }
        if !self.overlay.is_empty() {
            push("overlay-paths", paths(&self.overlay), "--overlay");
        }
        if !self.blacklist.is_empty() {
            push("blacklist-paths", paths(&self.blacklist), "--blacklist");
        }
        if let Some(size) = &self.tmpfs_size {
            push("tmpfs-size", Value::String(size.clone()), "--tmpfs-size");
        }
        if let Some(pids) = self.pids_max {
            push("limits.pids-max", Value::from(pids), "--pids-max");
        }
        if let Some(size) = &self.memory_max {
            push(
                "limits.memory-max",
                Value::String(size.clone()),
                "--memory-max",
            );
        }
        if let Some(size) = &self.memory_high {
            push(
                "limits.memory-high",
                Value::String(size.clone()),
                "--memory-high",
            );
        }
        if let Some(quota) = &self.cpu_max {
            push("limits.cpu-max", Value::String(quota.clone()), "--cpu-max");
        }
        out
    }

    /// The overrides as command-line arguments, for a parent that hands its
    /// own flags to a child it launches without a resolved spec.
    pub fn to_cli_args(&self) -> Vec<String> {
        let mut args = Vec::new();
        let flag_value = |args: &mut Vec<String>, flag: &str, value: String| {
            args.push(flag.to_string());
            args.push(value);
        };
        let yes_no = |value: bool| if value { "yes" } else { "no" }.to_string();
        if let Some(mode) = self.mode {
            let mode = match mode {
                SandboxModeArg::Dynamic => "dynamic",
                SandboxModeArg::Static => "static",
            };
            flag_value(&mut args, "--mode", mode.into());
        }
        for (flag, value) in [
            ("--allow-network", self.allow_network),
            ("--allow-containers", self.allow_containers),
            ("--allow-vms", self.allow_vms),
            ("--allow-kvm", self.allow_kvm),
            ("--debug", self.debug),
        ] {
            if let Some(value) = value {
                flag_value(&mut args, flag, yes_no(value));
            }
        }
        if self.no_escape {
            args.push("--no-escape".into());
        }
        if self.configured_paths {
            args.push("--configured-paths".into());
        }
        if let Some(policy) = self.mmap_exec_policy {
            let policy = match policy {
                MmapExecPolicyArg::Allow => "allow",
                MmapExecPolicyArg::DenyWithAllowlist => "deny-with-allowlist",
                MmapExecPolicyArg::Deny => "deny",
            };
            flag_value(&mut args, "--mmap-exec-policy", policy.into());
        }
        for (flag, paths) in [
            ("--mmap-exec-allow", &self.mmap_exec_allow),
            ("--mount-rw", &self.mount_rw),
            ("--overlay", &self.overlay),
            ("--blacklist", &self.blacklist),
        ] {
            for path in paths {
                flag_value(&mut args, flag, path.to_string_lossy().into_owned());
            }
        }
        for (flag, value) in [
            ("--tmpfs-size", self.tmpfs_size.clone()),
            ("--pids-max", self.pids_max.map(|n| n.to_string())),
            ("--memory-max", self.memory_max.clone()),
            ("--memory-high", self.memory_high.clone()),
            ("--cpu-max", self.cpu_max.clone()),
        ] {
            if let Some(value) = value {
                flag_value(&mut args, flag, value);
            }
        }
        args
    }
}

/// A selection a command contributes besides the shared flags: a deprecated
/// alias of its own (`ah sandbox --type`) or a flag that implies one (a native
/// sandbox-bypass flag on a direct launcher implies `--no-sandbox`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtraSelection {
    /// The profile it selects.
    pub profile: String,
    /// The flag, as spelled.
    pub flag: String,
    /// For a deprecated alias, the flags to use instead (the warning names them).
    pub replacement: Option<String>,
}

impl ExtraSelection {
    /// `ah sandbox --type <KIND>`, deprecated for `--sandbox-profile <KIND>`.
    pub fn deprecated_type(kind: &str) -> Self {
        Self {
            profile: kind.to_string(),
            flag: "--type".into(),
            replacement: Some(format!("--sandbox-profile {kind}")),
        }
    }
}

impl SandboxSelectionArgs {
    /// Whether the invocation asked for a sandbox explicitly: a named
    /// selection other than `disabled` (or `--sandbox none`, its deprecated
    /// spelling), or a bare `--sandbox`.
    pub fn requests_a_sandbox(&self) -> bool {
        self.sandbox
            .as_deref()
            .is_some_and(|name| name != DISABLED_PROFILE && name != "none")
            || self.sandbox_profile.as_deref().is_some_and(|name| name != DISABLED_PROFILE)
            || self.sandbox_type.as_deref().is_some_and(|name| name != DISABLED_PROFILE)
    }

    /// Whether any selection flag was given (`--resolved-sandbox-spec` and
    /// `--print-sandbox-spec` are not selections).
    pub fn has_selection(&self) -> bool {
        self.sandbox_profile.is_some()
            || self.sandbox.is_some()
            || self.no_sandbox
            || self.sandbox_type.is_some()
    }

    /// A selection of exactly `profile`, as `--sandbox-profile` gives it.
    pub fn of_profile(profile: impl Into<String>) -> Self {
        Self {
            sandbox_profile: Some(profile.into()),
            ..Self::default()
        }
    }

    /// `--no-sandbox`.
    pub fn disabled() -> Self {
        Self {
            no_sandbox: true,
            ..Self::default()
        }
    }

    /// The selection as command-line arguments, for a parent that hands its
    /// own flags to a child it launches without a resolved spec.
    pub fn to_cli_args(&self) -> Vec<String> {
        let mut args = Vec::new();
        if let Some(name) = &self.sandbox_profile {
            args.push("--sandbox-profile".into());
            args.push(name.clone());
        }
        match self.sandbox.as_deref() {
            Some("") => args.push("--sandbox".into()),
            Some(name) => args.push(format!("--sandbox={name}")),
            None => {}
        }
        if self.no_sandbox {
            args.push("--no-sandbox".into());
        }
        if let Some(kind) = &self.sandbox_type {
            args.push("--sandbox-profile".into());
            args.push(kind.clone());
        }
        args
    }
}

/// A resolved spec and where it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedSandbox {
    /// The spec.
    pub spec: SandboxSpec,
    /// `Some` when the spec was handed over by the launching parent with
    /// `--resolved-sandbox-spec` (this process did not resolve it).
    pub inherited_from: Option<PathBuf>,
    /// Agent Harbor's own state, which the resolution hid beside what a person
    /// or a profile named. Kept as the resolution read it: the launch changes
    /// its environment later, and state files come and go.
    pub own_state: Vec<PathBuf>,
}

impl ResolvedSandbox {
    /// The backend kind.
    pub fn kind(&self) -> SandboxKind {
        self.spec.backend.kind()
    }

    /// Whether the launch runs in a sandbox (any kind but `disabled`).
    pub fn sandboxed(&self) -> bool {
        self.kind() != SandboxKind::Disabled
    }
}

/// A selection or resolution the command refuses before launching anything:
/// conflicting selection flags, a resolution error, an unreadable handed-over
/// spec, or a spec field no launch path enforces. Rendered as exit code 2
/// (`specs/CLI/sandbox.md` § Exit Codes); each line starts with its stable id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxSelectionRefused {
    /// The structured errors.
    pub errors: SandboxResolutionErrors,
}

impl SandboxSelectionRefused {
    /// The exit status `main` maps this error to.
    pub const EXIT_STATUS: i32 = 2;

    fn one(error: SandboxResolutionError) -> Self {
        Self {
            errors: SandboxResolutionErrors {
                errors: vec![error],
            },
        }
    }

    /// A launch this release refuses because it is under a third-party grant
    /// or names a third-party profile (`ah_config_types::third_party_launch`).
    fn third_party(refused: ah_config_types::third_party_launch::ThirdPartyLaunchRefused) -> Self {
        Self::one(SandboxResolutionError {
            kind: ResolutionErrorKind::InvalidValue { rule: None },
            key: None,
            origin: None,
            profile: Some(refused.profile.to_string()),
            message: format!("{THIRD_PARTY_PREFIX}{refused}"),
        })
    }

    /// The stable ids of the errors, in order.
    pub fn ids(&self) -> Vec<String> {
        self.errors.errors.iter().map(error_id).collect()
    }
}

/// The id of one error: the resolver's, or the bridge's own for a field no
/// launch path enforces.
fn error_id(error: &SandboxResolutionError) -> String {
    if error.message.starts_with(NOT_ENFORCED_PREFIX) {
        NOT_ENFORCED_ID.to_string()
    } else if error.message.starts_with(THIRD_PARTY_PREFIX) {
        ah_config_types::third_party_launch::REFUSED_ID.to_string()
    } else {
        error.kind.id().to_string()
    }
}

impl std::fmt::Display for SandboxSelectionRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (index, error) in self.errors.errors.iter().enumerate() {
            if index > 0 {
                f.write_str("\n")?;
            }
            if error.message.starts_with(NOT_ENFORCED_PREFIX) {
                // `sandbox_field_not_enforced: `network` [profile x] …`
                write!(f, "{NOT_ENFORCED_ID}: ")?;
                if let Some(key) = &error.key {
                    write!(f, "`{key}` ")?;
                }
                if let Some(profile) = &error.profile {
                    write!(f, "[profile {profile}] ")?;
                }
                f.write_str(&error.message[NOT_ENFORCED_PREFIX.len()..])?;
            } else if let Some(refused) = error.message.strip_prefix(THIRD_PARTY_PREFIX) {
                // `third_party_launch_refused: <profile>: <the sentence>.`, and nothing else.
                f.write_str(refused)?;
            } else {
                write!(f, "{error}")?;
            }
        }
        // A policy-floor refusal points at the surface that explains it, as
        // the launch's own floor gate does.
        if self
            .errors
            .errors
            .iter()
            .any(|error| matches!(error.kind, ResolutionErrorKind::PolicyFloor(_)))
        {
            f.write_str(
                "\nRun `ah config --explain-security` to see the requested value, the requesting \
                 scope, and the constrained effective value for every security-critical key.",
            )?;
        }
        Ok(())
    }
}

impl std::error::Error for SandboxSelectionRefused {}

/// The id of a spec field the selected backend cannot enforce
/// (`Sandbox-Spec.md` § Backend admission), or that a launch path cannot
/// host (`refuse_other_kinds`).
pub const NOT_ENFORCED_ID: &str = "sandbox_field_not_enforced";
const NOT_ENFORCED_PREFIX: &str = "\u{0}not-enforced:";
/// The marker of a [`SandboxSelectionRefused::third_party`] message, which is
/// rendered as the refusal's own text.
const THIRD_PARTY_PREFIX: &str = "\u{0}third-party-launch:";

/// The one decision on a third-party launch
/// (`ah_config_types::third_party_launch::admit_launch`), for every launch that
/// reduces its sandbox here: the grant marker of this process, the profile a
/// flag or `AH_SANDBOX_PROFILE` selects, every key and value of every
/// configuration layer, and a handed-over or resolved spec.
fn admit_third_party_launch(
    selected: Option<&FlagValue>,
    config: &EffectiveConfig,
    spec: Option<&SandboxSpec>,
) -> Result<(), SandboxSelectionRefused> {
    let mut named: Vec<&str> = Vec::new();
    named.extend(selected.map(|flag| flag.value.as_str()));
    for layer in config.layers() {
        named.extend(ah_config_types::third_party_launch::names_in_document(
            &layer.document,
        ));
    }
    if let Some(spec) = spec {
        named.push(spec.origin.profile.as_str());
        if spec.confinement.is_some() {
            named.push(ah_config_types::policy_floor::THIRD_PARTY_SANDBOX_PROFILE);
        }
    }
    ah_config_types::third_party_launch::admit_launch_from_env(named)
        .map_err(SandboxSelectionRefused::third_party)
}

/// One invocation's sandbox inputs.
#[derive(Clone, Copy, Debug)]
pub struct SandboxInvocation<'a> {
    /// The shared selection flags.
    pub selection: &'a SandboxSelectionArgs,
    /// The shared override flags.
    pub overrides: &'a SandboxOverrideArgs,
    /// The command's own extra selections.
    pub extra: &'a [ExtraSelection],
    /// The command's own flags that set a profile field outside the shared
    /// group (`ah agent start --vm-orchestrator`), applied after it.
    pub extra_overrides: &'a [FlagOverride],
    /// The profile the command runs under when neither a flag,
    /// `AH_SANDBOX_PROFILE` nor a configured `sandbox.profile` selects one:
    /// [`DEFAULT_PROFILE`] (`local`) everywhere but `ah ssh` / `ah winrm`
    /// ([`REMOTE_SESSION_DEFAULT_PROFILE`], `specs/CLI/sandbox.md`).
    pub default_profile: &'a str,
}

/// Reduce one invocation to a spec: read a handed-over spec, or select,
/// override and resolve against `config` (`Sandbox-Spec.md` § Reduction at the
/// edge). `env` reads the process environment (a parameter so tests can pass
/// their own); it supplies `AH_SANDBOX_PROFILE` and the documented
/// `AH_SANDBOX_*` overrides, below the flags.
///
/// Deprecation warnings and catalog warnings go to stderr, once per
/// invocation chain.
///
/// # Errors
///
/// [`SandboxSelectionRefused`] for conflicting selections, a resolution
/// error, a handed-over spec where this process must resolve its own
/// ([`refuse_handed_over_spec`]), or one that cannot be read or does not
/// validate.
pub fn resolve_invocation(
    invocation: SandboxInvocation<'_>,
    config: &EffectiveConfig,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<ResolvedSandbox, SandboxSelectionRefused> {
    resolve_invocation_on(invocation, config, env, SandboxHostCapacity::detect())
}

/// [`resolve_invocation`] for a sandbox that runs on a host of `host`'s
/// capacity (the resource keys nothing sets are resolved against it).
///
/// # Errors
///
/// As [`resolve_invocation`].
pub fn resolve_invocation_on(
    invocation: SandboxInvocation<'_>,
    config: &EffectiveConfig,
    env: &dyn Fn(&str) -> Option<String>,
    host: SandboxHostCapacity,
) -> Result<ResolvedSandbox, SandboxSelectionRefused> {
    let SandboxInvocation {
        selection,
        overrides,
        extra,
        extra_overrides,
        default_profile,
    } = invocation;
    if let Some(path) = &selection.resolved_sandbox_spec {
        // Every launch that is given the flag comes through here, whoever
        // built its command line.
        refuse_handed_over_spec(config, SessionPolicy::from_env(), SpecHandover::Flag)?;
        // The child of a launch that already resolved: no second description.
        // The environment is not consulted (it is the parent's, which the
        // parent already reduced); a flag here would be a second description.
        if selection.has_selection()
            || !overrides.is_empty()
            || !extra.is_empty()
            || !extra_overrides.is_empty()
        {
            return Err(SandboxSelectionRefused::one(SandboxResolutionError {
                kind: ResolutionErrorKind::ConflictingKeys,
                key: Some("sandbox.profile".into()),
                origin: None,
                profile: None,
                message: "--resolved-sandbox-spec conflicts with every sandbox selection and \
                          override flag: the parent already resolved this launch's spec"
                    .into(),
            }));
        }
        let spec = read_spec_file(path)?;
        admit_third_party_launch(None, config, Some(&spec))?;
        return Ok(ResolvedSandbox {
            spec,
            inherited_from: Some(path.clone()),
            own_state: sensitive_data_paths(),
        });
    }

    let (profile, warnings) = select(selection, extra, env)?;
    admit_third_party_launch(profile.as_ref(), config, None)?;
    print_warnings_once(&warnings);

    let mut flag_overrides = env_overrides(env);
    flag_overrides.extend(overrides.to_flag_overrides());
    flag_overrides.extend(extra_overrides.iter().cloned());
    let request = SandboxRequest {
        profile,
        default_profile: default_profile.to_string(),
        overrides: flag_overrides,
        session: SessionPolicy::from_env(),
        host,
        ..SandboxRequest::default()
    };
    let catalog = SandboxProfileCatalog::from_config(config);
    let catalog_warnings: Vec<String> =
        catalog.warnings().iter().map(CatalogWarning::to_string).collect();
    print_warnings_once(&catalog_warnings);
    let spec = resolve_sandbox_spec(&request, config, &catalog)
        .map_err(|errors| SandboxSelectionRefused { errors })?;
    admit_third_party_launch(None, &EffectiveConfig::default(), Some(&spec))?;
    Ok(ResolvedSandbox {
        spec,
        inherited_from: None,
        own_state: request.sensitive_data_paths,
    })
}

/// Where a spec resolved by another process would be used, for the sentence a
/// refusal gives the person there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpecHandover {
    /// A launch that was given `--resolved-sandbox-spec`.
    Flag,
    /// A task that would hand the spec to an agent on this machine.
    LocalTask,
    /// A remote session (`ah ssh`, `ah task --remote`).
    RemoteSession,
    /// The task of `ah repo init`.
    RepoInit,
}

impl SpecHandover {
    /// What is refused, and what the person can do instead.
    const fn sentences(self) -> (&'static str, &'static str) {
        match self {
            Self::Flag => (
                "--resolved-sandbox-spec is not accepted here",
                "The agent must resolve its sandbox itself: start it anew without this flag (`ah \
                 claude`, `ah agent start`)",
            ),
            Self::LocalTask => (
                "the task was not started: this command would hand its agent a sandbox spec it \
                 resolved itself, which is not accepted here",
                "The agent must resolve its sandbox itself: start it directly (`ah claude`, `ah \
                 agent start`), or give the task to a server (`ah task create --execution server`)",
            ),
            Self::RemoteSession => (
                "the remote session was not started: this command would hand its agent a sandbox \
                 spec it resolved itself, which is not accepted here",
                "Remote sessions (`ah ssh`, `ah task --remote`) are not available under this \
                 configuration",
            ),
            Self::RepoInit => (
                "the initialization was not started: this command would hand its agent a sandbox \
                 spec it resolved itself, which is not accepted here",
                "Print the prompt with `ah repo init --dry-run` and give it to an agent you start \
                 directly (`ah claude`), or initialize from a template without an agent (`ah repo \
                 init --template <NAME>`)",
            ),
        }
    }
}

/// Refuse a spec that another process resolved where a pin, an administrator's
/// configuration or a third-party grant is in force
/// (`Sandbox-Spec.md` § Crossing process boundaries): there the process that
/// runs the agent resolves its sandbox itself. The one decision, for the
/// process that is handed a spec and for the one about to hand it over;
/// `handover` says which of them asks. What counts is
/// [`BindingSource::counts`](ah_config_types::sandbox_profiles::BindingSource::counts).
///
/// # Errors
///
/// [`SandboxSelectionRefused`] with the id `sandbox_spec_handover_refused`,
/// naming what is in force.
pub fn refuse_handed_over_spec(
    config: &EffectiveConfig,
    session: SessionPolicy,
    handover: SpecHandover,
) -> Result<(), SandboxSelectionRefused> {
    /// How many reasons the message names.
    const NAMED: usize = 3;

    let mut reasons = Vec::new();
    if session == SessionPolicy::THIRD_PARTY {
        reasons.push("a third-party grant is in force".to_string());
    }
    reasons.extend(
        config
            .binding()
            .iter()
            .filter(|source| source.counts())
            .map(ToString::to_string),
    );
    if reasons.is_empty() {
        return Ok(());
    }
    let more = reasons.len().saturating_sub(NAMED);
    reasons.truncate(NAMED);
    if more > 0 {
        reasons.push(format!("and {more} more"));
    }
    let because = reasons.join("; ");
    let (refusal, instead) = handover.sentences();
    Err(SandboxSelectionRefused::one(SandboxResolutionError {
        kind: ResolutionErrorKind::HandedOverSpec,
        key: None,
        origin: None,
        profile: None,
        message: format!("{refusal}, because {because}. {instead}"),
    }))
}

/// Step 1's flag part: the one profile the flags (and, below them,
/// `AH_SANDBOX_PROFILE`) name, or `None` to let the configuration decide.
/// Two flags that name different profiles are refused.
fn select(
    selection: &SandboxSelectionArgs,
    extra: &[ExtraSelection],
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<(Option<FlagValue>, Vec<String>), SandboxSelectionRefused> {
    let mut named: Vec<FlagValue> = Vec::new();
    let mut warnings = Vec::new();
    let mut deprecated = |flag: &str, replacement: &str| {
        warnings.push(format!(
            "{flag} is deprecated; use {replacement} (specs/CLI/sandbox.md § Sandbox Profile \
             Selection)"
        ));
    };
    if let Some(name) = &selection.sandbox_profile {
        named.push(FlagValue {
            value: name.clone(),
            flag: "--sandbox-profile".into(),
        });
    }
    match selection.sandbox.as_deref() {
        // A bare `--sandbox` asks for the default: it names nothing.
        None | Some("") => {}
        // `ah task --sandbox none` was this command's spelling of no sandbox.
        Some("none") => {
            deprecated("--sandbox none", "--no-sandbox");
            named.push(FlagValue {
                value: DISABLED_PROFILE.into(),
                flag: "--sandbox".into(),
            });
        }
        Some(name) => named.push(FlagValue {
            value: name.to_string(),
            flag: "--sandbox".into(),
        }),
    }
    if selection.no_sandbox {
        named.push(FlagValue {
            value: DISABLED_PROFILE.into(),
            flag: "--no-sandbox".into(),
        });
    }
    if let Some(kind) = &selection.sandbox_type {
        deprecated(
            &format!("--sandbox-type {kind}"),
            &format!("--sandbox-profile {kind}"),
        );
        named.push(FlagValue {
            value: kind.clone(),
            flag: "--sandbox-type".into(),
        });
    }
    for extra in extra {
        if let Some(replacement) = &extra.replacement {
            deprecated(&format!("{} {}", extra.flag, extra.profile), replacement);
        }
        named.push(FlagValue {
            value: extra.profile.clone(),
            flag: extra.flag.clone(),
        });
    }

    // A bare `--sandbox` with `--no-sandbox` asks for both.
    let bare_sandbox = selection.sandbox.as_deref() == Some("");
    let conflict = named.windows(2).any(|pair| pair[0].value != pair[1].value)
        || (bare_sandbox && named.iter().any(|flag| flag.value == DISABLED_PROFILE));
    if conflict {
        let mut given: Vec<String> =
            named.iter().map(|f| format!("{} {}", f.flag, f.value)).collect();
        if bare_sandbox {
            given.insert(0, "--sandbox".into());
        }
        return Err(SandboxSelectionRefused::one(SandboxResolutionError {
            kind: ResolutionErrorKind::ConflictingKeys,
            key: Some("sandbox.profile".into()),
            origin: None,
            profile: None,
            message: format!(
                "the sandbox selection flags name different profiles ({}); give one",
                given.join(", ")
            ),
        }));
    }
    let profile = named.into_iter().next().or_else(|| {
        env(PROFILE_ENV).filter(|value| !value.is_empty()).map(|value| FlagValue {
            value,
            flag: PROFILE_ENV.into(),
        })
    });
    Ok((profile, warnings))
}

/// The sandbox variables `env` sets (non-empty): `AH_SANDBOX_PROFILE` first,
/// then each documented `AH_SANDBOX_*` override, in table order. A caller
/// that cannot hand the environment's part of a selection on names them in
/// its refusal.
pub fn sandbox_variables_set(env: &dyn Fn(&str) -> Option<String>) -> Vec<&'static str> {
    std::iter::once(PROFILE_ENV)
        .chain(ENV_OVERRIDES.iter().map(|(variable, _, _)| *variable))
        .filter(|variable| env(variable).is_some_and(|value| !value.is_empty()))
        .collect()
}

/// The documented `AH_SANDBOX_*` overrides set in the environment.
fn env_overrides(env: &dyn Fn(&str) -> Option<String>) -> Vec<FlagOverride> {
    let mut out = Vec::new();
    for (variable, key, kind) in ENV_OVERRIDES {
        let Some(raw) = env(variable).filter(|value| !value.is_empty()) else {
            continue;
        };
        let value = match kind {
            // `yes`/`no`/`1`/`0` as the flags take them; anything else is
            // handed to the resolver as given, which names the variable.
            EnvValue::Bool => crate::agent::start::parse_bool(&raw)
                .map(Value::Bool)
                .unwrap_or(Value::String(raw)),
            EnvValue::Text => Value::String(raw),
        };
        out.push(FlagOverride {
            key: (*key).to_string(),
            value,
            flag: (*variable).to_string(),
        });
    }
    out
}

fn print_warnings_once(warnings: &[String]) {
    if warnings.is_empty() || std::env::var_os(DEPRECATION_WARNED_ENV).is_some() {
        return;
    }
    use std::io::Write as _;
    let mut stderr = std::io::stderr().lock();
    for warning in warnings {
        let _ = writeln!(stderr, "warning: {warning}");
    }
    // SAFETY: called from the launching command's setup, before it starts
    // threads that read the environment; the children it re-executes inherit
    // the marker and do not repeat the warning.
    unsafe { std::env::set_var(DEPRECATION_WARNED_ENV, "1") };
}

/// The process environment, for [`resolve_invocation`].
pub fn process_env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// Print `spec` for `--print-sandbox-spec`: its RFC 8785 canonical JSON form on
/// one line, so the SHA-256 of the line (without the newline) is the spec's
/// digest.
///
/// # Errors
///
/// Writing stdout failed.
pub fn print_spec(spec: &SandboxSpec) -> anyhow::Result<()> {
    use std::io::Write as _;
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{}", spec.canonical_json())?;
    stdout.flush()?;
    Ok(())
}

/// The file name a parent writes a resolved spec under, in the session's
/// directory (`Sandbox-Spec.md` § Crossing process boundaries).
pub const SPEC_FILE_NAME: &str = "sandbox-spec.json";

/// Read a spec a parent handed over. Every field is re-validated
/// ([`SandboxSpec::from_json_str`]); nothing is re-resolved.
///
/// # Errors
///
/// The file cannot be read, or its content is not a valid spec.
pub fn read_spec_file(path: &Path) -> Result<SandboxSpec, SandboxSelectionRefused> {
    let invalid = |message: String| {
        SandboxSelectionRefused::one(SandboxResolutionError {
            kind: ResolutionErrorKind::InvalidValue { rule: None },
            key: None,
            origin: Some(ah_config_types::sandbox_profiles::SettingOrigin::Flag {
                flag: "--resolved-sandbox-spec".into(),
            }),
            profile: None,
            message,
        })
    };
    let text = std::fs::read_to_string(path)
        .map_err(|error| invalid(format!("cannot read {}: {error}", path.display())))?;
    SandboxSpec::from_json_str(&text).map_err(|errors| {
        invalid(format!(
            "{} is not a valid sandbox spec: {errors}",
            path.display()
        ))
    })
}

/// Write `spec` into `dir` for a child (`--resolved-sandbox-spec`), readable
/// by the owner only, and return the path.
///
/// # Errors
///
/// The directory or the file cannot be written.
pub fn write_spec_file(spec: &SandboxSpec, dir: &Path) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(SPEC_FILE_NAME);
    write_owner_only(&path, spec.canonical_json().as_bytes())?;
    Ok(path)
}

#[cfg(unix)]
fn write_owner_only(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

#[cfg(not(unix))]
fn write_owner_only(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::write(path, bytes)
}

/// A spec its backend admitted, as the launch paths consume it.
#[derive(Clone, Debug, PartialEq)]
pub struct AdmittedSandbox {
    /// The `[sandbox]` settings the launch paths read (mode, path classes,
    /// nesting, `tmpfs-size`, limits), every resource key resolved. Its
    /// `allow-network` is `true` only for `network = host`: an allowlist or a
    /// broker is a restricted network, which the launch path realizes from
    /// [`Self::linux_local`].
    pub settings: SandboxConfig,
    /// The Linux `local` lowering (`ah_sandbox::linux_local`), for a `local`
    /// spec admitted on a Linux host: the host view, the egress policy and
    /// the cgroup limits every Linux launch path applies.
    pub linux_local: Option<ah_sandbox::linux_local::LinuxLocalLowering>,
}

/// Admit `spec` on the backend it names, before anything is launched
/// (`Sandbox-Spec.md` § Backend admission), and lower it for the launch
/// paths.
///
/// On a Linux host the backend decides through
/// `ah_sandbox::spec_admission::admit_on_linux_host`, against the defaults of
/// the spec's kind ([`kind_defaults`]): `local` admits what its end-to-end
/// tests measured, refuses each value of nesting and `process`
/// that `launch_path` was measured not to enforce, and lowers the spec
/// (`ah_sandbox::linux_local`); `devcontainer` and `vm` admit only their
/// kind's defaults in every matrix row. macOS and Windows have no admission
/// yet (SBP-M5, SBP-M6): there the launch paths enforce
/// `network = none | host`, `host-view = full` and no `io-max` or
/// confinement, and refuse the rest; `launch_path` is not consulted.
///
/// `sensitive` is the Agent Harbor state the resolver appended to
/// `filesystem.hidden_paths` (the request's `sensitive_data_paths`): the
/// launchers hide it themselves in every posture, so it is not handed to them
/// as a user blacklist.
///
/// # Errors
///
/// The backend refuses a field it cannot enforce; the refusal names it
/// (`sandbox_field_not_enforced`). A launch asks
/// [`refuse_unapplied_path_lists`] beside this.
pub fn admit_sandbox(
    spec: &SandboxSpec,
    sensitive: &[PathBuf],
    launch_path: LinuxLocalLaunchPath,
) -> Result<AdmittedSandbox, SandboxSelectionRefused> {
    let linux_local = admit_on_this_host(spec, sensitive, launch_path)?;
    Ok(AdmittedSandbox {
        settings: sandbox_settings(spec, sensitive),
        linux_local,
    })
}

/// Refuse a sandboxed launch whose resolved settings hide or overlay a place
/// that its mode does not apply
/// ([`ah_config_types::sandbox::path_lists_refusal`]), naming the setting, the
/// entries and the mode that does. The spec holds the flags' and every
/// configuration layer's entries alike, an administrator's included.
///
/// Every launch in the local sandbox asks this once, where its spec is lowered
/// for the launch (`SandboxRunArgs::admitted_config`,
/// `AgentStartArgs::lower_sandbox`). A command that makes something before that
/// (a branch, a workspace, a detached child) asks it first.
///
/// A handed-over spec was judged by the command that wrote it. Its hidden
/// places are not judged again: they hold Agent Harbor's own state as that
/// process found it, which this one cannot tell from a person's entries.
///
/// # Errors
///
/// The refusal, as the command's exit-2 error (`sandbox_keys_conflict`).
pub fn refuse_unapplied_path_lists(
    resolved: &ResolvedSandbox,
    launch_path: LinuxLocalLaunchPath,
) -> Result<(), SandboxSelectionRefused> {
    let (spec, kind) = (&resolved.spec, resolved.kind());
    if kind == SandboxKind::Disabled {
        return Ok(());
    }
    let mut settings = sandbox_settings(spec, &resolved.own_state);
    if resolved.inherited_from.is_some() {
        settings.blacklist_paths.clear();
    }
    let launcher = path_list_launcher(kind, settings.effective_mode(), launch_path);
    match path_lists_refusal(launcher, &settings.blacklist_paths, &settings.overlay_paths) {
        Some((key, why)) => Err(conflicting_settings(spec, key, why)),
        None => Ok(()),
    }
}

/// What applies the two path lists of a launch on this host.
fn path_list_launcher(
    kind: SandboxKind,
    mode: SandboxMode,
    launch_path: LinuxLocalLaunchPath,
) -> PathListLauncher {
    if kind != SandboxKind::Local {
        PathListLauncher::Neither("a sandbox in a guest")
    } else if cfg!(windows) && launch_path == LinuxLocalLaunchPath::Sandbox {
        // `ah sandbox` asks again with the workspace provider it was given.
        PathListLauncher::WindowsAgentHarborFs(true)
    } else {
        PathListLauncher::of_this_host(mode)
    }
}

/// The `[sandbox]` settings an admitted spec lowers to (see
/// [`admit_sandbox`]).
///
/// # Errors
///
/// As [`admit_sandbox`].
pub fn lower_to_sandbox_config(
    spec: &SandboxSpec,
    sensitive: &[PathBuf],
    launch_path: LinuxLocalLaunchPath,
) -> Result<SandboxConfig, SandboxSelectionRefused> {
    admit_sandbox(spec, sensitive, launch_path).map(|admitted| admitted.settings)
}

/// A backend's refusal as the command's exit-2 error.
fn not_enforced(spec: &SandboxSpec, field: &str, why: String) -> SandboxSelectionRefused {
    SandboxSelectionRefused::one(SandboxResolutionError {
        kind: ResolutionErrorKind::InvalidValue { rule: None },
        key: Some(field.to_string()),
        origin: None,
        profile: Some(spec.origin.profile.as_str().to_string()),
        message: format!("{NOT_ENFORCED_PREFIX}{why}"),
    })
}

/// Two settings of one launch that cannot both be given, as the command's
/// exit-2 error (`sandbox_keys_conflict`), naming `key`: a launch path's own
/// rule between a flag outside the spec and the spec it runs, such as `ah
/// sandbox --allow-nested-sandbox yes` under `containers = false`.
pub fn conflicting_settings(spec: &SandboxSpec, key: &str, why: String) -> SandboxSelectionRefused {
    SandboxSelectionRefused::one(SandboxResolutionError {
        kind: ResolutionErrorKind::ConflictingKeys,
        key: Some(key.to_string()),
        origin: None,
        profile: Some(spec.origin.profile.as_str().to_string()),
        message: why,
    })
}

/// Linux: the backend's admission; the Linux `local` lowering when it is
/// `local`.
#[cfg(target_os = "linux")]
fn admit_on_this_host(
    spec: &SandboxSpec,
    sensitive: &[PathBuf],
    launch_path: LinuxLocalLaunchPath,
) -> Result<Option<ah_sandbox::linux_local::LinuxLocalLowering>, SandboxSelectionRefused> {
    use ah_sandbox::spec_admission::{Admitted, LinuxHostAdmission, admit_on_linux_host};
    let defaults = match spec.backend.kind() {
        SandboxKind::Disabled => None,
        SandboxKind::Local | SandboxKind::Devcontainer | SandboxKind::Vm => {
            Some(kind_defaults(spec)?)
        }
    };
    let admission = LinuxHostAdmission {
        sensitive_paths: sensitive.to_vec(),
        defaults,
        launch_path: Some(launch_path),
        // No launch path goes through the grant router yet (SBP-M10), so a
        // confinement spec is refused here.
        witness: None,
    };
    match admit_on_linux_host(spec, &admission) {
        Ok(Admitted::LinuxLocal(lowering)) => Ok(Some(*lowering)),
        Ok(Admitted::Host | Admitted::Guest(_)) => Ok(None),
        Err(refusal) => Err(not_enforced(
            spec,
            &refusal.field,
            format!(
                "the {} backend cannot enforce it: {}",
                refusal.backend, refusal.reason
            ),
        )),
    }
}

/// The defaults backend admission compares `spec` with: the spec the
/// built-in profile of its kind resolves to on this host with nothing set
/// (`Sandbox-Spec.md` § Backend admission). Its `tmpfs_size` is the default
/// for `spec`'s own memory limits, since an unset `tmpfs-size` resolves to
/// half of the resolved `memory-max` (`Configuration.md` § Host-relative
/// resource defaults): a launch that sets only `--memory-max` has not set
/// `tmpfs-size`.
#[cfg(target_os = "linux")]
fn kind_defaults(spec: &SandboxSpec) -> Result<SandboxSpec, SandboxSelectionRefused> {
    use ah_config_types::sandbox_defaults::{ConfiguredResources, resolve_host_resources};
    let config = EffectiveConfig::default();
    let host = SandboxHostCapacity::detect();
    let request = SandboxRequest {
        profile: Some(FlagValue {
            value: spec.backend.kind().as_str().to_string(),
            flag: "--sandbox-profile".into(),
        }),
        host,
        ..SandboxRequest::default()
    };
    let mut defaults = resolve_sandbox_spec(
        &request,
        &config,
        &SandboxProfileCatalog::from_config(&config),
    )
    .map_err(|errors| SandboxSelectionRefused { errors })?;
    let resources = resolve_host_resources(
        ConfiguredResources {
            memory_max: spec.limits.memory_max().map(|size| size.bytes()),
            memory_high: spec.limits.memory_high().map(|size| size.bytes()),
            ..ConfiguredResources::default()
        },
        &host,
    );
    defaults.filesystem.tmpfs_size =
        ah_domain_types::sandbox::ByteSize::from_bytes(resources.tmpfs_size).map_err(|error| {
            not_enforced(
                spec,
                "filesystem.tmpfs_size",
                format!("its default cannot be computed: {error}"),
            )
        })?;
    Ok(defaults)
}

/// macOS and Windows: no backend admission yet (SBP-M5, SBP-M6). Their
/// launch paths enforce `network = none | host`, `host-view = full`, no
/// `io-max` and no confinement; anything else is refused, naming the field.
#[cfg(not(target_os = "linux"))]
fn admit_on_this_host(
    spec: &SandboxSpec,
    _sensitive: &[PathBuf],
    _launch_path: LinuxLocalLaunchPath,
) -> Result<Option<ah_sandbox::linux_local::LinuxLocalLowering>, SandboxSelectionRefused> {
    let pending = "(Sandbox-Spec § Backend admission; this platform's admission is SBP-M5/M6)";
    match &spec.network {
        NetworkPolicy::None | NetworkPolicy::Host => {}
        NetworkPolicy::Allowlist(_) => {
            return Err(not_enforced(
                spec,
                "network",
                format!("an egress allowlist is not enforced on this platform yet {pending}"),
            ));
        }
        NetworkPolicy::Brokered => {
            return Err(not_enforced(
                spec,
                "network",
                format!("brokered egress is not enforced on this platform yet {pending}"),
            ));
        }
    }
    if spec.filesystem.host_view != ah_domain_types::sandbox::HostView::Full {
        return Err(not_enforced(
            spec,
            "filesystem.host_view",
            format!(
                "host-view = {:?} is not enforced on this platform yet {pending}",
                spec.filesystem.host_view.as_str()
            ),
        ));
    }
    if spec.confinement.is_some() {
        return Err(not_enforced(
            spec,
            "confinement",
            "a confinement profile runs only through the third-party grant router, which no \
             launcher calls yet"
                .into(),
        ));
    }
    if !spec.limits.io_max().is_empty() {
        return Err(not_enforced(
            spec,
            "limits.io_max",
            format!("io.max throttling is not enforced on this platform {pending}"),
        ));
    }
    Ok(None)
}

/// The `[sandbox]` settings of an admitted spec, every resource key resolved.
fn sandbox_settings(spec: &SandboxSpec, sensitive: &[PathBuf]) -> SandboxConfig {
    let path_strings = |paths: &[ah_domain_types::sandbox::HostPath]| -> Vec<String> {
        paths.iter().map(|p| expand_home(p.as_str())).collect()
    };
    let sensitive: Vec<String> =
        sensitive.iter().map(|p| p.to_string_lossy().into_owned()).collect();
    let blacklist_paths = spec
        .filesystem
        .hidden_paths
        .iter()
        .filter(|path| !sensitive.iter().any(|s| s == path.as_str()))
        .flat_map(|path| expand_home_in_every_home(path.as_str()))
        .collect();
    let limits = SandboxLimits {
        pids_max: spec.limits.pids_max(),
        memory_max: spec.limits.memory_max().map(|size| size.bytes().to_string()),
        memory_high: spec.limits.memory_high().map(|size| size.bytes().to_string()),
        cpu_max: spec
            .limits
            .cpu_max()
            .map(|quota| format!("{} {}", quota.quota_us(), quota.period_us())),
        io_max: None,
    };
    SandboxConfig {
        mode: Some(match spec.filesystem.access {
            FsAccessMode::Dynamic => SandboxMode::Dynamic,
            FsAccessMode::Static => SandboxMode::Static,
        }),
        debug: Some(spec.process.debug),
        // Only `host` is an unrestricted uplink; an allowlist or a broker is
        // a restricted network, realized from the Linux lowering.
        allow_network: Some(spec.network == NetworkPolicy::Host),
        containers: Some(spec.nesting.containers),
        // Exposing /dev/kvm is for VM workloads: it implies them, as the
        // `[sandbox]` validation (`allow-kvm` requires `vm`) expects.
        vm: Some(spec.nesting.vms || spec.nesting.kvm),
        allow_kvm: Some(spec.nesting.kvm),
        tmpfs_size: Some(spec.filesystem.tmpfs_size.bytes().to_string()),
        rw_paths: path_strings(&spec.filesystem.rw_paths),
        overlay_paths: path_strings(&spec.filesystem.overlay_paths),
        blacklist_paths,
        mmap_exec_policy: Some(match spec.process.mmap_exec.policy {
            ah_domain_types::sandbox::MmapExecPolicy::Allow => {
                ah_config_types::sandbox::MmapExecPolicy::Allow
            }
            ah_domain_types::sandbox::MmapExecPolicy::DenyWithAllowlist => {
                ah_config_types::sandbox::MmapExecPolicy::DenyWithAllowlist
            }
            ah_domain_types::sandbox::MmapExecPolicy::Deny => {
                ah_config_types::sandbox::MmapExecPolicy::Deny
            }
        }),
        mmap_exec_allowlist: path_strings(&spec.process.mmap_exec.allowlist),
        allow_escape: Some(spec.escape == EscapePolicy::Allowed),
        limits: Some(limits),
        ..SandboxConfig::default()
    }
}

/// The refusal of a command on a platform where nothing confines `what`: exit
/// code 2 with [`NOT_ENFORCED_ID`], before anything runs.
#[must_use]
pub fn platform_sandbox_unavailable(what: &str, os: &str) -> SandboxSelectionRefused {
    SandboxSelectionRefused::one(SandboxResolutionError {
        kind: ResolutionErrorKind::InvalidValue { rule: None },
        key: Some("backend".into()),
        origin: None,
        profile: None,
        message: format!(
            "{NOT_ENFORCED_PREFIX}{what} cannot be confined on {os} yet, so nothing was run"
        ),
    })
}

/// Refuse a spec whose backend kind is not one of `supported`, naming the
/// `backend` field (`Sandbox-Spec.md` § Backend admission: a launch path that
/// cannot host a kind refuses it rather than run another).
///
/// # Errors
///
/// The spec's kind is not supported; `why` says by what.
pub fn refuse_other_kinds(
    spec: &SandboxSpec,
    supported: &[SandboxKind],
    why: &str,
) -> Result<(), SandboxSelectionRefused> {
    let kind = spec.backend.kind();
    if supported.contains(&kind) {
        return Ok(());
    }
    Err(SandboxSelectionRefused::one(SandboxResolutionError {
        kind: ResolutionErrorKind::InvalidValue { rule: None },
        key: Some("backend".into()),
        origin: None,
        profile: Some(spec.origin.profile.as_str().to_string()),
        message: format!("{NOT_ENFORCED_PREFIX}the {kind} kind is not available here: {why}"),
    }))
}

/// The refusal of a launch that asked for a sandbox where none can be applied:
/// exit code 2 with [`NOT_ENFORCED_ID`], naming `backend` and the profile.
///
/// A launch path that cannot give the sandbox it was asked for returns this
/// before it starts anything. It never warns and goes on, because the caller
/// would then believe the command is confined.
#[must_use]
pub fn sandbox_unavailable(profile: Option<&str>, why: &str) -> SandboxSelectionRefused {
    SandboxSelectionRefused::one(SandboxResolutionError {
        kind: ResolutionErrorKind::InvalidValue { rule: None },
        key: Some("backend".into()),
        origin: None,
        profile: profile.map(str::to_string),
        message: format!("{NOT_ENFORCED_PREFIX}{why}"),
    })
}

/// A configured path's leading `~` / `~/` against `$HOME` (`HostPath` keeps
/// paths as configured; expanding them is the lowering's job).
fn expand_home(path: &str) -> String {
    let home = || std::env::var("HOME").ok().filter(|home| !home.is_empty());
    if path == "~" {
        return home().unwrap_or_else(|| path.to_string());
    }
    match (path.strip_prefix("~/"), home()) {
        (Some(rest), Some(home)) => format!("{}/{rest}", home.trim_end_matches('/')),
        _ => path.to_string(),
    }
}

/// A configured path to hide, its leading `~` / `~/` expanded against every
/// home a sandbox hides in: `$HOME`, and the account's own home when that is
/// another directory (`ah_domain_types::agent_harbor_state::homes_to_hide_in`).
/// A path without `~` is returned as configured.
fn expand_home_in_every_home(path: &str) -> Vec<String> {
    let rest = if path == "~" {
        Some("")
    } else {
        path.strip_prefix("~/")
    };
    let Some(rest) = rest else {
        return vec![path.to_string()];
    };
    let account_home = ah_domain_types::agent_harbor_state::account_home();
    let homes = ah_domain_types::agent_harbor_state::homes_to_hide_in(
        &|key| std::env::var_os(key),
        account_home.as_deref(),
    );
    if homes.is_empty() {
        return vec![expand_home(path)];
    }
    homes
        .into_iter()
        .map(|home| {
            let home = home.to_string_lossy();
            if rest.is_empty() {
                home.into_owned()
            } else {
                format!("{}/{rest}", home.trim_end_matches('/'))
            }
        })
        .collect()
}

/// The sensitive-data set a resolution hid, as the request's default gives it.
pub fn sensitive_data_paths() -> Vec<PathBuf> {
    SandboxRequest::default().sensitive_data_paths
}

/// The configuration layers a launch resolves against, loaded for `repo`
/// (the launch's `--cwd`, or the current directory when `None`).
///
/// # Errors
///
/// The configuration cannot be loaded.
pub fn load_effective_config(repo: Option<&Path>) -> anyhow::Result<EffectiveConfig> {
    load_effective_config_with(repo, None)
}

/// [`load_effective_config`] with the global `--config` file layer.
///
/// The repository defaults to the current directory: `load_config` without
/// a repository loads no repository layer, and a launch's repository profiles
/// and `[sandbox]` keys apply wherever it runs in one.
///
/// # Errors
///
/// The configuration cannot be loaded.
pub fn load_effective_config_with(
    repo: Option<&Path>,
    cli_config: Option<&str>,
) -> anyhow::Result<EffectiveConfig> {
    let repo = match repo {
        Some(path) => Some(path.to_path_buf()),
        None => std::env::current_dir().ok(),
    }
    .map(|path| path.to_string_lossy().into_owned());
    Ok(crate::config::load_config(repo.as_deref(), cli_config, None)?.effective)
}

#[cfg(test)]
#[path = "sandbox_selection_tests.rs"]
mod tests;
