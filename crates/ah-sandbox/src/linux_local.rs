// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Linux `local` lowering: an admitted [`SandboxSpec`] turned into what
//! the native namespace sandbox (sandbox-core) is configured with
//! (`specs/Sandboxing/Sandbox-Spec.md` § "Backend admission": the lowering
//! lives beside the backend, not in `ah-cli`).
//!
//! [`LinuxLocalLowering`] is plain data, built by
//! [`crate::spec_admission::admit_on_linux_host`] once the spec is admitted.
//! On Linux it also renders the sandbox-core pieces every Linux `local` launch
//! path applies (`ah sandbox`, `ah agent start`), so a field means the same
//! thing on each:
//!
//! - [`LinuxLocalLowering::host_view_hidden_paths`]: the host entries the
//!   `host_view` hides, beside the workspace and what the launch must keep;
//! - [`LinuxLocalLowering::egress`]: the uplink, host allowlist and address
//!   ranges of the `network` policy;
//! - [`LinuxLocalLowering::cgroup_config`]: the cgroup v2 limits;
//! - [`LinuxLocalLowering::session_sandbox_config`]: a session sandbox's
//!   configuration (`sandbox_core::SessionSandboxConfig`).

use std::net::IpAddr;
use std::path::PathBuf;

use ah_domain_types::sandbox::{
    EscapePolicy, FsAccessMode, HostPath, HostView, MmapExecPolicy, NetworkPolicy, SandboxSpec,
};

/// The host paths a `host_view = none` sandbox can read besides its
/// workspace and scratch area: the program runtime alone (the system's
/// binaries and shared libraries, the Nix store on NixOS), so a program can
/// start at all. No `/etc`, no `/run` beyond the system profile link, no
/// home directory. `system` adds the rest of the system runtime read view
/// (`sandbox_core::DEFAULT_SESSION_READABLE_PATHS`).
pub const HOST_VIEW_NONE_READABLE_PATHS: &[&str] = &[
    "/nix/store",
    "/run/current-system",
    "/usr",
    "/bin",
    "/sbin",
    "/lib",
    "/lib64",
];

/// A `network` policy as the Linux sandbox realizes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinuxNetwork {
    /// `none`: a private network namespace with loopback only.
    Loopback,
    /// `host`: an unrestricted uplink.
    Host,
    /// `allowlist`: an uplink behind the deny-by-default egress firewall
    /// that admits the hosts (exact names and `*.` wildcards, through the
    /// in-netns filtering resolver) and the address ranges.
    Allowlist {
        /// Host patterns, lowercase.
        hosts: Vec<String>,
        /// Address ranges (address, prefix length).
        networks: Vec<(IpAddr, u8)>,
    },
    /// `brokered`: no direct egress; a host becomes reachable only through
    /// a grant of the session's egress broker, over the resolver control
    /// channel. A launch with no broker has no route out at all.
    Brokered,
}

/// The cgroup v2 limits of the sandbox.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LinuxLimits {
    /// `pids.max`.
    pub pids_max: Option<u32>,
    /// `memory.max`, bytes.
    pub memory_max: Option<u64>,
    /// `memory.high`, bytes.
    pub memory_high: Option<u64>,
    /// `cpu.max`: (quota, period) in microseconds.
    pub cpu_max: Option<(u64, u64)>,
}

/// An admitted spec lowered onto the Linux `local` sandbox. See the
/// [module documentation](self).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinuxLocalLowering {
    /// `filesystem.access = static`: the host tree sealed read-only.
    pub static_mode: bool,
    /// How much of the host tree is visible.
    pub host_view: HostView,
    /// The egress policy.
    pub network: LinuxNetwork,
    /// Writable paths (`~` expanded against `$HOME`).
    pub rw_paths: Vec<PathBuf>,
    /// Copy-on-write overlay paths.
    pub overlay_paths: Vec<PathBuf>,
    /// The hidden paths the profile or the user asked for.
    pub blacklist_paths: Vec<PathBuf>,
    /// Agent Harbor's own state, which the resolver appended to the hidden
    /// paths; the sandbox hides it itself in every posture.
    pub sensitive_paths: Vec<PathBuf>,
    /// The private `/tmp` size, bytes.
    pub tmpfs_size_bytes: u64,
    /// The cgroup limits.
    pub limits: LinuxLimits,
    /// `process.debug` (ptrace).
    pub debug: bool,
    /// `nesting.containers`.
    pub containers: bool,
    /// `nesting.vms`.
    pub vms: bool,
    /// `nesting.kvm`.
    pub kvm: bool,
    /// `escape = allowed`.
    pub allow_escape: bool,
    /// `process.mmap_exec.policy`.
    pub mmap_exec_policy: MmapExecPolicy,
    /// `process.mmap_exec.allowlist`.
    pub mmap_exec_allowlist: Vec<PathBuf>,
}

