# Sandbox Spec: the Resolved Sandbox Domain Type

> **Status:** ☐ Planned — designed by the [Sandbox Profiles](../Sandbox-Profiles.md)
> initiative, tracked in
> [2026-09-29-Sandbox-Profiles.milestones.org](../../milestones/2026-09-29-Sandbox-Profiles.milestones.org)
> (SBP-M1, SBP-M3, SBP-M4).

## Overview

A **sandbox spec** (`SandboxSpec`) is the fully resolved, validated description
of how one execution is isolated. Every launch surface reduces its inputs (CLI
flags, environment, layered configuration, a selected
[sandbox profile](Sandbox-Profile-Catalog.md), the security policy floor) to one
`SandboxSpec` at the edge. Sandbox backends and the execution core consume only
`SandboxSpec`. They never see configuration keys, layers, flags or profile names.

Serves: SBP-AREQ4, SBP-AREQ5 ([Sandbox-Profiles.md § Authoritative Requirements](../Sandbox-Profiles.md#authoritative-requirements-statusproposed)).

## The type

`SandboxSpec` lives in `ah-domain-types` (module `sandbox`), a crate with no
dependency on the configuration system. Every field is parsed and validated, so
a `SandboxSpec` that exists is well formed. Unparsed size strings, kind strings
and unvalidated host names never reach a backend.

```rust
pub struct SandboxSpec {
    /// Which profile produced this spec and the digest of its normalized
    /// revision, for audit and for revision pinning (see the catalog spec).
    pub origin: SpecOrigin,               // { profile: ProfileName, revision: Digest }
    pub backend: SandboxBackend,
    pub filesystem: FilesystemPolicy,
    pub network: NetworkPolicy,
    pub nesting: NestingPolicy,           // containers, vms, kvm: bools
    pub process: ProcessPolicy,           // debug (ptrace), seccomp, mmap-exec policy
    pub escape: EscapePolicy,             // Allowed | Denied
    pub limits: ResourceLimits,
    pub confinement: Option<ConfinementProfile>,
}

pub enum SandboxBackend {
    Disabled,                              // policy-gated; runs on the host
    Local,                                 // the platform's native sandbox
    Devcontainer { image: Option<ImageRef> },
    Vm { orchestrator: VmOrchestrator, guest_os: GuestOs, image: Option<ImageRef> },
}

pub struct FilesystemPolicy {
    pub access: FsAccessMode,              // Dynamic | Static
    pub host_view: HostView,               // Full | System | None
    pub rw_paths: Vec<HostPath>,
    pub overlay_paths: Vec<HostPath>,
    pub hidden_paths: Vec<HostPath>,       // config key: blacklist-paths
    pub tmpfs_size: ByteSize,
}

pub enum NetworkPolicy {
    None,                                  // loopback only
    Allowlist(EgressAllowlist),            // host patterns + CIDRs, validated
    Brokered,                              // only through the egress broker
    Host,                                  // unrestricted egress
}

pub struct ResourceLimits {
    pub pids_max: Option<u32>,
    pub memory_max: Option<ByteSize>,
    pub memory_high: Option<ByteSize>,
    pub cpu_max: Option<CpuQuota>,         // { quota_us: u64, period_us: u64 }
    pub io_max: Vec<IoThrottle>,           // device (major, minor) + read/write bytes and IOPS per second
}

pub enum ConfinementProfile {
    ThirdPartyNativeMinimal { version: ProfileVersion },
}
```

`HostView` names how much of the host tree is visible besides the workspace:

| Value    | Visible                                                                                                                                                                                                 |
| -------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `full`   | The host tree, read-only (`static`) or approval-gated (`dynamic`).                                                                                                                                      |
| `system` | The system runtime read view only (`sandbox_core::DEFAULT_SESSION_READABLE_PATHS`).                                                                                                                     |
| `none`   | The workspace and a fresh scratch area only. This realizes the third-party "scratch-only filesystem" and [Delegated-Agent-Layer § Sandbox profile](../Delegated-Agent-Layer.md#sandbox-profile) item 3. |

Validation rules, each a typed parse error naming the offending key:

- Host patterns are RFC 1123 host names
  (<https://www.rfc-editor.org/rfc/rfc1123#page-13>) with an optional single
  leading `*.` label. CIDRs follow RFC 4632
  (<https://www.rfc-editor.org/rfc/rfc4632>). Validation reuses sandbox-core's
  host-name validator, so a host name means the same thing everywhere.
- `ByteSize` accepts the `k`/`m`/`g` suffixes already documented for
  `sandbox.limits`. `CpuQuota` requires `0 < quota_us` and `0 < period_us`.
- `memory_high <= memory_max` when both are set.
- Backend-specific fields (`image`, `orchestrator`, `guest_os`) are accepted only
  for the backend that uses them.

## Reduction at the edge

One function produces a `SandboxSpec`. It lives in `ah-config-types`, next to
the [policy floor](../../crates/ah-config-types/src/policy_floor.rs), because it
is the only code that needs both configuration types and domain types:

```rust
pub fn resolve_sandbox_spec(
    request: &SandboxRequest,        // selection + per-invocation overrides, from flags/env
    config: &EffectiveConfig,        // merged layers, with provenance
    catalog: &SandboxProfileCatalog, // built-ins + configured profiles
) -> Result<SandboxSpec, SandboxResolutionError>;
```

The steps, in order:

1. **Select.** The profile name comes from the request (`--sandbox-profile`,
   `--sandbox[=NAME]`, `--no-sandbox` ≡ `disabled`), then `AH_SANDBOX_PROFILE`,
   then `sandbox.profile` from the merged configuration, then the built-in
   `local` profile. The default is the same on every command, so running
   unsandboxed always takes an explicit `--no-sandbox` or `disabled`.
2. **Look up.** The catalog returns the profile's merged definition
   ([catalog § Resolution](Sandbox-Profile-Catalog.md#resolution)). An unknown
   name is an error listing the names that do resolve in this scope.
3. **Override.** Explicit `[sandbox]` keys and override flags apply over the
   profile under its `overrides` policy (`any` or `tighten-only`). A widening
   override of a `tighten-only` profile is an error that names the key, the
   layer and the profile.
4. **Floor.** The
   [monotonic policy floor](../Configuration.md#security-critical-keys-and-the-monotonic-policy-floor)
   applies, unchanged.
   Under a third-party grant it pins `sandbox.profile` to
   `third_party_native_minimal_v1`.
5. **Parse.** The result is parsed into `SandboxSpec`, or the reduction fails
   with every validation error, each naming its key and layer.

`SandboxResolutionError` is a structured value (key, layer or flag, reason),
rendered by the CLI as exit code `2` and by REST as a typed 4xx body. Nothing is
silently dropped or defaulted past this point.

Serves: SBP-AREQ1, SBP-AREQ4, SBP-AREQ5.

## Backend admission

Each backend implements `fn admit(&SandboxSpec) -> Result<Admitted, Refusal>`
before launching. A backend that cannot enforce a field the spec sets refuses
and names the field. It never ignores the field. This is what makes "the same
spec behaves the same on every command" hold across backends of differing
capability.

| Field                     | Linux `local`   | macOS `local` | Windows `local` | `devcontainer` | `vm`      |
| ------------------------- | --------------- | ------------- | --------------- | -------------- | --------- |
| `filesystem` path classes | ✓               | ✓             | ✓               | ☐ measure      | ☐ measure |
| `filesystem.host_view`    | ✓               | ☐ measure     | ☐ measure       | ☐ measure      | ☐ measure |
| `network: Allowlist`      | ✓ dns+nft       | ☐ measure     | ☐ measure       | ☐ measure      | ☐ measure |
| `network: Brokered`       | ✓ egress broker | ☐ measure     | ☐ measure       | ☐ measure      | ☐ measure |
| `limits`                  | ✓ cgroups v2    | ☐ measure     | ✓ Job Objects   | ☐ measure      | ☐ measure |
| `confinement`             | ✓ (gated)       | refused       | refused         | refused        | refused   |

"☐ measure" cells are filled in by SBP-M4 (Linux hosts, devcontainer, vm),
SBP-M5 (macOS) and SBP-M6 (Windows), each from an end-to-end test that observes
the enforcement from inside the sandbox. Until a cell is measured, that backend
refuses a spec that sets the field to a non-default value. The Linux `local`
column is realized by sandbox-core
([Local-Sandboxing-on-Linux](Local-Sandboxing-on-Linux.md)) and the
allowlist by its DNS-filter + nftables egress path
([Egress-Broker](Egress-Broker.md)). The path-class row (`rw_paths`,
`overlay_paths`, `hidden_paths`) is the contract
[`sandbox_path_classes.rs`](../../crates/ah-cli/tests/sandbox_path_classes.rs)
already verifies on all three platforms. `confinement` is admitted only with a
`NativeRoutingWitness` from the grant router
([Sandbox-Profiles § Conformance artifact](../Sandbox-Profiles.md#conformance-artifact-format-sandboxconformanceartifact)).

The lowering from `SandboxSpec` to each backend's native configuration
(`sandbox_core::SessionSandboxConfig`, the Seatbelt profile, the AppContainer
and Job Object settings, the devcontainer and VM launch requests) lives in a
library crate beside that backend, not in `ah-cli`.

## Crossing process boundaries

A resolved spec is resolved **once**. When one process launches another (for
example, `ah-core` launching `ah agent start` for a task), the parent passes the
serialized spec, and the child does not re-resolve it:

- Serialization is JSON with a `schema_version`. The digest is SHA-256 over the
  RFC 8785 canonical form (<https://www.rfc-editor.org/rfc/rfc8785>).
- The parent writes it to a file inside the session directory and passes the
  hidden flag `--resolved-sandbox-spec <PATH>`. That flag conflicts with every
  selection and override flag, so a child cannot receive two descriptions.
- The session record stores the spec and its digest. Audit and
  `ah session show` report what a session actually ran under.

## Dependency boundary

Serves: SBP-AREQ5.

- The sandbox crates (`sandbox-*`, `ah-sandbox*`, `sandbox-third-party-profile`)
  and `ah-domain-types` have **no transitive dependency** on `config-core` or
  `ah-config-types`.
- The execution crates (`ah-core`, `ah-delegated-agent-session`,
  `ah-devcontainer`, `ah-vm`) do not **use** configuration types for sandbox
  decisions. Their only sandbox input is `SandboxSpec`.
- A workspace test enforces both rules from `cargo metadata`.

Today `ah-sandbox` declares an unused `ah-core` dependency, which reaches
`config-core` through `browser-credentials-migration` → `ah-credentials`. SBP-M1
removes it.

## Out of scope

The following are separate launch settings, owned by their own specs, and are
not fields of `SandboxSpec`:

- filesystem snapshot provider and working-copy mode
  ([FS-Snapshots-Overview](../FS-Snapshots/FS-Snapshots-Overview.md));
- sudo-broker settings ([Sudo-Broker](Sudo-Broker.md));
- AgentHarborFS branch attachment.

## Implementation

☐ Not implemented. Today's sandbox inputs are strings and per-command flag
structs: `sandbox_type: String` in
[`common_agent_flags.rs`](../../crates/ah-cli/src/common_agent_flags.rs) and
[`agent/start.rs`](../../crates/ah-cli/src/agent/start.rs), `SandboxRunArgs` and
`SandboxArgs` in [`sandbox.rs`](../../crates/ah-cli/src/sandbox.rs), and the
`sandbox_profile` string forwarded by
[`agent_executor.rs`](../../crates/ah-core/src/agent_executor.rs).

## Key Integration Tests

☐ Planned. See the Verification sections of SBP-M1, SBP-M3 and SBP-M4.
