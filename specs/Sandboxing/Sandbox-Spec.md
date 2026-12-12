# Sandbox Spec: the Resolved Sandbox Domain Type

> **Status:** 🚧 In progress (the type: SBP-M1; every command reduces through it: SBP-M3) — designed by the [Sandbox Profiles](../Sandbox-Profiles.md)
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

Serves: SBP-AREQ4, SBP-AREQ5 ([Sandbox-Profiles.md § Authoritative Requirements](../Sandbox-Profiles.md#authoritative-requirements)).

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
    pub process: ProcessPolicy,           // debug (ptrace), mmap-exec policy and allowlist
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

pub struct ResourceLimits {               // private fields; ResourceLimits::new enforces memory_high <= memory_max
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

| Value    | Visible                                                                                                                                                                                                                              |
| -------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `full`   | The host tree, read-only (`static`) or approval-gated (`dynamic`).                                                                                                                                                                   |
| `system` | The system runtime read view only (`sandbox_core::DEFAULT_SESSION_READABLE_PATHS`).                                                                                                                                                  |
| `none`   | The [workspace](#workspace-write-boundary) and a fresh scratch area only. This realizes the third-party "scratch-only filesystem" and [Delegated-Agent-Layer § Sandbox profile](../Delegated-Agent-Layer.md#sandbox-profile) item 3. |

Validation rules, each a typed parse error naming the offending key:

- Host patterns are RFC 1123 host names
  (<https://www.rfc-editor.org/rfc/rfc1123#page-13>) with an optional single
  leading `*.` label. CIDRs follow RFC 4632
  (<https://www.rfc-editor.org/rfc/rfc4632>). Validation applies sandbox-core's
  host-name rules (`validate_hostname`), restated in `ah-domain-types` so that
  crate needs no sandbox-core dependency, and its tests replay sandbox-core's
  accept/reject table, so a host name means the same thing everywhere.
- `ByteSize` accepts the `k`/`m`/`g` suffixes already documented for
  `sandbox.limits`. `CpuQuota` requires `0 < quota_us` and `0 < period_us`.
- `memory_high <= memory_max` when both are set.
- Backend-specific fields (`image`, `orchestrator`, `guest_os`) are accepted only
  for the backend that uses them.

Seccomp-based dynamic file access is `filesystem.access = dynamic`; it is not a
separate `ProcessPolicy` switch. Host patterns are stored lowercase, and an
allowlist's hosts and CIDRs are sorted and de-duplicated, so equal allowlists
are equal values and have equal digests. A CIDR's host bits must be zero.
`limits.io-max` in configuration is one or more cgroup v2 `io.max` lines
(a device `MAJ:MIN` followed by `key=value` limits, a value of `max` meaning
unlimited) separated by newlines or `;`.

The JSON form (`schema_version` 1) uses `snake_case` keys and the configuration
spellings for enumerated values (`deny-with-allowlist`, `devcontainer`). Sizes
are written as byte counts and capped at 2^53 − 1, so every integer in the
document has an exact RFC 8785 form. Parsing the JSON form re-validates every
field and reports every error, each naming its field as a dotted path
(`limits.memory_high`, `network.hosts.2`).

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
   `third_party_native_minimal_v1`. The floor's `sandbox.profile` row is
   evaluated during step 1, since it decides the selection; every other
   `sandbox.*` row sees the selected profile's own value attributed to the
   layer that set it, then the overrides
   ([catalog § Resolution](Sandbox-Profile-Catalog.md#resolution)).
5. **Parse.** Resource keys that nothing set (`tmpfs-size`, `limits.*`) are
   resolved against the request's host by the
   [host-relative resource defaults](../Configuration.md#host-relative-resource-defaults),
   the same function the pre-resolver launch paths use. The result is parsed
   into `SandboxSpec`, or the reduction fails with every validation error,
   each naming its key and layer. A profile's revision therefore does not
   depend on the host; the spec, which records what a session ran under, does.
6. **Hide Agent Harbor's state.** The request's `sensitive_data_paths` (by
   default the running host's set from
   [`ah_domain_types::agent_harbor_state`](../../crates/ah-domain-types/src/agent_harbor_state.rs):
   the daemon and CLI databases, key files, `recordings/` and the credential
   vault) are appended to `filesystem.hidden_paths`. This is not a profile
   field, so no definition, layer or flag can remove it
   ([Sensitive-Data-Sources.md § Session availability](../Sensitive-Data-Sources.md#session-availability-three-conditions-all-required)).
   A path that cannot be expressed as a `HostPath` fails the reduction.

`EffectiveConfig` is the ordered list of layer documents (after pins), each
tagged with its scope, trust tier and file or database fragment;
`config-core` builds it from a resolution (`Resolved::sandbox_effective_config`).
`SandboxRequest` carries the selection flag, the override flags (each a profile
field key, value and flag spelling), the session policy (whether a
third-party grant is in force) and the capacity of the host the sandbox runs on
(`SandboxHostCapacity::detect()` on the launching host; its default is an
unknown host, which gets the bounded fallbacks).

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
- The parent writes it to a file inside the session directory
  (`{base}/recordings/{session_id}/sandbox-spec.json`, owner-only) and passes
  the hidden flag `--resolved-sandbox-spec <PATH>`. That flag conflicts with
  every selection and override flag, so a child cannot receive two
  descriptions. The child re-validates the file (`SandboxSpec::from_json_str`)
  and does not consult its own flags, environment or configuration for the
  sandbox: an `AH_SANDBOX_*` variable it inherited is the parent's, which the
  parent already reduced.
- The session record stores the spec and its digest: the session row's
  runtime configuration carries `sandboxSpec` (the canonical JSON object) and
  `sandboxSpecDigest`, written by `ah agent start` once its spec is known, so
  audit can report what a session actually ran under. ☐ `ah session show` does
  not display them yet (the REST session projection carries no field for them).
- A command that re-executes its own argv (a direct launcher's recorder child,
  a detached run) hands over the argv, not the spec: the child resolves the
  same flags against the same configuration again. Moving those hand-overs onto
  `--resolved-sandbox-spec` is open work; `ah-core` (`ah task create`) does
  pass the spec.

## Dependency boundary

Serves: SBP-AREQ5.

- The sandbox crates (`sandbox-*`, `ah-sandbox*`, `sandbox-third-party-profile`)
  and `ah-domain-types` have **no transitive dependency** on `config-core` or
  `ah-config-types`.
- The execution crates (`ah-core`, `ah-delegated-agent-session`,
  `ah-devcontainer`, `ah-vm`) do not **use** configuration types for sandbox
  decisions. Their only sandbox input is `SandboxSpec`.
- A workspace test enforces the first rule from `cargo metadata`. The second is
  about use, not linkage (`ah-core` depends on `config-core` for other
  reasons), so `cargo metadata` cannot show it; it holds once the launch paths
  consume `SandboxSpec` (SBP-M3, SBP-M7) and is verified there.

The sandbox crates are the workspace members under `crates/` named `sandbox-*` or
`ah-sandbox*`; harnesses outside `crates/` (such as `tests/sandbox-integration`)
are not. The test walks normal and build dependencies for every target platform;
dev-dependencies are not linked into what a backend ships.

Until SBP-M1, `ah-sandbox` declared an unused `ah-core` dependency, which reaches
`config-core` directly (and also through `browser-credentials-migration` →
`ah-credentials`). SBP-M1 removed it, and renamed `ah_sandbox::SandboxConfig`
(a single exec request) to `SandboxExecRequest`, so the name `SandboxConfig`
stays with the configuration type.

## Out of scope

The following are separate launch settings, owned by their own specs, and are
not fields of `SandboxSpec`:

- filesystem snapshot provider and working-copy mode
  ([FS-Snapshots-Overview](../FS-Snapshots/FS-Snapshots-Overview.md));
- sudo-broker settings ([Sudo-Broker](Sudo-Broker.md));
- AgentHarborFS branch attachment.

## Implementation

🚧 The type and the reduction at the edge are implemented, and every launching
command reduces through it (SBP-M3); backend admission is not (SBP-M4..M6).

- [`crates/ah-domain-types/src/sandbox.rs`](../../crates/ah-domain-types/src/sandbox.rs):
  `SandboxSpec` and its parts, the parsing constructors (`ByteSize`,
  `CpuQuota`, `HostPattern`, `Cidr`, `EgressAllowlist`, `IoThrottle`, …), the
  versioned JSON form and `SandboxSpec::digest` (SBP-M1).
- [`crates/ah-domain-types/src/canonical_json.rs`](../../crates/ah-domain-types/src/canonical_json.rs):
  RFC 8785 canonicalization.
- [`crates/ah-domain-types/tests/dependency_boundary.rs`](../../crates/ah-domain-types/tests/dependency_boundary.rs):
  the dependency-boundary test.

- [`crates/ah-cli/src/sandbox_selection.rs`](../../crates/ah-cli/src/sandbox_selection.rs):
  the shared selection and override clap groups every launching command
  flattens, the `AH_SANDBOX_*` mapping, `--print-sandbox-spec`, reading and
  writing `--resolved-sandbox-spec`, and the bridge that lowers a spec onto the
  `[sandbox]` settings today's launch paths consume
  (`lower_to_sandbox_config`, which refuses each field none of them enforces
  with `sandbox_field_not_enforced`) until SBP-M4 moves lowering beside each
  backend.
- [`crates/ah-core/src/agent_executor.rs`](../../crates/ah-core/src/agent_executor.rs):
  `TaskLaunchParams::sandbox_spec` is written to the session directory and
  handed to the agent process with `--resolved-sandbox-spec`.
- [`crates/ah-cli/src/run_sessions.rs`](../../crates/ah-cli/src/run_sessions.rs):
  `RunSessions::record_sandbox_spec` stores the spec and digest on the session
  row.

## Key Integration Tests

- `test_sandbox_spec_rejects_each_invalid_field` and
  `test_sandbox_spec_canonical_digest_is_stable_and_discriminating`
  ([`sandbox/tests.rs`](../../crates/ah-domain-types/src/sandbox/tests.rs)): one
  invalid row per validation rule, each naming its field; RFC 8785 vectors and
  per-field digest discrimination.
- `test_sandbox_crates_have_no_configuration_dependency`
  ([`dependency_boundary.rs`](../../crates/ah-domain-types/tests/dependency_boundary.rs)).
- [`crates/ah-cli/tests/sandbox_selection_parity.rs`](../../crates/ah-cli/tests/sandbox_selection_parity.rs):
  the same inputs give the same spec digest (or the same error id) on every
  launching command; a child runs under the parent's spec after the
  configuration changed.
- [`crates/ah-cli/tests/agent_start_configured_limits_linux.rs`](../../crates/ah-cli/tests/agent_start_configured_limits_linux.rs):
  configured `[sandbox.limits]` reach the cgroup of an `ah agent start` sandbox.
- ☐ Planned: the Verification section of SBP-M4.

## Workspace write boundary

Work items often span multiple repositories in a repro/repo-tool workspace.
The sandbox therefore makes the **whole workspace writable**, in both static
and dynamic posture, regardless of the launch directory. The launch directory
remains the process cwd. This includes sibling and nested repositories, the
manifest repository, and `.repo/` metadata.

For a ZFS, Btrfs, or AgentHarborFS snapshot branch, the workspace is the branch
root: the directory the branch was created from. In place (including
`--fs-snapshots disable`), it is the enclosing workspace root identified by the
workspace marker or manifest, as repro detects it; only outside a workspace
is the Git toplevel the fallback (or the launch directory outside Git).

`ah branch create` resolves and records the workspace root once. Every later
entry, including `exec`, `enter`, `create --exec`, `agent start --branch`, and
nested sandboxes, uses that recorded boundary. Adding or removing a marker in
the live source cannot change it, and deleting the source cannot prevent entry
into the surviving clone. Legacy records without a root derive it when possible;
if the source no longer resolves, they warn with the source path and run at the
recorded working-copy path inside the clone. Path-resolution errors name the path.

Git metadata must come from the same snapshot as its worktree. Git pointer files,
`commondir`, object stores, and alternates outside the workspace must never
expand the writable boundary: refuse them or leave them unbound. Metadata
inside the workspace needs no per-repository ownership check. Outside the
workspace, the existing posture rules and explicit operator carve-outs apply;
dynamic posture seals nothing in place.
