# Sandbox Profile Catalog

> **Status:** ☐ Planned — designed by the [Sandbox Profiles](../Sandbox-Profiles.md)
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

Serves: SBP-AREQ1, SBP-AREQ2, SBP-AREQ3 ([Sandbox-Profiles.md § Authoritative Requirements](../Sandbox-Profiles.md#authoritative-requirements-statusproposed)).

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

| Field                                                                 | Values                                          | Default                 |
| --------------------------------------------------------------------- | ----------------------------------------------- | ----------------------- |
| `kind`                                                                | `disabled` \| `local` \| `devcontainer` \| `vm` | inherited, else `local` |
| `extends`                                                             | another profile name                            | none                    |
| `overrides`                                                           | `any` \| `tighten-only`                         | `tighten-only`          |
| `network`                                                             | `none` \| `allowlist` \| `brokered` \| `host`   | `none`                  |
| `egress-allowlist`                                                    | host patterns and CIDRs                         | `[]`                    |
| `host-view`                                                           | `full` \| `system` \| `none`                    | `full`                  |
| `image`, `vm-orchestrator`, `vm-guest-os`                             | as for `ah agent start`, by `kind`              | backend default         |
| `description`                                                         | free text, shown in pickers                     | none                    |
| every key of [`[sandbox]`](../Configuration.md#sandbox-configuration) | as documented there                             | as documented there     |

The `[sandbox]` key set is reused unchanged (`mode`, `debug`, `containers`,
`vm`, `allow-kvm`, `tmpfs-size`, `rw-paths`, `overlay-paths`,
`blacklist-paths`, `mmap-exec-*`, `allow-escape`, `limits.*`). One schema type
describes both a profile body and the `[sandbox]` section. Inside a profile,
`allow-network` is accepted as shorthand (`true` ≡ `network = "host"`, `false` ≡
`network = "none"`). Setting both `allow-network` and `network` in one profile
is a validation error. Unknown keys are validation errors, not warnings.

**Legacy form.** `[[sandbox-profile]] name = N, type = T` is read as
`[sandbox-profiles.N] kind = T`, with a deprecation warning that names the file.
A layer that defines the same name in both forms is a validation error. Fleet
members' `profile = "<name>"` resolves through this catalog.

## Built-in profiles

Built-ins are embedded in `ah`, sit below the system scope, and their names are
**reserved**: a layer that defines `[sandbox-profiles.<built-in>]` is a
validation error. To customize one, define a new name with `extends`.

| Name                            | Definition                                                                                                                                                   | `overrides`                |
| ------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------ | -------------------------- |
| `disabled`                      | `kind = "disabled"`                                                                                                                                          | n/a                        |
| `local`                         | `kind = "local"`, all `[sandbox]` defaults                                                                                                                   | `any`                      |
| `devcontainer`                  | `kind = "devcontainer"`                                                                                                                                      | `any`                      |
| `vm`                            | `kind = "vm"`                                                                                                                                                | `any`                      |
| `default-tight`                 | `kind = "local"`, `network = "none"`, `host-view = "system"`, `mode = "static"`, `allow-escape = false`                                                      | `tighten-only`             |
| `third_party_native_minimal_v1` | `confinement = third_party_native_minimal_v1`, per [Sandbox-Profiles § third-party confinement](../Sandbox-Profiles.md#named-versioned-confinement-profiles) | pinned by the policy floor |

The four kind-named built-ins keep today's selection values working:
`--sandbox-type vm` and `ah task --sandbox local` name built-in profiles.
Product- or test-specific presets are not built-ins. For example, the
delegated-agent integration tests define `mastodon-egress` in their own
configuration (`extends = "default-tight"`, `network = "allowlist"`,
`egress-allowlist = ["mastodon.social"]`).

## Resolution

Serves: SBP-AREQ1, SBP-AREQ2.

1. **Scope.** A name resolves in the scope of the consumer: the org, team,
   workspace and repository the launch belongs to. The same name may therefore
   resolve differently in two workspaces. Layer precedence is unchanged.
2. **Merge.** The keys `sandbox-profiles.<name>.*` merge field by field across
   layers. A workspace can therefore change one field of an org profile and
   still receive the org's later changes to the others. Pins apply per key.
3. **Inherit.** `extends` is applied after the merge: the parent's resolved
   fields underlie the child's. Chains are acyclic and at most 8 deep; a cycle
   or an unknown parent is a validation error naming the chain.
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
| `mode`                                                   | `dynamic` → `static` (the floor's ladder) |
| `rw-paths`, `overlay-paths`                              | to a subset                               |
| `blacklist-paths`                                        | to a superset                             |
| `debug`, `containers`, `vm`, `allow-kvm`, `allow-escape` | `true` → `false`                          |
| `limits.*`, `tmpfs-size`                                 | numerically lower                         |
| `mmap-exec-policy`                                       | `allow` → `deny-with-allowlist` → `deny`  |
| `kind`, `image`, `vm-*`                                  | not overridable; select another profile   |

**Normalized revisions.** `normalize(name, scope)` returns the merged, inherited,
validated definition as RFC 8785 canonical JSON
(<https://www.rfc-editor.org/rfc/rfc8785>) plus its SHA-256 digest. Consumers
use it in one of two ways:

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

Serves: SBP-AREQ2.

Database-held profiles are the **`sandbox-profiles` fragment** of the org,
team, workspace and repo layers
([Configuration § Named fragments](../Configuration.md#named-fragments)). The
fragment owns the `sandbox-profiles` subtree. No dedicated table exists. The
`ah_sandbox_profiles` catalog that `sandbox_profile_id` values reference
([Delegated-Agent-Layer](../Delegated-Agent-Layer.md),
[Scheduled-Tasks](../Scheduled-Tasks.md)) is this fragment, and a
`SandboxProfileId` is a profile name.

## Editing projections and write targets

Serves: SBP-AREQ3.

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

☐ Not implemented. Today `[[sandbox-profile]]` parses into
`ah_config_types::server::SandboxProfile { name, kind }`
([`server.rs`](../../crates/ah-config-types/src/server.rs)) and
[`schema.rs`](../../crates/config-core/src/schema.rs), and nothing reads it.
Delegated-agent sessions resolve the fixed `WAVE_F_PROFILES` table in
[`ah-delegated-agent-session/src/sandbox.rs`](../../crates/ah-delegated-agent-session/src/sandbox.rs).

## Key Integration Tests

☐ Planned. See the Verification sections of SBP-M2, SBP-M7, SBP-M8 and SBP-M9.
