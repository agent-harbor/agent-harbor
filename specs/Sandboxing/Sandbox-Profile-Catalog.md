<!-- cspell:words gpgsign -->

# Sandbox Profile Catalog

> **Status:** 🚧 In progress (configuration, built-ins and resolution: SBP-M2) — designed by the [Sandbox Profiles](../Sandbox-Profiles.md)
> initiative, tracked in
> [2026-09-29-Sandbox-Profiles.milestones.org](../../milestones/2026-09-29-Sandbox-Profiles.milestones.org)
> (SBP-M2, SBP-M7, SBP-M8, SBP-M9).

## Overview

A **sandbox profile** is a named, reusable sandbox configuration: a preset that a
user defines once and that CLI commands, scheduled tasks, trigger bindings,
execution profiles and delegated agents select by name. The **catalog** is the
set of profiles visible in a scope: the built-ins plus every profile defined in
the configuration layers that apply there. Selecting a profile and reducing it
to a [`SandboxSpec`](Sandbox-Spec.md) is specified in
[Sandbox-Spec § Reduction at the edge](Sandbox-Spec.md#reduction-at-the-edge).

Profiles are ordinary configuration. They live in files and in the
[database configuration layers](../Configuration.md#database-configuration-source),
merge by the ordinary precedence, honour non-overridable pins and report
provenance. There is no profile-specific storage or merge logic.

Serves: SBP-REQ1, SBP-REQ2, SBP-REQ3 ([Sandbox-Profiles.md § Requirements](../Sandbox-Profiles.md#requirements)).

## Configuration representation

Profiles are a **keyed table**, so every profile and every field is an ordinary
dotted key (`sandbox-profiles.<name>.<field>`). A list would make two layers'
profiles replace each other wholesale instead of merging by name.

```toml
[sandbox-profiles.public-intake]
description = "Agents reading untrusted public input (issues, posts, news)"
extends = "default-tight"
egress-allowlist = ["api.github.com", "*.githubusercontent.com"]
network = "allowlist"
host-view = "none"
limits = { memory-max = "4g", pids-max = 512 }

[sandbox-profiles.release-vm]
kind = "vm"
vm-orchestrator = "auto"
image = "ah-build-linux"
overrides = "any"
```

Fields:

| Field                                                                 | Values                                          | Default                           |
| --------------------------------------------------------------------- | ----------------------------------------------- | --------------------------------- |
| `kind`                                                                | `disabled` \| `local` \| `devcontainer` \| `vm` | inherited, else `local`           |
| `extends`                                                             | another profile name                            | none                              |
| `overrides`                                                           | `any` \| `tighten-only`                         | `tighten-only`                    |
| `network`                                                             | `none` \| `allowlist` \| `brokered` \| `host`   | `none` (built-in `local`: `host`) |
| `egress-allowlist`                                                    | host patterns and CIDRs                         | `[]`                              |
| `host-view`                                                           | `full` \| `system` \| `none`                    | `full`                            |
| `image`, `vm-orchestrator`, `vm-guest-os`                             | as for `ah agent start`, by `kind`              | backend default                   |
| `description`                                                         | free text, shown in pickers                     | none                              |
| `agent-harbor-ui`                                                     | `allowed` \| `refused`                          | `refused`                         |
| `home` (☐ proposed, KBR-M12)                                          | `launcher` \| `own`                             | `launcher`                        |
| `nix-daemon` (☐ proposed, KBR-M12)                                    | `host` \| `untrusted` \| `hidden`               | `host`                            |
| `start-sessions` (☐ planned, SBP-REQ8)                                | `refused` \| `sub-sessions` \| `allowed`        | `sub-sessions`                    |
| `steer-sessions` (☐ planned, SBP-REQ8)                                | `refused` \| `sub-sessions` \| `allowed`        | `refused`                         |
| `session-profiles` (☐ planned, SBP-REQ8)                              | profile names                                   | `[]`                              |
| every key of [`[sandbox]`](../Configuration.md#sandbox-configuration) | as documented there                             | as documented there               |

`start-sessions`, `steer-sessions` and `session-profiles` decide what the
workload may do with other sessions
([SBP-REQ8](../Sandbox-Profiles.md#sbp-req8-whether-a-sandboxed-agent-may-start-or-steer-sessions-is-a-permission-of-its-profile)).
A name in `session-profiles` that no trusted layer defines is a validation error.

☐ Proposed (KBR-M12, [Key-Broker.md § What restricts a session](Key-Broker.md#what-restricts-a-session)).
`home = "own"` gives the workload a home of its own: `ah agent start` uses
the managed home (`--home-isolation isolated`, and refuses `host`), and its
developer caches (`XDG_CACHE_HOME`, `CARGO_HOME`, `RUSTUP_HOME`, `GOPATH`)
lie in that home rather than the launcher's. In that home the launcher sets
`XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME` and `XDG_CACHE_HOME` to
directories of its own, and writes its Git configuration: `user.name` and
`user.email` as the person's Git configuration gives them, and
`commit.gpgsign = false` and `tag.gpgSign = false`, nothing else of the
person's configuration (no includes, credential helpers, URL rewrites or
signing keys). Commits therefore appear under the person's name, unsigned,
until the key broker signs them. A launch path that cannot give a home of its
own refuses the profile, naming `home`. `nix-daemon = "untrusted"` binds a
per-launch `nix daemon --force-untrusted` at the daemon's socket path in place
of the host's. Through it, the workload's Nix settings are those of an
untrusted user. That process reads what the workload
sends, so it runs in a sandbox of its own: no home, no user settings of Nix, no
access token, and only the host daemon's socket. `hidden` binds no daemon socket.

The `[sandbox]` key set is reused unchanged (`mode`, `debug`, `containers`,
`vm`, `allow-kvm`, `tmpfs-size`, `rw-paths`, `overlay-paths`,
`blacklist-paths`, `mmap-exec-*`, `allow-escape`, `limits.*`). One schema type
describes both a profile body and the `[sandbox]` section. Inside a profile,
`allow-network` is accepted as shorthand (`true` ≡ `network = "host"`, `false` ≡
`network = "none"`). Setting both `allow-network` and `network` in one profile
is a validation error. Unknown keys are validation errors, not warnings, in a
profile table and in `[sandbox]` (and in `[sandbox.limits]`), at every file and
database layer. The environment is not such a layer: `config-core` reads
`AH_*` variables as flat top-level keys (`AH_SANDBOX_DEBUG` is
`sandbox-debug`), so the environment contributes no `[sandbox]` table, and
the many `AH_SANDBOX_*` variables that are not sandbox settings
(`AH_SANDBOX_VIA_DAEMON`, `AH_SANDBOX_CLOUD_VM_*`) are not refused. A launching
command maps its documented `AH_SANDBOX_*` variables, `AH_SANDBOX_PROFILE`
included, into the request with its flags, and `config-core`'s environment
layer drops the `sandbox-profile` key `AH_SANDBOX_PROFILE` would otherwise
become (it would replace the legacy `[[sandbox-profile]]` list); should an environment
layer ever carry a nested `[sandbox]` table, its unknown keys are ignored. Two `[sandbox]` keys are not accepted inside a profile:
`profile` (a profile does not select a profile) and `sudo` (the sudo broker is
a separate launch setting; [Sandbox-Spec § Out of scope](Sandbox-Spec.md#out-of-scope)).
A non-empty `egress-allowlist` requires `network = "allowlist"` in the merged
definition.

**Legacy form.** `[[sandbox-profile]] name = N, type = T` is read as
`[sandbox-profiles.N] kind = T`, with a deprecation warning that names the file
(one per file). The legacy spelling `type = "container"` reads as
`kind = "devcontainer"`.
A layer that defines the same name in both forms is a validation error. Fleet
members' `profile = "<name>"` resolves through this catalog.

## Built-in profiles

Built-ins are embedded in `ah`, sit below the system scope, and their names are
**reserved**: a layer that defines `[sandbox-profiles.<built-in>]` is a
validation error. To customize one, define a new name with `extends`.

| Name                                | Definition                                                                                                                                                                                                      | `overrides`                |
| ----------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------- |
| `disabled`                          | `kind = "disabled"`                                                                                                                                                                                             | n/a                        |
| `local`                             | `kind = "local"`, `network = "host"` ([the operator's decision of 2026-12-04](../Sandbox-Profiles.md#the-default-sandbox-has-the-internet-on); ☐ the code still has `none`), otherwise all `[sandbox]` defaults | `any`                      |
| `devcontainer`                      | `kind = "devcontainer"`                                                                                                                                                                                         | `any`                      |
| `vm`                                | `kind = "vm"`                                                                                                                                                                                                   | `any`                      |
| `default-tight`                     | `kind = "local"`, `network = "none"`, `host-view = "system"`, `mode = "static"`, `allow-escape = false`                                                                                                         | `tighten-only`             |
| `dev-session` (☐ proposed, KBR-M12) | `kind = "local"`, `host-view = "system"`, `mode = "static"`, `network = "host"`, `home = "own"`, `nix-daemon = "untrusted"`, `debug = true`, `allow-escape = false`                                             | `tighten-only`             |
| `third_party_native_minimal_v1`     | `confinement = third_party_native_minimal_v1`, per [Sandbox-Profiles § third-party confinement](../Sandbox-Profiles.md#named-versioned-confinement-profiles)                                                    | pinned by the policy floor |

`third_party_native_minimal_v1` is `kind = "local"` with the confinement
profile, `network = "brokered"`, `host-view = "none"`, `mode = "static"`, and
`debug`, `containers`, `vm`, `allow-kvm` and `allow-escape` all `false`; its
`overrides` is `tighten-only`, and the floor pins the rest. A launch that names
it, or `third_party_native_minimal_v2`, is refused
([Sandbox-Profiles § Third-party grants in this release](../Sandbox-Profiles.md#third-party-grants-in-this-release)). Built-in definitions
are attributed to a `built-in` origin of the configured tier. `disabled` takes
overrides as `any` does; they have no effect on the host.

The four kind-named built-ins keep today's selection values working:
`--sandbox-type vm` and `ah task --sandbox local` name built-in profiles.
Product- or test-specific presets are not built-ins. For example, the
delegated-agent integration tests define `mastodon-egress` in their own
configuration (`extends = "default-tight"`, `network = "allowlist"`,
`egress-allowlist = ["mastodon.social"]`).

## Resolution

Serves: SBP-REQ1, SBP-REQ2.

1. **Scope.** A name resolves in the scope of the consumer: the org, team,
   workspace and repository the launch belongs to. The same name may therefore
   resolve differently in two workspaces. Layer precedence is unchanged.
2. **Merge.** The keys `sandbox-profiles.<name>.*` merge field by field across
   layers. A workspace can therefore change one field of an org profile and
   still receive the org's later changes to the others. Pins apply per key.
3. **Inherit.** `extends` is applied after the merge: the parent's resolved
   fields underlie the child's. Chains are acyclic and at most 8 deep (8
   `extends` links); a cycle, a longer chain or an unknown parent is a
   validation error naming the chain.
4. **Validate.** The merged definition is checked against the schema above.
   Errors name the key and the layer that set it.

**Tighten-only overrides.** Under `overrides = "tighten-only"`, a per-invocation
override (`[sandbox]` keys, flags) may only move a field toward the stricter end
of its order. The orders reuse the policy floor's `Monotonicity` machinery
([`policy_floor.rs`](../../crates/ah-config-types/src/policy_floor.rs)):

| Field                                                    | Stricter direction                        |
| -------------------------------------------------------- | ----------------------------------------- |
| `network`                                                | to `none`; `egress-allowlist` to a subset |
| `host-view`                                              | `full` → `system` → `none`                |
| `home` (☐ proposed)                                      | `launcher` → `own`                        |
| `nix-daemon` (☐ proposed)                                | `host` → `untrusted` → `hidden`           |
| `mode`                                                   | `dynamic` → `static` (the floor's ladder) |
| `rw-paths`, `overlay-paths`                              | to a subset                               |
| `blacklist-paths`                                        | to a superset                             |
| `debug`, `containers`, `vm`, `allow-kvm`, `allow-escape` | `true` → `false`                          |
| `limits.*`, `tmpfs-size`                                 | numerically lower                         |
| `mmap-exec-policy`                                       | `allow` → `deny-with-allowlist` → `deny`  |
| `mmap-exec-allowlist`                                    | to a subset                               |
| `start-sessions`, `steer-sessions` (☐ planned)           | `allowed` → `sub-sessions` → `refused`    |
| `session-profiles` (☐ planned)                           | to a subset                               |
| `kind`, `image`, `vm-*`                                  | not overridable; select another profile   |

Details of the orders: `allow-network` is an override of `network` (`true` ≡
`host`, `false` ≡ `none`); `allowlist` and `brokered` sit between `host` and
`none` and are unordered against each other, so moving between them is
widening. An unset limit is unlimited, the weakest value, when an override is
compared with its profile (the rule for untrusted layers below differs); the
reduction later resolves it to its
[host-relative default](../Configuration.md#host-relative-resource-defaults),
so a resolved spec always carries `pids-max`, `memory-max` and `tmpfs-size`.
An unset `tmpfs-size` is likewise weaker than any non-zero size. `tmpfs-size = 0`
disables `/tmp` isolation and is therefore the weakest size. For
`limits.io-max`, every device the profile throttles must stay throttled with
each limit no higher; devices may be added. Lists compare as sets. Under
`overrides = "any"`, `image` and `vm-*` may be overridden on the kind that uses
them; `kind` is never overridable.

**The policy floor sees profile values.** In the floor step
([Sandbox-Spec § Reduction at the edge](Sandbox-Spec.md#reduction-at-the-edge)),
each security-critical `sandbox.*` key's history is the selected profile's own
value, attributed to the layer that set it (built-ins: configured tier),
followed by every override in precedence order. Without the attribution, a
repository could move a relaxation the floor clamps in `[sandbox]` (for
example `rw-paths`) into a profile it defines and selects. The floor's
`sandbox.profile` row is evaluated at the select step, because under a
third-party grant it pins the selection itself.

**Untrusted layers cannot open what the floor does not cover.** The floor has
no row for `kind`, the network allowlist or `host-view`. So that an
untrusted-tier layer (`repo`, or a workspace file at an unenrolled revision)
cannot use a profile to turn the sandbox off or open egress, the reduction
refuses, with `sandbox_untrusted_layer_widens` naming the key, the layer and
the profile, when:

- an untrusted-tier `sandbox.profile` selects a profile whose `kind` is not
  `local`. Where a trusted layer selects a profile, that selection applies instead and
  may have such a kind, except `disabled`, which is refused beside an untrusted-tier
  selection. With several trusted selections, the one with the highest precedence must
  name the profile that applies; or
- in the selected profile, a value set by an untrusted-tier layer makes `kind`,
  `network` (with `egress-allowlist`) or `host-view` wider, by the tighten-only
  orders above, than the same profile merged without that layer's
  contributions (for a profile the layer defines, its parent or the defaults);
  `kind = "disabled"` is wider than every other kind. A value inherited
  through an `extends` link that an untrusted-tier layer wrote counts as that
  layer's, here and in the floor step, since that layer chose the parent, unless a
  trusted layer names the same parent.

A repository may still define and select profiles that are no wider on those
keys, and may tighten them.

**An untrusted layer only tightens the selected profile.** After the floor, the
reduction compares the settings of the tighten-only table with the selected
profile as trusted layers define it, plus the overrides of the environment, the
command line and the trusted layers. A setting that is wider by the table's orders
is refused with `sandbox_untrusted_layer_widens`, naming the key, whichever layer
wrote it. The comparison is made for the selected profile.

- In a profile that a trusted layer defines, an untrusted layer may not change
  `extends`, whatever the other parent is, nor loosen `overrides`. Naming the same parent again is no change.
- `kind`, `image` and `vm-*` come from trusted layers only, in every profile: an
  untrusted layer sets none of them, also where no trusted layer does, except
  `kind = "local"` for a profile that is `disabled` without it. They count where a
  trusted layer states them on the profile itself or along `extends` links of trusted
  layers, not through a profile that only untrusted layers define. _Design:_ the backends
  do not enforce the same settings, so another backend is not a tighter one.
- A profile that only untrusted layers define is held to the defaults plus the
  overrides above, and to the nearest profile it extends that a trusted layer or
  `ah` defines: it may tighten what it inherits, `overrides` included, and loosen
  nothing. This holds also where a trusted layer's profile extends it; what that
  profile states itself applies.
- `mmap-exec-allowlist` is compared only when both sides have
  `mmap-exec-policy = "deny-with-allowlist"`; otherwise it has no effect.
- Nothing is compared when the resulting kind is `disabled`: the rule before this
  one decides who may choose that.
- An unset limit or size is its
  [host-relative default](../Configuration.md#host-relative-resource-defaults) here,
  on both sides. So where no trusted layer states a limit, an untrusted layer may
  set one up to the default. A `memory-high` that raises the default `memory-max` is
  wider, and so is `tmpfs-size = "0"`. `cpu-max` and `io-max` have no default: every
  value limits.
- What trusted layers write anywhere in the `extends` chain counts, whoever wrote the
  links between: the override policy, and a limit or size stated further down.
- Where trusted layers give path lists of which none contains the other, the one
  that applies without the untrusted layer is the reference, also for the floor.
- An untrusted layer's pin on a `[sandbox]` or `sandbox-profiles` setting binds no
  other layer ([Configuration § pins](../Configuration.md#non-overridable-pins-generalized)).
- _Design:_ what the floor does not clamp is refused and not clamped here: a launch
  that runs with other limits than its repository names would hide the difference.

**Confinement is not inherited.** Only the built-in
`third_party_native_minimal_v1` itself carries its `confinement`; a profile that
`extends` it is an ordinary profile with the same field values, because it is
not the conformance-gated profile.

**Normalized revisions.** `normalize(name, scope)` returns the merged, inherited,
validated definition as RFC 8785 canonical JSON
(<https://www.rfc-editor.org/rfc/rfc8785>) plus its SHA-256 digest. The
definition has every field, defaulted, in configuration spelling; it omits
`description` (which does not change the sandbox) and `extends` (resolved
away), so splitting a profile across layers or reordering its keys does not
change the revision. A catalog is built for one scope (the layers that apply
there), so the scope is the catalog's. Consumers use it in one of two ways:

- **Live by name.** CLI launches and delegated agents resolve at each launch,
  so an edit applies from the next launch
  ([Delegated-Agent-Layer § Sandbox profile](../Delegated-Agent-Layer.md#sandbox-profile)).
- **Pinned revision.** [Execution Profiles](../Execution-Profiles.md) pin a
  normalized revision when they are published.

Either way the session records the digest
([Sandbox-Spec § Crossing process boundaries](Sandbox-Spec.md#crossing-process-boundaries)).

## Placement

A profile's `kind` determines which executors can host it. It is matched against
the `sandbox_profiles` capability vocabulary executors already advertise
(`disabled`, `local`, `devcontainer`, `vm`;
[Executor-Enrollment § 6.8](../Executor-Enrollment.md#68-capability-advertisement)),
which carries **kind** names. A `vm` profile adds the VM features to
`required_features`. A `confinement` profile additionally requires the executor
to pass the conformance gate. A durable consumer (a scheduled task, a trigger, a
delegated agent) whose profile no executor in its fleet can host is reported
when it is saved, not when it first fires.

## Storage in the database

Serves: SBP-REQ2.

Database-held profiles are the **`sandbox-profiles` fragment** of the org,
team, workspace and repo layers
([Configuration § Named fragments](../Configuration.md#named-fragments)). The
fragment owns the `sandbox-profiles` subtree. No dedicated table exists. The
`ah_sandbox_profiles` catalog that `sandbox_profile_id` values reference
([Delegated-Agent-Layer](../Delegated-Agent-Layer.md),
[Scheduled-Tasks](../Scheduled-Tasks.md)) is this fragment, and a
`SandboxProfileId` is a profile name.

## Editing projections and write targets

Serves: SBP-REQ3.

A projection (the WebUI profile editor, the TUI settings dialog, the REST
`sandbox-profiles` endpoints) edits profiles field by field. Before it saves, it
shows **where each field is defined** and **where the edit will be written**:

1. **Provenance per field.** The editor shows each field's effective value, the
   layer and fragment that set it, and any pin with the pinning layer. Pinned
   fields are read-only.
2. **Default target.** An edit to a field goes to the layer that currently sets
   that field, if the editor can write that layer and the field is not pinned.
3. **Otherwise, the editor offers two targets:**
   - **override here**: write the field at the most specific layer the editor
     can write in the current context (for example the workspace layer);
   - **save as a new profile**: create a new name with `extends`.
4. **Writable layers.** The writable layers are the database layers the caller
   is authorized to write, and the file scopes the client owns: the user scope
   file, and a repo scope file as an uncommitted working-tree change.
5. **Blast radius.** Before an edit is saved, the editor lists the consumers
   that resolve the profile in the affected scopes: scheduled tasks, trigger
   bindings, execution profiles, delegated agents and fleet members. Consumers
   pinned to an older revision are listed as not affected.
6. **Edits from a consumer form never write the shared profile implicitly.**
   "Customize" on a scheduled task's sandbox picker offers three actions: edit
   the profile (showing the blast radius), save as a new profile, or set a
   per-consumer override that is stored on the consumer.
7. **Conflicts.** A database repo value that shadows an in-tree repo value is
   flagged per field, as for any key
   ([Configuration § Conflict warnings](../Configuration.md#conflict-warnings-database-repo-vs-in-tree-repo)).

## Implementation

🚧 Configuration representation, built-ins and resolution are implemented
(SBP-M2); every launching CLI command resolves through it (SBP-M3), and placement,
database storage and editing projections are planned (SBP-M7..M9).

- [`crates/ah-config-types/src/sandbox_profiles.rs`](../../crates/ah-config-types/src/sandbox_profiles.rs):
  `SandboxProfileBody` (the schema type; `SandboxProfileFields` flattens the
  `[sandbox]` key set), `SandboxProfileCatalog` (merge, legacy translation,
  built-ins, `extends`, `normalize`), the tighten-only orders
  (`TIGHTEN_ORDERS`) and `resolve_sandbox_spec` with `SandboxResolutionError`.
- [`crates/config-core/src/schema.rs`](../../crates/config-core/src/schema.rs):
  `[sandbox-profiles.<name>]` beside the legacy list; `Resolved::layers` and
  `Resolved::sandbox_effective_config` in
  [`lib.rs`](../../crates/config-core/src/lib.rs) hand the per-layer documents
  (after pins) to the catalog.

Delegated-agent sessions still resolve the fixed `WAVE_F_PROFILES` table in
[`ah-delegated-agent-session/src/sandbox.rs`](../../crates/ah-delegated-agent-session/src/sandbox.rs)
(SBP-M7).

## Key Integration Tests

- [`crates/config-core/tests/sandbox_profiles_layers.rs`](../../crates/config-core/tests/sandbox_profiles_layers.rs):
  field-by-field merge across database layers with per-field provenance, pins
  per key, file origins.
- [`crates/ah-config-types/src/sandbox_profiles/tests.rs`](../../crates/ah-config-types/src/sandbox_profiles/tests.rs):
  reserved names at every scope, every tighten-only order, the legacy form,
  `extends` chains, misspelled keys, the third-party pin.
- ☐ Planned: the Verification sections of SBP-M7, SBP-M8 and SBP-M9.
