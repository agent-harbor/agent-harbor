# Sandbox Spec: the Resolved Sandbox Domain Type

> **Status:** 🚧 In progress (the type: SBP-M1; every command reduces through it: SBP-M3; backend admission on Linux hosts: SBP-M4) — designed by the [Sandbox Profiles](../Sandbox-Profiles.md)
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

| Value    | Visible                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| -------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `full`   | The host tree, read-only (`static`) or approval-gated (`dynamic`).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `system` | The system runtime read view only (`sandbox_core::DEFAULT_SESSION_READABLE_PATHS`).                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `none`   | The [workspace](#workspace-write-boundary), a fresh scratch area, and the program runtime read-only: the system's binaries and shared libraries (`/usr`, `/bin`, `/sbin`, `/lib`, `/lib64`, the Nix store and the system profile link where they exist), without which no program starts. No `/etc`, no home directory, nothing else of `/run`. This realizes the third-party "scratch-only filesystem" (scratch plus a read-only minimal runtime) and [Delegated-Agent-Layer § Sandbox profile](../Delegated-Agent-Layer.md#sandbox-profile) item 3. |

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

`nesting`, `process` and `escape` are carried for every backend. Which of
their values a backend runs is decided by [backend admission](#backend-admission):
on Linux `local`, `vms = false`, a restricted `mmap_exec` and
`escape = denied` are refused until a launcher there enforces them
(SEC-892).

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

| Field                                        | Linux `local`                                       | macOS `local` | Windows `local` | `devcontainer` | `vm`    |
| -------------------------------------------- | --------------------------------------------------- | ------------- | --------------- | -------------- | ------- |
| `filesystem` path classes                    | ✓                                                   | ✓             | ✓               | refused        | refused |
| `filesystem.host_view`                       | ✓                                                   | ☐ measure     | ☐ measure       | refused        | refused |
| `filesystem.access` (`mode`)                 | ✓                                                   | ☐ measure     | ☐ measure       | refused        | refused |
| `filesystem.tmpfs_size`                      | ✓                                                   | ☐ measure     | ☐ measure       | refused        | refused |
| `network: Allowlist`                         | ✓ dns+nft                                           | ☐ measure     | ☐ measure       | refused        | refused |
| `network: Brokered`                          | ✓ egress broker                                     | ☐ measure     | ☐ measure       | refused        | refused |
| `nesting` (`containers`, `vms`, `kvm`)       | refused: `vms` off ¹                                | ☐ measure     | ☐ measure       | refused        | refused |
| `process` (`debug`, `mmap_exec`)             | refused: `debug` off, any `mmap_exec` restriction ¹ | ☐ measure     | ☐ measure       | refused        | refused |
| `escape`                                     | refused: `denied` ¹                                 | ☐ measure     | ☐ measure       | refused        | refused |
| `limits` (`pids_max`, `memory_*`, `cpu_max`) | ✓ cgroups v2                                        | ☐ measure     | ✓ Job Objects   | refused        | refused |
| `limits.io_max`                              | refused                                             | ☐ measure     | ☐ measure       | refused        | refused |
| `confinement`                                | ✓ (gated)                                           | refused       | refused         | refused        | refused |

¹ The Linux `local` launch paths, below.

A ✓ cell is backed by an end-to-end test that observes the enforcement from
inside the sandbox against an unconfined control. A "refused" or
"☐ measure" cell admits only the field's default, and the backend refuses a
spec that sets the field to any other value, naming the field. A backend's
default for a field is the value the built-in profile of its kind
(`local`, `devcontainer`, `vm`) resolves to on the launching host with
nothing set. For `local` that is `host_view = full`, no allowlist, no
broker, no `io_max`, no confinement, `containers`, `vms` and `debug` on,
`kvm` off, executable mappings allowed with no allowlist, the escape hatch
allowed, and the `tmpfs_size` that the spec's own `memory_max` gives
([host-relative resource defaults](../Configuration.md#host-relative-resource-defaults)),
so a spec that sets only a memory limit has not set `tmpfs_size`.
Admission never refuses a default. A field outside the table is not decided
by admission. `disabled` runs on the host and admits every spec. On macOS
and Windows a "☐ measure" cell of the `host_view`, `network` and `io_max`
rows admits only `network = none | host`, `host_view = full` and no
`io_max`, as their launch paths enforce.

Linux `local` has two launch paths, which apply different fields of a spec:
`ah sandbox` (with the REST `local-sandbox` substrate, which runs it) and
`ah agent start` (with the direct launchers and `ah task create`, which run
it). Each refuses, before anything is launched, a value other than the
default of a field it does not enforce, with
`sandbox_field_not_enforced`: the refusal names the field and the value,
says that the value is not enforced on this backend yet, names the default
it would admit, and names the flag, the `AH_SANDBOX_*` variable where there
is one, and the configuration key that set the field (SEC-892). It never
ignores the value. A value a path enforces is admitted on that path.

| Field                   | `ah sandbox`                                       | `ah agent start` |
| ----------------------- | -------------------------------------------------- | ---------------- |
| `filesystem.tmpfs_size` | ✓ every value                                      | ✓ every value    |
| `nesting.containers`    | ✓ both values                                      | ✓ both values    |
| `nesting.vms`           | refused: `false`                                   | refused: `false` |
| `nesting.kvm`           | `true` admitted; `false` refused when set          | the same         |
| `process.debug`         | refused: `false`                                   | refused: `false` |
| `process.mmap_exec`     | refused: a policy other than `allow`, an allowlist | the same         |
| `escape`                | refused: `denied`                                  | the same         |

On both paths `tmpfs_size` is the size of the private `/tmp`: a write
beyond it fails, and the same write succeeds at the default, which is half
the resolved `memory_max` on both. With `containers = true`, the default,
both paths expose the host's `/dev/fuse` to the workload, which can create
user namespaces as on the host. With `containers = false` both paths hide
`/dev/fuse` and deny the workload, and everything it starts, the creation of
any namespace: `unshare -U` fails, and a raw `unshare` or `clone` with a
`CLONE_NEW*` flag fails with `EPERM`
([Local-Sandboxing-on-Linux § 9](Local-Sandboxing-on-Linux.md#9-nested-virtualization-optional-capability)).

No Linux `local` launcher reads `nesting.vms`, `process.mmap_exec` or
`escape`. Until one does, both paths admit only the value that asks for
nothing beyond what every launch already does, and refuse the others
(SEC-892):

- `nesting.vms`: `true`, the default, is admitted. No launch path stops a
  workload from running a nested VM, so `true` asks for nothing more.
  `false` (`--allow-vms no`, `AH_SANDBOX_VM=no`, the `vm` key) asks for a
  denial no launcher makes, and is refused.
- `process.mmap_exec`: the policy `allow` with no allowlist, the default, is
  admitted. `deny`, `deny-with-allowlist`, and an allowlist under any policy
  (`--mmap-exec-policy`, `--mmap-exec-allow`, the `mmap-exec-policy` and
  `mmap-exec-allowlist` keys) are refused.
- `escape`: `allowed`, the default, is admitted. Neither path has an escape
  hatch, so it grants nothing. `denied` (`--no-escape`, the `allow-escape`
  key, a profile that sets it such as `default-tight`) is refused. So the
  REST `local-sandbox` substrate passes `--no-escape` to a job only off
  Linux ([Direct-Sandbox-Launch](../REST-Service/Direct-Sandbox-Launch.md)).
  Once a Linux launcher enforces `escape`, `denied` is admitted again and
  the substrate passes `--no-escape` on Linux too.
- `nesting.kvm`: `true` is admitted: both paths leave the host's `/dev/kvm`
  reachable, as asked. `false` is the `local` default, and neither path
  hides `/dev/kvm` yet
  ([Local-Sandboxing-on-Linux § 23.2](Local-Sandboxing-on-Linux.md#232-devkvm-in-a-static-mode-sandbox-statusapproved)),
  so `false` set by anything (`--allow-kvm no`, `AH_SANDBOX_ALLOW_KVM=no`,
  the `allow-kvm` key, a profile field, a REST `allow-kvm`) is refused. A
  spec in which nothing set it holds `false` only as the default; that is
  admitted, by the rule below (SEC-892).

**Defaults that are not enforced (SEC-892).** Admission never refuses a
value that holds only because nothing set it: refusing the default would
refuse every launch that sets nothing. A value the launch path does not
enforce is refused when any source sets it — a flag, an `AH_SANDBOX_*`
variable, a configuration key, a profile field (a built-in profile's
included) or a REST key — even when it equals the default. When nothing
set it, it is admitted, and the [enforcement table](#the-enforcement-table)
reports it as _admitted-unenforced_. Which fields a source set comes from
the resolver's provenance of the spec. A spec handed to a child with
`--resolved-sandbox-spec` carries no provenance; the parent that resolved
it admitted it, so the child treats each default as unset.

The Linux `local` column is realized by sandbox-core
([Local-Sandboxing-on-Linux](Local-Sandboxing-on-Linux.md)):

- `host_view`: every host entry outside the view is hidden in every posture,
  except the workspace, the writable, overlay and read-only paths and the
  endpoint directories the launch carries in, and the sandbox's own `/proc`,
  `/dev` and `/tmp`.
- `network: Allowlist`: an uplink behind the deny-by-default egress
  firewall; host patterns go through the in-netns filtering resolver and
  CIDRs are admitted whole ([Egress-Broker](Egress-Broker.md)). When a
  third-party Extension set restricts egress too, the two restrictions
  intersect: an Extension host stays only when an allowlist pattern covers
  it, and the CIDRs are not added.
- `network: Brokered`: no direct egress. Every launch of a brokered spec
  runs the egress broker ([Egress-Broker](Egress-Broker.md)), whichever
  command launches it, and a host becomes reachable only through a grant of
  that broker, over the resolver control channel. A launch under a session
  sends its domain requests to that session's approval queue; a standalone
  `ah sandbox` asks for them in its own terminal. A launch with neither a
  session nor a terminal has nobody to approve a request and is refused,
  naming `network`. The session's
  [necessary services](Local-Sandboxing-on-Linux.md) stay reachable under
  `none`, `allowlist` and `brokered` alike.
- `limits`: the cgroup v2 controllers of the launch's delegated cgroup. A
  memory limit also sets `memory.swap.max` to zero.

The path-class row (`rw_paths`, `overlay_paths`, `hidden_paths`) is the
contract
[`sandbox_path_classes.rs`](../../crates/ah-cli/tests/sandbox_path_classes.rs)
verifies on all three platforms. The `mode` cell of Linux `local` (`static`
seals the host tree read-only; `dynamic` keeps it writable where DAC allows)
is the contract `static_mode_filesystem_default_deny` in
[`sandbox_isolation_linux.rs`](../../crates/ah-cli/tests/sandbox_isolation_linux.rs)
verifies: writes outside the workspace are denied under `static` and reach
the host under `dynamic`. `confinement` is admitted only with a
`NativeRoutingWitness` from the grant router for exactly the spec's profile
and version
([Sandbox-Profiles § Conformance artifact](../Sandbox-Profiles.md#conformance-artifact-format-sandboxconformanceartifact));
a launch that did not go through the router has none, so its confinement
spec is refused.

The lowering from `SandboxSpec` to each backend's native configuration
(`sandbox_core::SessionSandboxConfig`, the Seatbelt profile, the AppContainer
and Job Object settings, the devcontainer and VM launch requests) lives in a
library crate beside that backend, not in `ah-cli`.

### The enforcement table

Admission's per-value decisions, its refusal messages and the capability
report read one table (`ah_sandbox::enforcement`, SEC-892). It has one row
per `[sandbox]` setting:

- the configuration key, which is also the REST `sandbox` key, and the spec
  field it sets;
- the flag and the `AH_SANDBOX_*` variable that set it, where there is one;
- the resolved default of the built-in `local` profile;
- the state of each value on Linux `local`: _enforced_ (an end-to-end test
  observes it from inside the sandbox), _unmeasured_ (no test has
  measured it), _admitted-unenforced_ (admitted although no launcher
  enforces it, because it asks for nothing beyond what every launch already
  does) or _refused_;
- whether the REST launch path carries the key to the agent's launcher:
  _carried_, _carried except over ACP_ (`ah acp client` takes no sandbox
  posture) or _not carried_.

A refused value is refused unless it holds only as the unset default (the
rule above). Admission reads a field's value states only for the rows whose
matrix cell is until-enforced (`nesting`, `process`, `escape`); the other
rows' cells are decided by the matrix above. The table lists those rows'
states too, so that a report can read every setting from one place. A unit
test checks that the two agree.

**Create-time refusal (SEC-892).** A refusal is made when the launch is
created, not only when it starts, on the command line and over REST:

- `ah sandbox`, `ah agent start`, the direct launchers and `ah task create`
  admit the spec before they create anything (`ah task create` before it
  creates the task), with exit code `2`.
- `POST /api/v1/tasks`, `POST /api/v1/sessions` and the ACP `session/new`
  (whose `_meta.sandbox` is carried into the session) admit the spec their
  `sandbox` resolves to before they create anything, with `400` (an error
  for ACP) naming the spec field and the REST key
  ([REST API § `sandbox`](../REST-Service/API.md)). Before that they refuse,
  with `400`, a `sandbox` key that is not a sandbox setting, a `profile`
  other than `local` or `disabled` (no other profile is forwarded to the
  launch), and a key the REST launch path does not carry to the agent's
  launcher.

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
command reduces through it (SBP-M3). Backend admission is implemented for the
backends of a Linux host (SBP-M4), except that a `brokered` launch arming the
egress broker is planned (☐, SBP-M4 deliverables Q5 (a)–(c)); macOS and
Windows admission is SBP-M5 and SBP-M6.

- [`crates/ah-domain-types/src/sandbox.rs`](../../crates/ah-domain-types/src/sandbox.rs):
  `SandboxSpec` and its parts, the parsing constructors (`ByteSize`,
  `CpuQuota`, `HostPattern`, `Cidr`, `EgressAllowlist`, `IoThrottle`, …), the
  versioned JSON form and `SandboxSpec::digest` (SBP-M1).
- [`crates/ah-domain-types/src/canonical_json.rs`](../../crates/ah-domain-types/src/canonical_json.rs):
  RFC 8785 canonicalization.
- [`crates/ah-domain-types/tests/dependency_boundary.rs`](../../crates/ah-domain-types/tests/dependency_boundary.rs):
  the dependency-boundary test.
- [`crates/ah-sandbox/src/spec_admission.rs`](../../crates/ah-sandbox/src/spec_admission.rs):
  the Linux-host matrix (`linux_host_cell`) and `admit_on_linux_host`, which
  returns `Admitted::LinuxLocal` (the lowering), `Admitted::Guest` or
  `Admitted::Host`, or a `Refusal` naming the field. Which values each Linux
  `local` launch path (`LinuxLocalLaunchPath`) does not enforce is one table
  there (`linux_local_unenforced`), the one check every launch path reaches.
- [`crates/ah-sandbox/src/linux_local.rs`](../../crates/ah-sandbox/src/linux_local.rs):
  the Linux `local` lowering (`LinuxLocalLowering`) and the sandbox-core
  configuration it renders: the host view's hidden entries
  (`host_view_hidden_paths`, through `sandbox_core::hidden_outside_readable`),
  the egress settings and CIDR ranges (`egress`,
  `sandbox_core::EgressNetwork`), the cgroup limits (`cgroup_config`) and a
  session sandbox's configuration (`session_sandbox_config`).
- [`crates/ah-cli/src/sandbox_selection.rs`](../../crates/ah-cli/src/sandbox_selection.rs):
  the shared selection and override clap groups every launching command
  flattens, the `AH_SANDBOX_*` mapping, `--print-sandbox-spec`, reading and
  writing `--resolved-sandbox-spec`, and `admit_sandbox`, which has the
  spec's backend admit it for the launch path that will run it (on a Linux
  host through `admit_on_linux_host`, with the kind's defaults resolved from
  its built-in, `kind_defaults`) and returns the `[sandbox]` settings the
  launch paths read with the Linux lowering. A refusal is
  `sandbox_field_not_enforced`, naming the field. `ah sandbox` admits for
  its own path, `ah agent start` for its own.
- `ah sandbox` (`crates/ah-cli/src/sandbox.rs`) and `ah agent start`
  (`crates/ah-cli/src/agent/start_sandbox.rs`) apply the Linux lowering's
  host view and egress settings; `ah sandbox` takes its cgroup limits from
  it. Both size the private `/tmp` from the lowered `tmpfs-size`, which
  sandbox-core reads from the process's `ProcessConfig::tmpfs_size`.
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
- `e2e_linux_local_spec_fields_enforced_inside_sandbox`
  ([`spec_admission_linux.rs`](../../crates/ah-sandbox/tests/spec_admission_linux.rs)):
  each ✓ cell of the Linux `local` column but the path classes and `mode`
  (`network` none, allowlist with host names and address ranges, with an
  address range alone or admitting nothing, and brokered; `host_view` full, system and none;
  `limits`) observed by a probe
  inside the sandbox lowered from the spec, each against an unconfined
  control that observes the opposite outcome; egress is counted as bytes
  received at listeners the test owns.
- `e2e_backend_refuses_unmeasured_field` (same file): a `devcontainer` spec
  with an egress allowlist is refused naming `network` before anything is
  started; the same spec without it is admitted.
- `static_mode_filesystem_default_deny`
  ([`sandbox_isolation_linux.rs`](../../crates/ah-cli/tests/sandbox_isolation_linux.rs)):
  the `mode` cell of Linux `local`, through `ah sandbox --mode`.
- `every_linux_host_cell_admits_or_refuses_its_field`,
  `a_guest_refuses_each_field_of_a_row`,
  `linux_local_refuses_each_value_its_launch_path_does_not_enforce` and
  `confinement_is_admitted_only_with_a_matching_witness`
  ([`spec_admission_tests.rs`](../../crates/ah-sandbox/src/spec_admission_tests.rs)):
  every cell of the three Linux-host backends, and each value of a Linux
  `local` launch path's table.
- `ah_sandbox_refuses_each_unenforced_value_before_launching`,
  `ah_agent_start_refuses_each_unenforced_value_before_launching`,
  `ah_sandbox_enforces_tmpfs_size`, `ah_agent_start_enforces_tmpfs_size`,
  `ah_agent_start_exposes_dev_fuse_with_containers` and
  `containers_false_denies_user_namespaces_on_both_paths`
  ([`sandbox_unenforced_refusals_linux.rs`](../../crates/ah-cli/tests/sandbox_unenforced_refusals_linux.rs)):
  through the real `ah` binary, each refused value, from a flag, an
  `AH_SANDBOX_*` variable or the configuration, exits `2` with
  `sandbox_field_not_enforced` and the field, and the command it was given
  never runs, while the same launch without it does; the private `/tmp` of
  `ah sandbox` and of `ah agent start` refuses a write beyond
  `--tmpfs-size` that it takes at the default, and `ah agent start`'s
  default is half its `--memory-max` and, with nothing set, the same as
  `ah sandbox`'s; with `containers = true` (the default, a flag or the
  configuration) the agent's `/dev/fuse` is the host's device, as in
  `ah sandbox`, while the always-hidden `/dev/mem` reads as hidden there;
  with `containers = false` (a flag or the configuration) neither path's
  workload creates a user namespace (`unshare -U`, a raw `clone` and
  `unshare` with `CLONE_NEWUSER` fail with `EPERM`) while `ptrace` still
  works, and with `containers = true` and on the host it creates one.
- `allow_vms_no_is_refused_on_both_paths_naming_the_flag`,
  `a_mmap_exec_restriction_is_refused_on_both_paths_naming_the_flag`,
  `no_escape_is_refused_on_both_paths_naming_the_flag` and
  `the_harmless_values_still_launch_on_both_paths` (same file), and
  `t_ah_rest_job_refuses_settings_not_enforced_on_linux`
  ([`sandbox_jobs_rest.rs`](../../crates/ah-cli/tests/sandbox_jobs_rest.rs))
  (SEC-892): through the real `ah` binary, `ah sandbox`, `ah agent start`
  and a REST `local-sandbox` job each refuse `vms = false`, a restricted
  `mmap_exec` and `escape = denied`, from a flag or the configuration, with
  a non-zero exit and an error naming the flag, and the command never runs;
  `--allow-vms yes`, `--mmap-exec-policy allow` and the escape default
  launch, and so does a job with no setting.
- `allow_kvm_no_is_refused_when_set_and_admitted_as_the_default` and
  `ah_task_create_refuses_before_creating_the_task` (same file) (SEC-892):
  `allow-kvm = false` from a flag, a variable or the configuration is
  refused on both paths naming `--allow-kvm`, while a launch that sets
  nothing, whose `kvm` is `false` only as the default, and
  `--allow-kvm yes` launch; `ah task create` refuses before it creates the
  task.
- `unknown_sandbox_keys_are_refused_naming_them`,
  `a_sandbox_profile_other_than_local_or_disabled_is_refused_naming_it`,
  `sandbox_keys_the_rest_path_does_not_carry_are_refused_naming_them` and
  `values_the_linux_launcher_refuses_are_refused_at_creation`
  ([`sandbox_create_time_refusals.rs`](../../crates/ah-rest-server/tests/sandbox_create_time_refusals.rs))
  (SEC-892): through the real server over HTTP, `POST /api/v1/tasks` and
  `POST /api/v1/sessions` answer `400` naming the key or field, and create
  nothing, while the same request without it is created.
- `session_new_carries_its_sandbox_into_the_session` and
  `session_new_refuses_sandbox_settings_it_cannot_enforce_naming_them`
  ([`sandbox_config_propagation.rs`](../../crates/ah-rest-server/tests/sandbox_config_propagation.rs))
  (SEC-892): the ACP `session/new` stores the sandbox it is sent, under
  `_meta.sandbox` and `params.sandbox`, and refuses by name what the launch
  cannot enforce.
- `the_enforcement_table_agrees_with_the_matrix`
  ([`enforcement.rs`](../../crates/ah-sandbox/src/enforcement.rs)) (SEC-892):
  every setting whose matrix cell is not until-enforced has the states the
  cell implies.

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