impl LinuxLocalLowering {
    /// Lower an admitted `spec`. `sensitive` is what the resolver appended to
    /// `filesystem.hidden_paths` (the request's `sensitive_data_paths`): it is
    /// kept out of [`Self::blacklist_paths`] and carried as
    /// [`Self::sensitive_paths`].
    ///
    /// Only [`crate::spec_admission::admit_on_linux_host`] calls this, after
    /// every field passed admission; `limits.io_max` and `confinement` are
    /// therefore absent or witnessed, and carry nothing to lower here.
    pub(crate) fn lower(spec: &SandboxSpec, sensitive: &[PathBuf]) -> Self {
        let paths = |list: &[HostPath]| -> Vec<PathBuf> {
            list.iter().map(|path| expand_home(path.as_str())).collect()
        };
        let is_sensitive =
            |path: &HostPath| sensitive.iter().any(|s| s.as_os_str() == path.as_str());
        let network = match &spec.network {
            NetworkPolicy::None => LinuxNetwork::Loopback,
            NetworkPolicy::Host => LinuxNetwork::Host,
            NetworkPolicy::Brokered => LinuxNetwork::Brokered,
            NetworkPolicy::Allowlist(list) => LinuxNetwork::Allowlist {
                hosts: list.hosts().iter().map(|host| host.as_str().to_string()).collect(),
                networks: list
                    .cidrs()
                    .iter()
                    .map(|cidr| (cidr.address(), cidr.prefix_len()))
                    .collect(),
            },
        };
        Self {
            static_mode: spec.filesystem.access == FsAccessMode::Static,
            host_view: spec.filesystem.host_view,
            network,
            rw_paths: paths(&spec.filesystem.rw_paths),
            overlay_paths: paths(&spec.filesystem.overlay_paths),
            blacklist_paths: spec
                .filesystem
                .hidden_paths
                .iter()
                .filter(|path| !is_sensitive(path))
                .flat_map(|path| expand_home_in_every_home(path.as_str()))
                .collect(),
            sensitive_paths: sensitive.to_vec(),
            tmpfs_size_bytes: spec.filesystem.tmpfs_size.bytes(),
            limits: LinuxLimits {
                pids_max: spec.limits.pids_max(),
                memory_max: spec.limits.memory_max().map(|size| size.bytes()),
                memory_high: spec.limits.memory_high().map(|size| size.bytes()),
                cpu_max: spec.limits.cpu_max().map(|quota| (quota.quota_us(), quota.period_us())),
            },
            debug: spec.process.debug,
            containers: spec.nesting.containers,
            vms: spec.nesting.vms,
            kvm: spec.nesting.kvm,
            allow_escape: spec.escape == EscapePolicy::Allowed,
            mmap_exec_policy: spec.process.mmap_exec.policy,
            mmap_exec_allowlist: paths(&spec.process.mmap_exec.allowlist),
        }
    }

    /// Whether the egress policy gives the sandbox an unrestricted uplink
    /// (`network = host`). Every other policy is restricted: no uplink, or
    /// one behind the deny-by-default firewall.
    pub fn unrestricted_network(&self) -> bool {
        self.network == LinuxNetwork::Host
    }

    /// The host-name allowlist of an `allowlist` policy (empty otherwise).
    pub fn allowlist_hosts(&self) -> &[String] {
        match &self.network {
            LinuxNetwork::Allowlist { hosts, .. } => hosts,
            _ => &[],
        }
    }

    /// The host paths the sandbox can read, besides what the launch keeps
    /// (its workspace, its writable paths): `None` for `host_view = full`
    /// (the whole host tree).
    pub fn readable_view(&self) -> Option<Vec<PathBuf>> {
        let list: &[&str] = match self.host_view {
            HostView::Full => return None,
            HostView::System => SYSTEM_READABLE_PATHS,
            HostView::None => HOST_VIEW_NONE_READABLE_PATHS,
        };
        Some(list.iter().map(PathBuf::from).collect())
    }
}

/// The system runtime read view of `host_view = system`.
#[cfg(target_os = "linux")]
const SYSTEM_READABLE_PATHS: &[&str] = sandbox_core::DEFAULT_SESSION_READABLE_PATHS;
/// The system runtime read view of `host_view = system` (the list of
/// `sandbox_core::DEFAULT_SESSION_READABLE_PATHS`, which builds on Linux only).
#[cfg(not(target_os = "linux"))]
const SYSTEM_READABLE_PATHS: &[&str] = &[
    "/nix",
    "/run/current-system",
    "/run/wrappers",
    "/usr",
    "/lib",
    "/lib64",
    "/bin",
    "/sbin",
    "/etc",
];

/// A configured path's leading `~` / `~/` against `$HOME` (`HostPath` keeps
/// paths as configured; expanding them is the lowering's job).
fn expand_home(path: &str) -> PathBuf {
    let home = || std::env::var("HOME").ok().filter(|home| !home.is_empty());
    if path == "~" {
        return PathBuf::from(home().unwrap_or_else(|| path.to_string()));
    }
    match (path.strip_prefix("~/"), home()) {
        (Some(rest), Some(home)) => PathBuf::from(format!("{}/{rest}", home.trim_end_matches('/'))),
        _ => PathBuf::from(path),
    }
}

/// A configured path to hide, its leading `~` / `~/` expanded against every
/// home a sandbox hides in: `$HOME`, and the account's own home when that is
/// another directory (`ah_domain_types::agent_harbor_state::homes_to_hide_in`).
/// A process started with a `HOME` of its own would otherwise hide only the
/// copy under that `HOME`. A path without `~` is returned as configured.
fn expand_home_in_every_home(path: &str) -> Vec<PathBuf> {
    let rest = if path == "~" {
        Some("")
    } else {
        path.strip_prefix("~/")
    };
    let Some(rest) = rest else {
        return vec![PathBuf::from(path)];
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
            if rest.is_empty() {
                home
            } else {
                home.join(rest)
            }
        })
        .collect()
}

/// The egress settings of one launch: what the process configuration's
/// uplink and allowlists are set to.
#[cfg(target_os = "linux")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinuxEgress {
    /// Give the network namespace a slirp4netns uplink
    /// (`ProcessConfig::allow_internet`).
    pub allow_internet: bool,
    /// The deny-by-default host allowlist
    /// (`ProcessConfig::egress_allowlist_hosts`).
    pub hosts: Vec<String>,
    /// The address ranges the firewall admits
    /// (`sandbox_core::Sandbox::with_egress_allowlist_networks`).
    pub networks: Vec<sandbox_core::EgressNetwork>,
}

#[cfg(target_os = "linux")]
impl LinuxLocalLowering {
    /// The host entries to hide so that only the readable view and `keep`
    /// stay visible (`sandbox_core::hidden_outside_readable`); empty for
    /// `host_view = full`. `keep` is what the launch itself needs: the
    /// workspace, the writable and overlay paths (added here), and the
    /// launch's endpoint directories. The sandbox's own `/proc`, `/dev` and
    /// `/tmp` always stay.
    ///
    /// # Errors
    ///
    /// A directory on the way to a kept path cannot be listed.
    pub fn host_view_hidden_paths(&self, keep: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
        let Some(mut readable) = self.readable_view() else {
            return Ok(Vec::new());
        };
        // A path that leads through a link keeps the place it leads to: the
        // sandbox makes a link in its own `/tmp` again, and the link needs it.
        for kept in keep.iter().chain(&self.rw_paths).chain(&self.overlay_paths) {
            readable.push(kept.clone());
            readable.extend(kept.canonicalize().ok().filter(|place| place != kept));
        }
        sandbox_core::hidden_outside_readable(&readable).map_err(|error| error.to_string())
    }

    /// The egress settings of the `network` policy. `broker_channel` says
    /// whether the launch wires its egress broker's resolver control channel
    /// (`ProcessConfig::resolver_control_fd`): a `brokered` sandbox gets an
    /// uplink only then, behind the deny-by-default resolver the grants
    /// widen; without a broker it has none. An `allowlist` that admits
    /// nothing (no host pattern, no address range) gets no uplink either:
    /// sandbox-core installs its deny-by-default egress firewall only for a
    /// non-empty host or address list, so an uplink with neither would be
    /// unrestricted.
    ///
    /// # Errors
    ///
    /// An address range sandbox-core does not accept (the domain type
    /// already validates them, so this does not happen for a parsed spec).
    pub fn egress(&self, broker_channel: bool) -> Result<LinuxEgress, String> {
        Ok(match &self.network {
            LinuxNetwork::Loopback => LinuxEgress {
                allow_internet: false,
                hosts: Vec::new(),
                networks: Vec::new(),
            },
            LinuxNetwork::Host => LinuxEgress {
                allow_internet: true,
                hosts: Vec::new(),
                networks: Vec::new(),
            },
            LinuxNetwork::Allowlist { hosts, networks } => LinuxEgress {
                // Fail closed: an empty allowlist reaches what `none` does.
                allow_internet: !hosts.is_empty() || !networks.is_empty(),
                hosts: hosts.clone(),
                networks: networks
                    .iter()
                    .map(|(addr, prefix)| {
                        sandbox_core::EgressNetwork::new(*addr, *prefix)
                            .map_err(|error| error.to_string())
                    })
                    .collect::<Result<_, _>>()?,
            },
            LinuxNetwork::Brokered => LinuxEgress {
                allow_internet: broker_channel,
                hosts: Vec::new(),
                networks: Vec::new(),
            },
        })
    }

    /// The cgroup v2 configuration of the limits, under the delegated
    /// `cgroup_root`. A memory limit also sets `memory.swap.max` to zero:
    /// otherwise anonymous memory is swapped out below `memory.max` and evades
    /// the cap.
    pub fn cgroup_config(&self, cgroup_root: PathBuf) -> sandbox_core::CgroupConfig {
        let limits = &self.limits;
        sandbox_core::CgroupConfig {
            cgroup_root,
            pids: sandbox_core::PidLimits {
                max: limits.pids_max.map(u64::from),
            },
            memory: sandbox_core::MemoryLimits {
                high: limits.memory_high,
                max: limits.memory_max,
                swap_max: (limits.memory_high.is_some() || limits.memory_max.is_some())
                    .then_some(0),
            },
            cpu: sandbox_core::CpuLimits {
                max: limits.cpu_max.map(|(quota, period)| format!("{quota} {period}")),
            },
        }
    }

    /// The configuration of a session sandbox
    /// ([`sandbox_core::SessionSandbox`]) with `workspace` as its first
    /// writable path.
    ///
    /// # Errors
    ///
    /// A session sandbox has no egress uplink: an `allowlist` or `brokered`
    /// policy is refused, naming `network`. Overlay paths are refused too,
    /// naming `filesystem.overlay_paths`: a session sandbox has none.
    pub fn session_sandbox_config(
        &self,
        workspace: PathBuf,
    ) -> Result<sandbox_core::SessionSandboxConfig, crate::spec_admission::Refusal> {
        let refuse = |field: &str, reason: &str| crate::spec_admission::Refusal {
            backend: ah_domain_types::sandbox::SandboxKind::Local,
            field: field.to_string(),
            reason: reason.to_string(),
        };
        let network = match &self.network {
            LinuxNetwork::Loopback => sandbox_core::SessionNetwork::Isolated {
                resolvable_hosts: Vec::new(),
            },
            LinuxNetwork::Host => sandbox_core::SessionNetwork::Host,
            LinuxNetwork::Allowlist { .. } | LinuxNetwork::Brokered => {
                return Err(refuse(
                    "network",
                    "a session sandbox has no egress uplink to restrict",
                ));
            }
        };
        if !self.overlay_paths.is_empty() {
            return Err(refuse(
                "filesystem.overlay_paths",
                "a session sandbox has no overlay paths",
            ));
        }
        let mut writable_paths = vec![workspace];
        writable_paths.extend(self.rw_paths.iter().cloned());
        let mut hidden_paths = self.blacklist_paths.clone();
        hidden_paths.extend(self.sensitive_paths.iter().cloned());
        Ok(sandbox_core::SessionSandboxConfig {
            writable_paths,
            readable_paths: self.readable_view().unwrap_or_else(|| vec![PathBuf::from("/")]),
            hidden_paths,
            network,
        })
    }
}
