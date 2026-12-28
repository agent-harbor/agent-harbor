---
title: Project VM Recipes — shared Layer-3 / Layer-4 recipe pipeline
status: Draft, M58 Implemented
last_updated: 2026-11-21
---

<!--
Revision 2 (2026-06-12) — schema additions in response to spec review:
  * §"`[[stage]]` — ordered build steps" gained `user`, `only_if`,
    `[[stage.secret]]`, and `[[stage.host_file]]` fields.
  * §"Cache key composition" rewritten to use content digests (AH binary
    self-digest, base-image resolved digest) and to spell out the
    transitive-script-dependency rule.
  * §"Interaction with backends" downgraded Lima and KubeVirt from
    FULL to PARTIAL with explicit rationale.
  * §"Future work" appended at the end of the file.

Revision 3 (2026-06-29) — clarified runtime devshell selection:
  * Review-capable project images SHOULD persist a runtime shell selector
    that can run the complete project test suite, because review agents are
    expected to create automated regression tests for confirmed issues.

Revision 4 (2026-06-30) — M58 shared idempotent recipe IR:
  * Added explicit `[[layer3.stage]]` and `[[layer4.stage]]` groups.
  * Added the per-stage `check` / `repair` / `verify` idempotence contract.
  * Documented the shared VM, Dockerfile/BuildKit, and temporary cloud VM
    execution graph, plus the cross-OS writable host-source mount rejection.
Revision 5 (2026-11-21) — the `agent` account is UID 605, as in every image
  sessions boot (D14 of the G6 v5 draft; approved by Zahary Karadjov,
  2026-11-21).
-->

## Summary

Agent Harbor ships one **Layer-2 base image per release per OS family**
(`ah-macos-tahoe`, `ah-linux-ubuntu-24.04`, …) carrying the `ah` binary,
the SPIFFE / enrollment stack, the agentic toolchain, and the FSKit
extension on macOS. Everything project-specific — language runtimes,
Nix devshell warm caches, deployed plugins, pre-built test binaries —
belongs to **Layer 3**, the _project image_ (e.g. `ah-macos-agent-harbor`,
`ah-linux-blocksense`, `ah-macos-codetracer`). Branch/session-specific source
materialization belongs to **Layer 4**, the _starting-point image_, layered on
top of the Layer-3 project image.

Today the project-layer build for agent-harbor itself is a hand-rolled
shell pipeline (`scripts/dev-vm/{prepare,stage1-toolchain,stage2-project,
stage3-starting-point,build-tart-image}.sh`) glued together by
`m7-dogfood.sh`. Every other project that wants the same affordance
would have to copy-paste the pipeline. This spec defines a declarative
**recipe format** (`.ah/vm-recipe.toml`) and a CLI surface (`ah vm
build`, `ah vm list`, `ah vm gc`, `ah vm promote`, `ah vm inspect`,
`ah vm push`) so that:

- Any project drops a `vm-recipe.toml` into its repo and AH knows how
  to build, cache, refresh, and publish a Layer-3 image for it, with
  optional recipe-driven Layer-4 starting-point stages layered above it.
- The recipe is **executed by AH itself** against any of the
  supported VM backends (Tart on macOS, Lima on macOS/Linux, QEMU on
  Linux, KubeVirt on Kubernetes) using the same orchestrator code path
  the live agent-launch flow already uses.
- Agent-harbor's own dogfood image is just the first consumer of this
  framework — `scripts/dev-vm/stage2-project.sh` becomes a stage
  script invoked by an agent-harbor-shipped `vm-recipe.toml`.

For the layered model and the rationale behind splitting builds into
four cadences see
[ah-vm-image-templates/docs/layered-image-architecture.md](https://github.com/metacraft-labs/ah-vm-image-templates/blob/main/docs/layered-image-architecture.md).
This spec covers the recipe IR for Layer 3 and recipe-driven Layer 4 stage
groups. Artifact selection, warming cadence, and launch integration for Layer
4 remain owned by [Session-Starting-Points.md](Session-Starting-Points.md).

## Goals

- **Zero per-project bespoke shell pipelines.** A project's
  contribution to the build is its `vm-recipe.toml` plus the stage
  scripts it points at. No `m7-dogfood.sh` clones in downstream
  repos.
- **One declarative recipe consumed by AH itself.** The same TOML the
  user reads is the input format the `ah-vm-recipe` crate parses; the
  same `RecipeDriver` orchestrates the build whether it runs from
  `ah vm build` on the developer's laptop, from `ah onboard`, or from
  the auto-build-on-launch path described in §8.
- **Reproducible artifact names and cache keys.** Two builds of the
  same recipe + same base image + same effective stage action scripts +
  same captured inputs produce the same image tag and the same
  content-addressed cache key. Re-runs hit the cache instead of rebuilding.
- **Same shape for AH's own image and external projects.**
  agent-harbor's recipe is no more privileged than codetracer's or
  blocksense's; the dogfood loop and the third-party experience are
  the same code path.
- **First-class to `ah onboard`.** When a user runs `ah onboard` in a
  repo that has no recipe, AH offers to scaffold one from a template
  matching the detected project type. When a recipe exists, `ah
onboard` can offer "build a VM for this project now" as a single-
  command step.
- **Backend-portable.** The recipe is the source of truth; the driver
  knows how to translate `share { host = … }` to `tart --dir`, Lima
  `mounts:`, QEMU `-virtfs`, or a KubeVirt `containerDisk` +
  `ConfigMap` mount.

## Non-goals

- **Layer-1 OS image building (Packer / upstream cloud bases).** That
  belongs to `metacraft/ah-vm-image-templates` and to the upstream
  cloud provider; see
  [Cloud-VM-Base-Images.md §3](Cloud-VM-Base-Images.md#3-base-image-contents).
- **Layer-2 AH-base-image building.** The base image is built once per
  AH release by the Packer pipeline shipped in
  `ah-vm-image-templates`; recipes consume it as input via the
  `[base]` block.
- **Layer-4 artifact policy.** Recipes may declare Layer-4 stages, but
  deciding which branch/ref to materialize, when to warm it, how long to retain
  it, and how to launch tasks from it is covered by
  [Session-Starting-Points.md](Session-Starting-Points.md).
- **Cross-cloud image distribution.** Publishing a Layer-3 image to a
  cloud registry is a thin wrapper around the
  [Cloud-VM-Base-Images.md §5](Cloud-VM-Base-Images.md#5-the-build_image-op-contract)
  pipeline. The recipe declares _where_ to publish; the publishing
  pipeline itself is owned by that spec.

## Recipe file format

A project recipe lives at `<repo-root>/.ah/vm-recipe.toml`. The file
declares everything the build driver needs in these blocks: `[recipe]`
identification, `[base]` parent-image reference, either legacy `[[stage]]`
entries or explicit `[[layer3.stage]]` / `[[layer4.stage]]` groups, `[output]`
tagging and retention, and `[shutdown]` finalize behaviour. A complete schema
follows; a full worked example for the agent-harbor repo appears at the end of
the section.

### `[recipe]` — identification

```toml
[recipe]
# Required. Short stable identifier; appears in cache keys and image
# names. Must match `^[a-z][a-z0-9-]*$`. Convention: project repo's
# canonical name.
name = "agent-harbor"

# Required. One-line human-readable description shown by `ah vm list`
# and `ah vm inspect`.
description = "Agent Harbor dogfood image (Nix devshell + FSKit ext + pre-built test binaries)"

# Required. Template substituted with {project} = recipe.name,
# {family} = base.family, {tag} = the active output tag, {arch} =
# host CPU architecture. The expanded value is the Tart / Lima / etc.
# image name written by the driver.
output_image_pattern = "ah-{family}-{project}"

# Optional. Human-friendly maintainer contact for `ah vm inspect`.
maintainers = ["agent-harbor-devs@metacraft.dev"]
```

The `output_image_pattern` is intentionally template-based: the same
recipe produces `ah-macos-agent-harbor` on a Tart host and
`ah-linux-agent-harbor` on a Lima host, dispatched by `base.family`.

### `[base]` — parent image

```toml
[base]
# Optional (SC10). Substrate kind for the build + run path.
#
#   "vm"           — (default) the recipe targets a virtual-machine
#                    backend (Tart, Lima, QEMU, KubeVirt). `image` is
#                    a VM image alias or a pinned digest understood by
#                    that backend's image registry.
#   "devcontainer" — the recipe targets a Docker / Podman container.
#                    `image` is an OCI image reference (e.g.
#                    `mcr.microsoft.com/devcontainers/base:ubuntu-24.04`
#                    or `debian:12-slim`). `family` is a `linux-*`
#                    identifier (e.g. `linux-debian-12`,
#                    `linux-ubuntu-24.04`). Stages run as `docker
#                    exec` invocations; `[[stage.share]]` blocks become
#                    bind-mounts; `[[stage.host_file]]` blobs are
#                    `docker cp`'d into a per-stage tempdir;
#                    `[[stage.secret]]` values are injected via
#                    `docker exec --env`.
#
# After SC10, the `ah <agent> --sandbox-type devcontainer` runtime
# path uses the SAME pull-RPC topology as `--sandbox-type vm`: the
# server mints a JWT, materializes the BI1 BootstrapPayload, starts a
# container from the project image, and waits for the in-container
# enrollment-daemon to dial back via QUIC. See §"Interaction with
# backends" for the status row and §"In-container bootstrap" for the
# carrier shape.
kind = "vm"

# Required. Either a rolling alias (resolved at build time via the
# backend's image registry) or a pinned digest. Use the alias for
# day-to-day development; CI pipelines pin to digests for full
# reproducibility.
#
# When `kind = "devcontainer"`, this is an OCI reference instead of a
# VM-image alias (e.g. `debian:12-slim`,
# `mcr.microsoft.com/devcontainers/base:ubuntu-24.04`, or a pinned
# `repo@sha256:…` digest).
#
# For VM recipes, `image` MUST be nonempty, at most 4096 bytes, and a
# single line: control characters and the Unicode U+2028/U+2029 line
# separators are rejected. This deliberately preserves backend aliases,
# provider URLs, POSIX qcow2 paths, and Windows VHDX paths.
#
# For devcontainer recipes, `image` MUST additionally be one
# OCI/Dockerfile-safe token of at most 512 bytes. Every character MUST
# be drawn from `[A-Za-z0-9._:/@+\[\]-]`; whitespace, backslashes, and
# Dockerfile syntax are rejected.
image = "ah-macos-tahoe-latest"
# image = "sha256:91d4…ce2a"   # pinned form

# Required. The OS family the recipe expects. The driver refuses to
# run a recipe declared for `macos-tahoe` against a `linux-ubuntu-24.04`
# base. Valid values are managed by ah-vm-image-templates; current
# set: macos-tahoe, macos-sequoia, linux-ubuntu-24.04, linux-ubuntu-22.04,
# linux-debian-12, linux-nixos-24.11.
family = "macos-tahoe"

# Optional (SC27/SC28). For Linux bases only: pick which AH Layer-2
# base image flavor to derive the project image from. SC27 introduced
# the field for VM bases; SC28 extended it to devcontainer bases.
# Valid values:
#
#   "nixos"  — Family A. VM artifact: ah-linux-nixos-base; devcontainer
#              artifact: agent-harbor-nixos-devcontainer-base. Both
#              built from the AH flake's
#              nixosConfigurations.ah-linux-nixos-base-<arch> /
#              packages.<system>.ah-devcontainer-nixos-base outputs.
#              The `ah` binary is pkgs.ah and resolves against the
#              image's own Nix store (no cross-store interpreter
#              mismatch). See packaging/sc27-base-images/nixos/ and
#              packaging/devcontainers/nixos-base/ for the two
#              substrates.
#   "ubuntu" — Family B. VM artifact: ah-linux-ubuntu-base; devcontainer
#              artifact: agent-harbor-ubuntu-devcontainer-base. Both
#              built via Dockerfile that runs install/install.sh --native
#              (static-musl `ah` from apt.agent-harbor.com; no Nix
#              installed). See packaging/sc27-base-images/ubuntu/ and
#              packaging/devcontainers/ubuntu-base/.
#   "hybrid" — SC11 alias (deprecated). Devcontainer-only:
#              agent-harbor-nix-on-ubuntu-base — Ubuntu 24.04 with Nix
#              installed on top. Kept for one release for existing
#              consumers. New recipes should pick "nixos" or "ubuntu".
#              See packaging/devcontainers/nix-on-ubuntu-base/.
#
# Default: "nixos" when `family` starts with `linux-nixos-`, else
# "ubuntu". The flavor must be compatible with `family`: nixos flavor
# requires `linux-nixos-*`; ubuntu flavor requires `linux-ubuntu-*` or
# `linux-debian-*`; hybrid flavor requires `linux-ubuntu-*`. macOS
# bases ignore this field.
flavor = "nixos"

# Optional, VM-only. Defaults to "required". An AH project recipe that
# intentionally boots a shipped Linux base without an enrollment payload while
# constructing a reusable local image may select the value below. This is
# backend-neutral intent: a supporting backend MUST apply the exception before
# the base bootstrap unit runs, preserve caller provisioning data, and keep the
# exception transient so it is not captured in the output image. A backend that
# cannot satisfy those requirements rejects the build. A present but malformed
# carrier remains fatal. Devcontainers reject this field because their
# enrollment carrier is supplied at container start instead.
bootstrap_carrier_policy = "allow-missing-for-local-image-build"

# Optional. SSH user used by VM backends for provisioning and lifecycle
# commands. Omit to use the backend default. Linux AH base images
# expose the sudo-capable `agent` user for project bootstrap stages.
ssh_user = "agent"

# Optional. Resource profile for the transient build VM/container.
# Omitted values use the backend defaults. Recipes that warm
# incremental build caches should declare these explicitly so the
# cache-priming stage does not depend on a small local default.
cpus = 4
memory_mb = 8192
disk_gb = 160

# Optional. Minimum AH binary version required to execute this recipe.
# Driver refuses to run a recipe whose `min_ah_version` is newer than
# the calling `ah` binary, with a clear "upgrade ah" message.
min_ah_version = "1.6.0"
```

### Stage groups and legacy `[[stage]]` entries

A recipe contains one or more stages. New recipes SHOULD use explicit
`[[layer3.stage]]` and `[[layer4.stage]]` groups so the project-image graph and
the starting-point graph are visible in the IR. Existing recipes that declare
top-level `[[stage]]` entries remain valid for backward compatibility; those
legacy stages are interpreted as Layer 3 and cannot be mixed with explicit
Layer groups.

The execution graph is always Layer 3 in source order, followed by Layer 4 in
source order. Each stage runs in a _new_ SSH session against the in-build VM so
that PATH or env changes made by one stage don't silently leak into the next.

```toml
[[stage]]
# Required. Human-readable label; appears in driver progress output
# and forms part of the per-stage cache key. Must be unique within
# the recipe. The name MUST contain 1 to 64 ASCII characters drawn
# from `[A-Za-z0-9._-]` and MUST NOT be `.` or `..`.
name = "bootstrap-from-host-share"

# Required. Path to the executable script (relative to the recipe
# file). The driver scp's the script into the VM and executes it as
# the user named by `user` (defaulting per the platform-aware rule
# below) with the env from `env`. The script's argv is empty — pass
# parameters via env.
script = "scripts/dev-vm/stage2-project.sh"

# Optional. The OS user inside the VM under which the stage script
# runs. Must be one of the users defined by the AH base image
# (`Cloud-VM-Base-Images.md §3`): `agent`, `ah-enroll`, `admin`,
# `root`, or a project-defined custom user the prior stages have
# created. Platform-aware defaults: on Linux bases the default is
# `agent` (UID 605, sudo NOPASSWD for the AH bootstrap path); on
# macOS bases the default is `admin` (the only interactive user the
# Tahoe image ships); on Windows bases the default is `agent`.
# `root` is accepted but discouraged — prefer a stage that uses
# `sudo` for the single command that needs it.
user = "admin"

# Optional. Expression evaluated at recipe-resolution time; the
# stage is skipped (and its cache_key_inputs contribute nothing to
# the key) when the expression evaluates false. Grammar:
#
#   expr      := atom ( ('&&' | '||') atom )*
#   atom      := '(' expr ')' | comparison | '!' atom
#   comparison := identifier '==' string-literal
#   identifier := 'platform' | 'family' | 'arch' | 'backend'
#
# Identifier values:
#   platform : "macos" | "linux" | "windows"
#   family   : the active `base.family` (e.g. "macos-tahoe",
#              "linux-ubuntu-24.04")
#   arch     : "aarch64" | "x86_64"
#   backend  : "tart" | "lima" | "qemu" | "kubevirt"
#
# Example (a stage that only runs on Apple-silicon Tart hosts):
#   only_if = "platform == \"macos\" && arch == \"aarch64\" && backend == \"tart\""
#
# Omitted `only_if` is equivalent to `only_if = "true"` — the stage
# always runs.
only_if = "platform == \"macos\""

# Optional. Per-stage timeout. Default: 1800 (30 min). Stages that
# legitimately take longer (e.g. cold nixpkgs binary cache build)
# raise this explicitly. Use `timeout_secs = 0` only when the stage
# has no static execution budget and must run until completion/failure.
timeout_secs = 7200

# Optional. Globs whose content hash feeds the per-stage cache-key
# input. The whole recipe TOML is always part of the key; this lets
# the driver invalidate a single stage when its real inputs change
# without re-running the cheap stages above it. Hashing is sha256
# over the sorted file list + sorted (path, blob-sha) tuples.
#
# Placed here (before the env / secret / host_file / share
# sub-tables) so the strict-TOML reader attaches it to the
# enclosing `[[stage]]`, not to the most recent `[[stage.share]]`
# table.
#
# IMPORTANT — transitive script dependencies. If the stage script
# `source`s (or `.`-includes) any helper file, the recipe author
# MUST list every such helper here. Two recipes with identical
# top-level scripts can otherwise collide on the cache key while
# producing different images. The driver SHOULD emit a warning
# (not an error) at build time if it detects `source` / `.`
# directives in a stage script whose targets are not covered by
# `cache_key_inputs`. When in doubt, glob the whole helper tree
# (e.g. `"scripts/dev-vm/lib/**"`).
cache_key_inputs = [
  "flake.lock",
  "Cargo.lock",
  "scripts/dev-vm/stage2-project.sh",
  "scripts/dev-vm/lib/**",
]

# Optional. Extra environment exposed to the stage script. Inherits
# from the driver's env unless the key is set here. Driver-managed
# vars (AH_*, the per-VM ip + hostname) are always present. Values
# here are LITERAL strings; for host-process secrets see
# `[[stage.secret]]` below.
[stage.env]
APPLE_DEVELOPMENT_TEAM = "22N368X833"
NIX_BUILD_JOBS = "auto"

# Optional. Repeatable. Host-process secrets exposed to the stage
# without writing them to the recipe TOML or to the final image.
# Each entry MUST specify exactly one source — `host_env` (read from
# the calling shell's environment) OR `host_file` (read from a path
# on the host filesystem at recipe-resolution time) — and MUST
# specify `expose_as`, the env-var name the stage script reads. The
# driver evaluates the source on the host, transmits the value to
# the VM over the existing SSH channel, exports it into the stage's
# env, and SCRUBS it from process state before the next stage runs.
# Secrets NEVER land on the final image (BI3 hygiene): they live
# only in the in-stage process env, not in any tempfile, not in any
# stage script's argv.
#
# A `host_env` whose env var is unset on the host aborts the build
# with a clear `secret <name>: env $FOO unset` message UNLESS
# `optional = true`, in which case the var is simply absent from
# the stage env.
[[stage.secret]]
host_env = "CODESIGN_IDENTITY"
expose_as = "CODESIGN_IDENTITY"

[[stage.secret]]
host_env = "CSC_NAME"
expose_as = "CSC_NAME"
optional = true

[[stage.secret]]
host_file = "~/.ah-codesign-p12-password"
expose_as = "AH_CODESIGN_P12_PASSWORD"

# Optional. Repeatable. Host file blobs that the driver scp's into a
# per-stage VM tempdir (created at `/tmp/ah-vm-build-<stage>/`)
# BEFORE the stage runs and deletes AFTER the stage completes
# (success or failure). Use this for binary blobs the stage needs
# but that must not bake into the image: the Apple developer .p12
# certificate, an SSH key only needed for a one-shot clone, etc.
# `source` supports `${VAR}` and `${VAR:-fallback}` host-environment
# interpolation. `${VAR}` requires a set variable. The `:-` form uses its
# literal fallback when the variable is unset or empty; after interpolation,
# relative paths (including relative fallbacks) are resolved from the recipe
# root. For example, `${AH_STAGED:-target}/debug/ah` names
# `<recipe-root>/target/debug/ah` unless `AH_STAGED` is set. Fallbacks are
# literal path fragments: nested interpolation and other shell
# parameter-expansion operators are rejected rather than executed or treated
# as path text. Only `~` and `~/` home expansion are supported. A source, or
# any other path, that leads outside the checkout is refused (see "Secret +
# host-file hygiene", item 5); the `~`, absolute and secret forms in the
# examples here show the syntax only.
#
# The driver fails the build if a required `source` variable is unset, the
# interpolation is malformed, or the resolved source is not a readable regular
# file. An optional source is omitted only when its required variable is unset
# or its resolved path is absent; malformed, non-file, and unreadable optional
# sources still fail. VM transfer, devcontainer context materialization, and
# content cache hashing use the same resolved path and absence rules. `dest` is
# the in-VM absolute path; `mode` is
# the chmod octal applied after scp (default `0600`). `strip = true`
# asks the driver to run `strip --strip-all` on the copied blob before
# transfer/materialization; use it only for executable override blobs
# where debug symbols are not needed inside the VM/container.
#
# By default, host-file bytes participate in the recipe cache key
# (`cache_key = "content"`). Generated carrier files whose semantic
# identity is already represented elsewhere in the recipe cache key
# may set `cache_key = "metadata"` so nondeterministic archive headers
# do not force rebuilds. Do not use metadata-only mode for ordinary
# inputs, credentials, or tools whose bytes can change stage behavior.
[[stage.host_file]]
source = "${AH_CODESIGN_P12}"   # required host-environment substitution
dest = "/tmp/apple-dev.p12"
mode = "0600"

# Optional. Host-side directory exposed inside the VM as a virtio-fs
# share (Tart `--dir tag:path:ro`, Lima `mounts:`, QEMU `-virtfs`,
# KubeVirt `ConfigMap` mount). The stage script reads from the
# `tag` mount point (Tart: `/Volumes/My Shared Files/<tag>`; Lima:
# the configured mountpoint). Multiple shares per stage are
# supported via repeated `[[stage.share]]` tables.
[[stage.share]]
host = "."        # relative to recipe file (repo root)
tag = "host-ah"   # mount tag inside the VM
mode = "ro"       # ro | rw

```

The explicit form uses the same stage fields, plus a required idempotence
contract:

```toml
[[layer3.stage]]
name = "project-image"
script = "stages/layer3-repair.sh" # legacy anchor; repair is authoritative below

[layer3.stage.idempotence.check]
script = "stages/layer3-check.sh"

[layer3.stage.idempotence.repair]
script = "stages/layer3-repair.sh"

[layer3.stage.idempotence.verify]
script = "stages/layer3-verify.sh"

[[layer4.stage]]
name = "branch-starting-point"
script = "stages/layer4-repair.sh"

[layer4.stage.idempotence.check]
script = "stages/layer4-check.sh"

[layer4.stage.idempotence.repair]
script = "stages/layer4-repair.sh"

[layer4.stage.idempotence.verify]
script = "stages/layer4-verify.sh"
```

For explicit Layer-3 and Layer-4 groups, every stage MUST declare
`check`, `repair` (or the TOML alias `install`), and `verify` actions under
`[stage.idempotence]`. Lowering implementations execute the contract as:

1. Run `check`.
2. If `check` exits non-zero, run `repair`.
3. Run `verify`.

This makes retries portable: a stage can prove that its post-condition is
already satisfied, repair drift, and verify the result without depending on
which provider or attempt ran before it. Legacy stages that omit
`[stage.idempotence]` still run `stage.script` once and rely on the script's
exit status; they are preserved for existing recipes but are not considered the
preferred cross-provider IR.

A recipe MAY declare any number of stages. Stages run **serially** by default
(the driver provides no parallel-stage primitive at this release; ordering is
the recipe author's responsibility). Each stage sees the cumulative side
effects of every prior stage that ran on this VM clone, because each stage runs
against the same boot of the same VM that the prior stages mutated.

### Project components vs substrate wrappers

The recipe schema intentionally keeps stage composition simple: a
stage points at one executable script, and the script may source
smaller project-owned components. Recipe authors SHOULD use that
script structure to separate:

- **Project components** — reusable logic that is independent of the
  VM/container substrate once a readable source checkout and writable
  guest-local workspace exist. Examples: cloning/copying the project
  into the guest workspace, initializing private submodules from the
  source share, warming the Nix devshell, running package-manager
  installs, and verifying project files.
- **Substrate wrappers** — the thin stage scripts that resolve
  mount/share locations, pick the guest user/home, install or repair
  substrate-specific binaries, handle macOS codesigning/FSKit
  activation, wire Linux FUSE/ZFS/Btrfs prerequisites, or integrate
  with a container PID-1/service-manager model.

Any script sourced by a stage wrapper is a transitive build input and
MUST be listed in that stage's `cache_key_inputs`. For example,
agent-harbor's macOS wrapper sources
`scripts/dev-vm/stages/agent-harbor-project-common.sh`, so both the
wrapper and the shared component appear in the live recipe cache key.

Project recipes SHOULD treat host shares as bounded source inputs, not
as the writable workspace and not as the Layer-4 dirty-state transport.
For normal Layer-3 project-image builds, the stage should clone or
fetch VCS objects from the read-only source share into a guest-local
workspace. Runtime starting-point provisioning is owned by
[Session-Starting-Points.md](Session-Starting-Points.md); dirty
cross-environment state is transferred by `ah-workspace-delta` through
the target environment's delta application surface, not by copying a
mounted host checkout. Recipe-driven Layer-4 materialization may copy
the serialized delta as a stage input, while long-lived targets expose
the same operation through REST. In all cases the target workspace MUST
first be materialized at the delta ancestor/resolved starting-point ref
before the delta is applied; applying a dirty delta over whatever source
state happened to be present in the project image is invalid. The
portable convention is:

```toml
[stage.env]
AH_PROJECT_SOURCE_ROOT = "/mnt/src"        # read-only source share
AH_PROJECT_BUILD_ROOT = "/home/agent/app"  # guest-local writable checkout

[[stage.share]]
host = "."
tag = "src"
mode = "ro"
```

Stage scripts may support an explicit in-place mode for environments
that intentionally mount the host checkout read-write, but that mode
MUST be opt-in and MUST NOT be the default for devcontainers. In
particular, AH devcontainer recipes must avoid writing Linux build
artifacts into macOS or Windows host filesystems; use a guest-local
`AH_PROJECT_BUILD_ROOT` instead.

For cross-OS execution, the recipe validator rejects writable host-source
shares (`[[stage.share]].mode = "rw"`). Read-only source carriers, copied
host-file inputs, and serialized workspace deltas remain allowed because they
do not depend on direct write-through semantics into the host checkout.

### Secret + host-file hygiene

The `[[stage.secret]]` and `[[stage.host_file]]` mechanisms exist
specifically so private host-side material (Apple codesign passwords,
private signing certs, OAuth bot tokens) can drive a stage without
being baked into the resulting Layer-3 image. The driver guarantees:

1. Secret VALUES never appear in the recipe TOML, in the cache-key
   stream, in the build report, or in stage-script argv. Only the
   env-var NAME and the `host_file` PATH are part of the recipe.
2. `host_file` blobs land in a per-stage tempdir
   (`/tmp/ah-vm-build-<stage>/`) created mode `0700` and owned by
   the stage's `user`. When `strip = true`, the driver strips the
   copied blob before transfer/materialization so large local debug
   executables do not dominate VM upload or devcontainer build
   contexts. The tempdir is removed on stage completion regardless of
   exit status.
3. The final image-snapshot step runs AFTER `[shutdown].finalize_script`
   and AFTER per-stage tempdir cleanup, so any forgotten secret
   material reachable only via a tempdir path is gone before the
   snapshot is taken.
4. `[[stage.host_file]].dest` MUST be under `/tmp/`,
   `/var/tmp/`, or the stage user's home; the driver rejects paths
   under `/etc`, `/usr`, `/opt`, `/Applications`, or `/Library` to
   avoid accidental persistence into the image.
5. A repository recipe that names anything outside its checkout is
   refused until the user's consent can be given. This applies the
   repository-scope rule of
   [Configuration.md § "Trust-tiered secret-shielding sources"](Configuration.md#trust-tiered-secret-shielding-sources)
   to recipes: a repository may name only paths beneath its checkout,
   and anything wider needs the user's consent, which no version gives
   yet. The checkout is the nearest folder at or above the recipe root
   that holds `.git`, `.hg` or `.jj`, otherwise the recipe root. A
   folder found at or above the user's home folder does not count, so a
   home kept as a checkout does not make all of it inside; the recipe
   root is the checkout then.
   - **Outside** is any `host_file` source, secret `host_file`, stage or
     finalize script, cache input, share or sibling `Dockerfile` that
     resolves outside the checkout (by `~`, an absolute path, `..`, a
     variable or a link), a secret `host_env` that is set, and a link
     whose target leaves the checkout inside a share or cache input.
     An unset variable without a fallback reads as nothing: `${UNSET}/ah`
     names `/ah`, refused when it exists and passing when it does not. A
     cache input glob is bounded by the folder before its first glob
     character, and a `..` after that character is refused. A named
     file reached through a link that stays inside is refused as well,
     since the copy follows no link. A link is judged by its real target
     when it resolves. In a recipe root that Git does not take for a
     repository, a `.git` file or link leading outside is refused. A link
     elsewhere in the repository does not count.
   - The refusal comes after the recipe is parsed and before any runtime
     is reached or any named file is opened. `ah vm build`,
     `ah vm rebuild` and `ah vm starting-point` exit with status 3, and
     their error message begins with `approval_required`. Branch
     maintenance, which runs `ah vm starting-point`, records the exit
     status and the first 2,048 characters of that message with the
     failed refresh; it returns no `approval_required` code of its own. The message names every
     reference as written and as resolved, with its stage. Recipe text in
     it is escaped (control and bidirectional characters become `\u{..}`)
     and never shortened.
   - The copy checks again. Each recipe-named file is opened from the
     checkout one component at a time, following no link, and a
     non-regular file is refused. VM transfers send a private copy taken
     through that descriptor, never the live path, so a program in an
     earlier stage cannot redirect a later copy. On Windows the components
     are checked for links first and the file is opened after, so a link
     made between the two steps is not caught there.
   - An optional host file that is not there is left out of the image,
     and the `ah vm` commands say so on stderr.

### `[output]` — tagging, retention, publication

```toml
[output]
# Required. List of tag names applied to the finalized image. The
# driver writes one image per tag (cheap, since they're Tart links /
# Lima symlinks). Conventional tags: "latest" (the head of green
# builds), "dirty" (working-tree-dirty builds), version pins like
# "1.6.0", commit SHAs.
tags = ["latest"]

# Optional. Retention policy for old image revisions. Both forms can
# be combined (the more permissive wins).
#   keep_count = N      — keep the N most-recently-built revisions
#   keep_for   = "DUR"  — keep anything built within DUR
retention = { keep_count = 5, keep_for = "30d" }

# Optional. Non-secret runtime environment persisted into the finalized
# image. Use this for stable project selectors such as devshell names.
# Review-capable project images SHOULD choose a shell that can run the
# complete project test suite; for agent-harbor itself this is .#ci.
# Do not put credentials here; use runtime env/secrets or forwarded
# sockets for secrets.
[output.env]
AH_NIX_DEVSHELL = "ci"
AH_AGENT_NIX_DEVELOP = "auto"

# Optional. Cloud destinations to push the finalized image to. Each
# entry is the published-image name + the channel; the actual push is
# `ah vm push` (see CLI section). Recipes that publish nothing omit
# this block.
[[output.publish]]
destination = "ghcr.io/agent-harbor/agent-harbor-dev-vm"
channel = "stable"
arch = "aarch64"
```

The `publish` block is a recipe-declared _target_; the actual upload
is gated behind the operator running `ah vm push` (or the CI pipeline
calling it). The driver does not publish on every `ah vm build`.

### `[shutdown]` — finalize / cleanup

```toml
[shutdown]
# Optional. How long to wait for a graceful ACPI shutdown before
# force-killing the VM. Default: 60.
graceful_timeout_secs = 60

# Optional. A finalize script that runs inside the VM right before
# the driver issues the shutdown command. Used for one-shot
# cleanup that should NOT live in the last stage (e.g. clearing
# transient nix-build artifacts, resetting persistent state that
# the agent process would otherwise inherit).
#
# Runs as the LAST stage's `user` by default (so it has access to
# the same home directory + sudo rights the build was using); set
# `finalize_user = "<user>"` to override.
finalize_script = "scripts/dev-vm/finalize.sh"
# finalize_user = "root"
```

### Complete example: agent-harbor

```toml
# .ah/vm-recipe.toml in the agent-harbor repository.

[recipe]
name = "agent-harbor"
description = "Nix devshell + FSKit ext + cargo test binaries pre-warmed"
output_image_pattern = "ah-{family}-{project}"
maintainers = ["agent-harbor-devs@metacraft.dev"]

[base]
image = "ah-macos-tahoe-latest"
family = "macos-tahoe"
min_ah_version = "1.6.0"

# Stage 1: macOS/Tart wrapper around the shared Agent Harbor project
# component. The wrapper resolves the Tart share path, handles macOS
# binary/signing/trust-store details, and then delegates checkout +
# submodule setup to agent-harbor-project-common.sh.
[[stage]]
name = "bootstrap-from-host-share"
script = "scripts/dev-vm/stages/agent-harbor-bootstrap.sh"
user = "admin"                 # macOS Tahoe interactive user (see §3)
only_if = "platform == \"macos\""
timeout_secs = 7200

# Cache-key inputs MUST appear before any sub-table (env/secret/
# host_file/share) so the strict-TOML reader attaches them to the
# enclosing [[stage]], not to the most recent sub-table.
cache_key_inputs = [
  "flake.lock",
  "flake.nix",
  "Cargo.lock",
  "yarn.lock",
  "scripts/dev-vm/stages/agent-harbor-bootstrap.sh",
  "scripts/dev-vm/stages/agent-harbor-project-common.sh",
  "crates/agentharborfs-fskit-extension/**",
]

[stage.env]
APPLE_DEVELOPMENT_TEAM = "22N368X833"
APPLE_PROVISIONING_PROFILE = "Agent_Harbor_Development"

# Codesign-shim env: read from the developer's shell so the literal
# values never land in the recipe (and never bake into the image).
[[stage.secret]]
host_env = "CODESIGN_IDENTITY"
expose_as = "CODESIGN_IDENTITY"

[[stage.secret]]
host_env = "CSC_NAME"
expose_as = "CSC_NAME"
optional = true

[[stage.secret]]
host_file = "~/.ah-codesign-p12-password"
expose_as = "AH_CODESIGN_P12_PASSWORD"

# The .p12 cert blob itself: scp'd into a per-stage tempdir, mode
# 0600, removed after the stage runs. Never persisted on the image.
[[stage.host_file]]
source = "${AH_CODESIGN_P12}"
dest = "/tmp/apple-dev.p12"
mode = "0600"

[[stage.share]]
host = "."
tag = "host-ah"
mode = "ro"

# Stage 2: build every cargo helper binary the workspace tests
# depend on, so the in-VM developer flow doesn't pay the ~5 min
# cold-cargo cost on its first `just test` invocation.
[[stage]]
name = "build-test-binaries"
script = "scripts/dev-vm/build-rust-test-binaries.sh"
user = "admin"
timeout_secs = 3600

cache_key_inputs = [
  "Cargo.lock",
  "crates/**/Cargo.toml",
  "scripts/dev-vm/build-rust-test-binaries.sh",
]

[output]
tags = ["latest"]
retention = { keep_count = 3, keep_for = "14d" }

[shutdown]
graceful_timeout_secs = 90
```

## CLI surface

`ah vm` already exposes lifecycle subcommands (`list`, `start`,
`stop`, `delete`, `snapshot`); the recipe-driven build adds the
following subcommands. They share the existing `--orchestrator`
flag for backend selection.

| Subcommand                        | Summary                                                                                                                                                                                                                             | Example                                                                                |
| --------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------- |
| `ah vm build`                     | Execute the recipe, producing a Layer-3 image                                                                                                                                                                                       | `ah vm build --recipe .ah/vm-recipe.toml --backend tart --tag latest`                  |
| `ah vm build --from-stage <NAME>` | Force re-run from a specific stage; skip cache hits ONLY for that stage and every stage after it                                                                                                                                    | `ah vm build --from-stage build-test-binaries`                                         |
| `ah vm rebuild [RECIPE]`          | Alias for `ah vm build --no-cache`; convenience for "I want a fresh full build".                                                                                                                                                    | `ah vm rebuild`                                                                        |
| `ah vm list --family <FAMILY>`    | List local Layer-3 images, optionally filtered by family                                                                                                                                                                            | `ah vm list --family macos-tahoe`                                                      |
| `ah vm shell IMAGE [--user USER]` | Boot the image, ssh in for debugging, shut it down on exit. The `--user` selector defaults to the same platform-aware rule as `[[stage]].user`. Useful for poking at a finished image without re-running its recipe.                | `ah vm shell ah-macos-agent-harbor:latest --user admin`                                |
| `ah vm import PATH --as NAME`     | Sideload a prebuilt artifact (qcow2 file, OVF directory, Tart bundle, KubeVirt DataVolume export) into the local image store under the given name, recording its embedded cache key (or `none` if the artifact has no AH metadata). | `ah vm import ~/Downloads/macos-tahoe.qcow2 --as ah-macos-tahoe-imported`              |
| `ah vm gc`                        | Apply the recipe's retention policy to local images                                                                                                                                                                                 | `ah vm gc --keep 3 --older-than 14d --dry-run`                                         |
| `ah vm promote IMAGE --to TAG`    | Repoint a rolling alias (e.g. promote `ah-macos-agent-harbor@sha-…` to `latest`)                                                                                                                                                    | `ah vm promote ah-macos-agent-harbor@sha256:abc… --to latest`                          |
| `ah vm inspect IMAGE`             | Print recipe provenance, cache key, base image lineage                                                                                                                                                                              | `ah vm inspect ah-macos-agent-harbor:latest`                                           |
| `ah vm push IMAGE --to REGISTRY`  | Upload via the Cloud-VM-Base-Images §5 pipeline                                                                                                                                                                                     | `ah vm push ah-macos-agent-harbor:1.6.0 --to ghcr.io/agent-harbor/agent-harbor-dev-vm` |

Detailed flag set:

```
ah vm build
  --recipe <PATH>          # default: walk up from cwd looking for .ah/vm-recipe.toml
  --backend <NAME>         # default: derived from base.family
  --tag <NAME>             # override the tag for this build
  --cache-from <IMAGE>     # seed the cache with another image's stage results
  --no-cache               # force every stage to re-run
  --from-stage <NAME>      # bypass the cache for the named stage and every stage after it;
                           # earlier stages may still hit the cache. Selective rebuild.
  --keep-on-failure        # leave the build VM around for debugging (overrides AH_VM_BUILD_KEEP_ON_FAILURE)
  --auto                   # non-interactive; assume "yes" for all prompts

ah vm rebuild [RECIPE]     # alias for `ah vm build --no-cache`

ah vm shell <IMAGE>
  --user <USER>            # override the platform-aware default; defaults to admin on macOS,
                           # agent on Linux/Windows
  --tag <NAME>             # operate on a specific tag (default: the image's `latest`)

ah vm import <PATH>
  --as <NAME>              # required: the in-store name the import lands under
  --backend <NAME>         # optional: choose the backend whose store the import lands in
                           # (default: derived from the artifact's format)

ah vm gc
  --keep <N>               # override the recipe's keep_count
  --older-than <DUR>       # override the recipe's keep_for
  --dry-run                # print what would be deleted, exit 0

ah vm inspect
  --recipe                 # print the recipe TOML embedded in the image
  --cache-key              # print just the cache key
  --json                   # machine-readable output
```

`--recipe` and `--cache-key` are mutually exclusive projections. In JSON
mode every successful output is a versioned object, including `found=false`
for an absent image; the projection is never emitted as bare TOML or a bare
JSON string. Normal inspection verifies the backend content digest, validates
canonical starting-point artifact metadata, and walks the persisted base
lineage before rendering it. Backend read failures, conflicting active
provenance, and incomplete or type-inconsistent lineage fail closed. For
file-backed VM providers the digest can require hashing the complete image.
Current builds persist the exact validated recipe TOML, capped at 1 MiB, in
the local immutable artifact catalog used as the SC4 fallback. Host secret
values resolved through `[[stage.secret]]` are never substituted into the
stored bytes; user-authored literals are retained verbatim and must not contain
secrets. Provider-native embedded-metadata readers remain outstanding.

## Build driver semantics

The `RecipeDriver` (new crate `ah-vm-recipe`, see [SC4] in
[AH-Server-Consolidation.plan.org](../milestones/AH-Server-Consolidation.plan.org))
executes a build as a strict sequence:

1. **Parse + validate recipe.** Schema errors abort with line/column
   pointing into the TOML.
2. **Compute cache key.** sha256 over: base image digest, recipe
   TOML content, every effective stage action script's file contents
   (`check`, `repair`, `verify`, or legacy `script`), every
   `cache_key_inputs` glob expansion (sorted), AH binary version,
   host architecture. The result is the driver's primary cache key.
3. **Cache lookup.** If a local image already exists with this cache
   key embedded in its metadata, the driver re-tags it under the
   requested tag and exits without booting a VM. `--no-cache`
   short-circuits this step.
4. **Resolve base image.** If `base.image` is a rolling alias, the
   driver consults the backend's image registry to materialize it
   into a pinned digest. The driver then `clone`s the base into the
   working build name (`<output_image_pattern>-build-<timestamp>`).
5. **Boot the build VM.** Using the backend's `create_vm`-and-`start`
   path with `[[stage.share]]` mounts attached.
6. **Wait for SSH.** Identical to `scripts/dev-vm/lib/vm-exec.sh`'s
   `wait_for_ssh`; the driver provides a single SSH key it generated
   for this build and tears it down at finalization.
7. **Run the shared stage graph serially.** The normalized graph is
   legacy Layer-3 `[[stage]]` entries or explicit `[[layer3.stage]]`
   entries, followed by explicit `[[layer4.stage]]` entries. Each stage:
   1. Evaluates `only_if` against the resolved context (platform,
      family, arch, backend). If the expression is false the stage
      is SKIPPED — no SSH session opens, no cache_key_inputs are
      hashed, and the stage contributes nothing to the cache key.
      The driver logs `stage <name>: skipped (only_if=false)`.
   2. Opens a fresh SSH session as the user named by `user` (default
      per the platform-aware rule in §"Stage groups and legacy `[[stage]]`
      entries").
   3. Resolves every `[[stage.secret]]` on the host (reads the env
      var or file blob; aborts the build with a descriptive error
      if a required source is missing).
   4. Creates the per-stage tempdir `/tmp/ah-vm-build-<stage>/`
      (mode `0700`, owned by `user`); SCPs every
      `[[stage.host_file]].source` into the declared `dest`,
      `chmod`s to the declared `mode`.
   5. Exports driver-managed env (`AH_VM_BUILD_VM=<name>`,
      `AH_VM_BUILD_IP=<addr>`, the user-declared `[stage.env]`,
      the resolved `[[stage.secret]]` values keyed by `expose_as`).
   6. Materializes the effective action scripts into the per-stage tempdir.
      Legacy stages get `/tmp/ah-vm-build-<stage>/script.sh`; explicit
      idempotent stages get `check.sh`, `repair.sh`, and `verify.sh`.
   7. Runs the effective stage action. Legacy stages execute `script.sh` once.
      Explicit idempotent stages execute `check`; run `repair` only when
      `check` exits non-zero; then execute `verify`.
   8. Streams stdout/stderr to the driver's progress log with the
      stage name as a prefix.
   9. On completion (success or failure) deletes the per-stage
      tempdir, unsets the resolved secrets from the next stage's
      env carrier.
   10. Aborts on non-zero exit (see failure handling below).
8. **Run `[shutdown].finalize_script`** if present, then issue a
   graceful shutdown (ACPI on Linux, `shutdown -h now` over SSH on
   macOS) with a `graceful_timeout_secs` budget; force-kill on
   timeout.
9. **Snapshot / finalize.** Backend-specific: Tart uses the existing
   stopped VM as the image (no separate snapshot step); Lima
   `limactl stop` + a clone-and-promote step on the qcow2; QEMU
   `qemu-img convert` into
   the qcow2 cache. The recipe's cache key is written into the
   image's metadata so later builds can find it.
10. **Apply tags.** One link/clone per `[output.tags]` entry pointing
    at the finalized image content.
11. **Optionally produce a `-running` variant.** On Tart only:
    re-boot the just-finalized image, allow its agentic services
    (the `ah server enrollment-agent` LaunchDaemon, the FSKit
    extension activation) to come up, then `tart suspend` and
    finalize the suspended state as `<image>-running`. This lets
    `ah agent start --sandbox vm --project-image …-running` skip the
    ~30-second cold boot for interactive sessions. The variant is
    opt-in via `[output].produce_running_variant = true`.

### Dockerfile / BuildKit lowering

For `base.kind = "devcontainer"` recipes without a sibling hand-authored
Dockerfile, the devcontainer path lowers the same normalized stage graph into a
generated Dockerfile. Legacy stages render as one copied script plus one `RUN`
step, preserving existing devcontainer behavior. Explicit idempotent stages
render all three action scripts and a `RUN sh -eu -c 'if ! check; then repair;
fi; verify'` command with the same stage environment that VM execution would
provide. The generated order is always Layer 3 first, then Layer 4.

Only portable stage metadata is represented in Dockerfile/BuildKit lowering.
Stages that require runtime-only inputs such as host shares or secrets remain on
the existing Docker/container execution path rather than being silently
flattened into a static image build.

### Temporary cloud VM execution plan

The recipe crate also exposes a provider-neutral cloud build plan. The plan is
not a provider-specific image builder yet; it records the parent image, family,
Linux flavor, requested worker resources, output tags, and the ordered
Layer-3/Layer-4 stage graph with each stage's idempotence action scripts, user,
`only_if`, timeout, env, secret references, host-file carriers, and shares.
Cloud adapters consume this structured plan to create a temporary VM, execute
the same check/repair/verify graph inside it, snapshot the resulting image, and
tear the worker down. Plan construction runs cross-OS portability validation up
front, so writable host-source mounts are rejected before any temporary cloud
resource is created.

### Failure handling

- A non-zero stage exit aborts the build. The driver:
  - Prints the stage's tail-50 lines + the stage script path.
  - Either destroys the build VM (default) or leaves it powered on
    with SSH still open when `--keep-on-failure` or the env var
    `AH_VM_BUILD_KEEP_ON_FAILURE=1` is set. The retained VM is
    named `<output_image_pattern>-build-failed-<timestamp>` and the
    driver prints the exact `ssh admin@<ip>` invocation to re-enter
    it.
- A stage that exceeds its nonzero `timeout_secs` is treated as failure;
  the same retain-on-failure rules apply. `timeout_secs = 0` disables
  the stage execution timeout.
- Driver-internal failures (e.g. backend `clone` itself errored)
  abort before any stage runs and never leave a half-built VM
  behind.
- The driver writes a structured `build-report.json` next to the
  cache key file (in the AH data dir) describing each stage's
  exit code, duration, captured stdout/stderr file paths, and the
  final outcome.

## Cache key composition

The cache key is the sha256 of a deterministic byte stream built from,
in this order:

1. The **content digest of the resolved base image** — NOT its name.
   `base.image` is first resolved against the backend's image
   registry (alias → pinned name), then converted to a backend-native
   content digest (`tart digest <image>` on Tart, the qcow2 file's
   `sha256` on QEMU/Lima, the OCI manifest digest on KubeVirt). A
   recipe whose `base.image = "ah-macos-tahoe-latest"` is rebuilt
   against a freshly republished base image MUST get a different
   cache key even though the alias string is unchanged.
2. The verbatim bytes of the recipe TOML file.
3. For each stage that survives `only_if` resolution, in source order:
   - The stage name.
   - The resolved `user` (after platform-aware defaulting).
   - The bytes of the stage script file.
   - The sorted list of `(path, blob-sha256)` tuples for the union of
     `cache_key_inputs` globs (each glob expanded with `glob` /
     `globwalk` semantics, sorted, deduplicated).
   - For each `[[stage.host_file]]`: the `(dest, mode, strip,
cache_key mode, blob marker)` tuple. In the default
     `cache_key = "content"` mode the marker is `blob-sha256 of the
host source`; host-file CONTENT IS hashed because it materially
     changes the stage's behaviour. In `cache_key = "metadata"` mode
     the marker is a stable metadata sentinel; this mode is reserved
     for generated carrier files whose semantic identity is already
     represented elsewhere. Secret VALUES are NOT hashed (only the
     env-var name and the recipe-author's choice of `host_env` /
     `host_file` source are part of the key, via point 2 above).
4. The **SHA-256 of the AH binary's own content** — resolvable by
   running `ah --self-digest` (a new driver dependency: SC4 must add
   the subcommand). A package version bump that ships a binary with
   identical content (rare but possible) reuses the cache; a
   nightly build that ships a new binary under the same
   `CARGO_PKG_VERSION` invalidates it. The legacy fallback (the
   `env!("CARGO_PKG_VERSION")` literal) is used only when
   `--self-digest` is unavailable, and the driver warns when this
   happens.
5. The host CPU architecture (`aarch64` / `x86_64`).
6. The target backend identifier (`tart`, `lima`, `qemu`, `kubevirt`).

The same cache key produced twice on the same host means the second
build re-tags an existing image instead of running anything. The same
key produced on two different hosts can also be reused via
`--cache-from`, which probes the named image for an embedded cache
key match before falling through to a real build.

The key is intentionally **agnostic of the working tree's commit
SHA**. A "dirty" build can still hit the cache when the only thing
that differs from the cached build is files that no stage's
`cache_key_inputs` covers. Authors that want to be strict about this
should add the relevant globs to the stages that consume them.

### Transitive script dependencies

A recurring foot-gun: two recipes with byte-identical top-level stage
scripts produce the same cache key, but the scripts `source` a
helper (`source $SCRIPT_DIR/lib/vm-exec.sh` is the canonical
agent-harbor example) whose CONTENT differs between checkouts. The
driver would happily reuse the older image's cache key even though
the helper changed behaviour mid-build. To prevent this:

- **Recipe authors MUST list every helper script in
  `cache_key_inputs`.** When in doubt, use a wide glob over the
  helpers directory (`scripts/dev-vm/lib/**.sh`,
  `.ah/build-stages/lib/**`).
- **The driver SHOULD scan each stage script** at parse time for
  `source` / `.` directives (a simple regex; false positives are
  acceptable). For every detected sourced path that is not covered
  by any `cache_key_inputs` glob, the driver emits a warning
  (`stage <name>: source $X not covered by cache_key_inputs; cache
may stale`) but does NOT fail the build. This keeps recipe
  authoring permissive while flagging the foot-gun where it
  happens.
- **Example.** The agent-harbor stage script does `source
$SCRIPT_DIR/lib/vm-exec.sh`. The recipe's `cache_key_inputs`
  MUST therefore include `scripts/dev-vm/lib/**` (or at minimum
  `scripts/dev-vm/lib/vm-exec.sh`). The complete-example recipe
  earlier in this document follows this rule.

## Auto-build on session launch

When the user runs `ah <agent> --sandbox vm` from inside a repo,
the launcher (`crates/ah-cli/src/agent/start.rs::run_vm_task`):

1. Walks up from the current working directory looking for
   `.ah/vm-recipe.toml`. The first match is the recipe for this
   session.
2. Computes the recipe's cache key (per §7) and consults the local
   image store for a Layer-3 image tagged either `latest` (or the
   tag the user passed with `--project-image-tag`) **whose embedded
   cache key matches**.
3. If a match exists, launches the session against that image.
4. If no match exists:
   - With `--auto-build-vm` (or the config key
     `vm.autoBuildProjectImage = true`), the launcher silently runs
     `ah vm build --recipe <discovered-recipe>` and proceeds.
   - Without it, the launcher prompts: _"No matching project image
     found for `<repo>`. Build one now? [Y/n/never]"_. `never`
     records a per-repo opt-out in the AH config.
5. The discovered recipe path is then passed to the QUIC
   `LaunchSession` payload as `project_image = <name>:<tag>` so the
   in-VM `ah` knows which Layer-3 image it is dispatching against.

### Recipe discovery rules

- Stop walking at the first ancestor that contains `.git/`,
  `.hg/`, `.jj/`, or `.ah/vm-recipe.toml`.
- A repo MAY ship more than one recipe variant under
  `.ah/vm-recipes/`; the launcher prefers `.ah/vm-recipe.toml` for
  the default flow and respects an explicit `--recipe
.ah/vm-recipes/<name>.toml` flag for the variant case.
- The recipe's `[recipe].name` MUST be unique per host's Layer-3
  image registry; if two repos happen to declare the same name the
  later build refuses to clobber and prints a clear error pointing
  at `ah vm inspect <name>:latest` to identify the squatter.

## Onboarding integration

[User-Onboarding.md](User-Onboarding.md) defines the wider `ah
onboard` flow; here is the recipe-specific contribution.

### Detection

When `ah onboard` runs in a repo with no `.ah/vm-recipe.toml`, it
inspects the working tree for fingerprint files in this priority
order:

1. `flake.nix` (and `flake.lock`) — Nix-managed project, devshell
   workflow.
2. `Cargo.toml` (workspace or single-crate) — Rust project.
3. `package.json` (with `engines.node` or a top-level `workspaces`
   key) — Node monorepo.
4. `Gemfile` — Ruby project.
5. `pyproject.toml` + `uv.lock` — Python with `uv`.
6. `mix.exs` — Elixir.
7. `go.mod` — Go.

The first match selects a starter recipe template under
`templates/vm-recipes/<kind>.toml` shipped with the `ah` binary. The
wizard substitutes `recipe.name` from the repo's directory name and
prompts for the OS family (`macos-tahoe` / `linux-ubuntu-24.04`).

### Scaffold

After confirmation the wizard writes `.ah/vm-recipe.toml` plus any
referenced stage scripts (`.ah/build-stages/<stage>.sh`) populated
from the template. The user is then offered:

> _Build the new project image now? This may take 10–60 minutes
> depending on your project. [Y/n]_

`Y` runs `ah vm build`; `n` exits with a one-liner reminding the
user to run `ah vm build` later. Either way, `ah onboard` reports
which recipe was created and adds it to the repo's `git status`
output (the user usually wants to commit the recipe).

### Subsequent runs

If `.ah/vm-recipe.toml` already exists, `ah onboard` instead offers:

> _Project recipe detected. Build `ah-macos-agent-harbor:latest`
> now? [Y/n]_

— the same prompt the auto-build-on-launch flow emits, but reachable
without firing up an agent session first.

## Interaction with backends

The driver is a _driver on top of_ the existing
`ah_vm::VmOrchestrator` trait
(`crates/ah-vm/src/orchestrator.rs`); recipe execution does NOT
introduce a parallel backend hierarchy. `VmOrchestrator::create_vm`
already accepts a `mounts: Vec<VmMount>` field with per-mount
`ReadOnly` / `ReadWrite` modes, and the existing
`provision_baseline` + `revert_to_baseline` two-tier lifecycle is the
right primitive for "clone the base image and boot the build VM".
The `ah-vm-recipe` crate composes those operations into a build
pipeline; it does not re-implement them.

The handful of operations the recipe driver needs _beyond_ the
existing trait — finalize-stopped-VM-as-image, optional
suspend-to-image, content-digest extraction for cache keys — are
added as default-`Err(NotAvailable)` trait methods on
`VmOrchestrator` so backends that don't implement them keep working
for non-recipe paths.

The four backends below are not equally suited to multi-stage recipe
execution. Stages run against the SAME boot of the SAME VM clone, so
the driver needs the backend to support (a) adding mounts at VM
creation time, (b) keeping the VM hot across stages, and (c) some
form of stopped-VM-to-image finalization. Tart and QEMU support the
full shape; Lima and KubeVirt have structural limitations called out
inline.

| Backend      | Status      | Share primitive                                                                                                                                                                                            | Finalize                                                                                                                                                                      | `-running` variant                                            |
| ------------ | ----------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------- |
| Tart         | **FULL**    | `tart run --dir tag:<host>:<mode>` (virtio-fs); driver creates the host dir under `~/.cache/ah-vm/build-shares/<vm>/` and removes it post-build                                                            | `tart stop` (clean) then the stopped VM is itself the image                                                                                                                   | `tart suspend` after agentic services are up                  |
| QEMU         | **FULL**    | `-virtfs local,path=<host>,mount_tag=<tag>,security_model=mapped-xattr`; in-guest 9p mount                                                                                                                 | `qemu-img convert -c -O qcow2` snapshot of the base disk after each stage; final stage's snapshot is the published image                                                      | `virsh save` to a managed-save file used as a hot-start image |
| Lima         | **PARTIAL** | `mounts:` block injected into the generated `lima.yaml` at recipe-resolution time, before the VM boots. Lima's `mounts:` is YAML-only and read at boot; the driver CANNOT add or change a mount mid-build. | `limactl stop` + capture the disk image; no per-stage snapshot.                                                                                                               | Not supported (Lima has no suspend-to-image).                 |
| KubeVirt     | **PARTIAL** | Per-build `DataVolume`-backed PVC; `ConfigMap` for small text-only inputs. KubeVirt `containerDisk`s are immutable at runtime, so the build model requires a `DataVolume` per build.                       | `VirtualMachineExport` of the final `DataVolume`; the export is repackaged as a `containerDisk` image during the publish step. Intermediate stages do NOT snapshot per-stage. | Not yet supported.                                            |
| Devcontainer | **FULL**    | `docker run --mount type=bind,source=<host>,target=/mnt/<tag>,readonly` per `[[stage.share]]`; host paths are mounted at container creation (or attached via `docker create` + `docker start`).            | `docker commit <container> <tag>` after the last stage runs; the committed image carries the recipe's content-addressed cache key in an `org.agent-harbor.cache-key` label.   | Not applicable (containers have no suspend-to-image).         |

Backend-specific caveats the recipe author must keep in mind:

- **Lima** can run a recipe whose stage graph only declares
  mounts known at recipe-resolution time. If two stages need
  DIFFERENT host shares, the driver declares the UNION of all
  `[[stage.share]]` entries up front in `lima.yaml` and lets each
  stage see all of them. Recipes that legitimately need
  _dynamically_ added mounts must use Tart or QEMU.
- **KubeVirt** stages all run against the same `DataVolume`; the
  final state of that DataVolume becomes the published image. There
  is no per-stage snapshot, so a stage failure leaves the
  DataVolume in a partial state — the driver's failure handling
  deletes it and the next build starts fresh. The driver's
  `--keep-on-failure` flag is honoured by retaining the
  `VirtualMachineInstance` + its `DataVolume` for operator
  inspection.
- **Tart** is the only backend with the full per-stage snapshot +
  `-running` variant story.
- **QEMU** snapshots are taken via `qemu-img snapshot -c` (internal
  qcow2 snapshots) between stages, allowing `--from-stage <NAME>` to
  revert to the right intermediate state.

The driver chooses the backend based on `base.family` (Tart for
`macos-*` on macOS hosts, Lima for `linux-*` on macOS, QEMU for
`linux-*` on Linux, KubeVirt for cluster contexts) unless overridden
with `--backend`. Family + backend combinations the driver can't
satisfy (e.g. `macos-tahoe` on a Linux host) fail with a clear
explanation rather than silently dispatching to the wrong backend.

When `[base].kind = "devcontainer"`, the driver IGNORES the
family-derived backend selection and uses the Docker/Podman backend
unconditionally. The same unified pull-RPC topology applies at
session-launch time (see §"In-container bootstrap" below).

## In-container bootstrap

After SC10, devcontainers share the SAME pull-RPC topology with VMs:
the server mints a JWT, materializes the BI1 `BootstrapPayload`, the
sandbox boots, the in-sandbox enrollment-daemon dials back over QUIC,
and the server dispatches `ExecuteAgent` over the retained QUIC
connection. Only the substrate differs.

### Carrier shape for devcontainers

The §4 carrier-path discovery in
[`Cloud-VM-Bootstrap-Wire.md`](Cloud-VM-Bootstrap-Wire.md) is
VM-centric (cloud-init NoCloud, QEMU `fw_cfg`, Tart virtio-fs,
Windows `ProgramData`). For devcontainers, the carrier is one of:

1. **`AH_BOOTSTRAP_PAYLOAD_BASE64` environment variable** — base64-
   encoded JSON of the canonical [`BootstrapPayload`]. Set on the
   container via `docker run --env AH_BOOTSTRAP_PAYLOAD_BASE64=…`.
   This is the default for SC10: it is the simplest carrier, requires
   no bind-mount setup, and survives `docker exec` invocations on
   already-running containers.
2. **`/var/lib/ah/bootstrap.json` bind-mount** — the host writes the
   canonical payload to a tempdir on the host and bind-mounts it
   read-only at `/var/lib/ah/bootstrap.json` inside the container.
   This matches the canonical install path used by the VM-side
   bootstrap and is appropriate for containers built from a base
   image that EXPECTS to read the file at that exact path.

`ah server bootstrap-from-carrier` is extended to scan
`AH_BOOTSTRAP_PAYLOAD_BASE64` BEFORE the canonical §4 paths. The
in-container heuristic is the presence of `/.dockerenv` or a
container cgroup; when detected and the env var is set, the
in-container path takes priority. The downstream processing
(`/var/lib/ah/bootstrap.json` write, enrollment registry seed,
enrollment-daemon launch) is IDENTICAL to the VM path.

### Trigger semantics inside a container

VMs rely on systemd (Linux) or `launchctl` (macOS) to bring the
enrollment-daemon up after the bootstrap oneshot exits. Containers
typically run a single PID-1 and do not ship a service supervisor.
For SC10 the bootstrap binary, when running inside a container,
falls back to `exec`ing `ah server enrollment-agent` as a child
process (or as PID-1 in the single-supervisor model). The
enrollment-daemon then dials the host's fleet QUIC endpoint exactly
as the in-VM daemon does.

### Image build for devcontainers

The recipe driver's devcontainer path builds the project image as
follows (per `docker commit` model, mirroring the VM `clone + boot +
stages + finalize` shape):

1. `docker pull <base.image>` (resolves the OCI manifest digest used
   for cache-key field 1).
2. `docker create --name <session>-build-<ts> <base.image>` with all
   `[[stage.share]]` bind-mounts attached at `/mnt/<tag>`.
3. `docker start <name>`.
4. For each stage:
   - `docker cp <host-script> <name>:/tmp/ah-vm-build-<stage>/script.sh`
   - `docker cp` any `[[stage.host_file]]` blobs into the per-stage
     tempdir.
   - `docker exec --user <user> --env KEY=value … <name>
/tmp/ah-vm-build-<stage>/script.sh`.
   - `docker exec <name> rm -rf /tmp/ah-vm-build-<stage>/` on stage
     completion (success or failure).
5. `docker stop <name>` (or `docker kill` on timeout).
6. `docker commit --change 'LABEL org.agent-harbor.cache-key=<key>'
<name> <output_image>:<tag>` for each `[output.tags]` entry.
7. `docker rm <name>`.

The resulting image carries the same `ah` binary, the
`AH_BOOTSTRAP_PAYLOAD_BASE64`-aware `bootstrap-from-carrier`
entrypoint, and any project-specific layers the recipe stages
contributed. Subsequent `ah <agent> --sandbox-type devcontainer`
launches start a fresh container from the image, set the
`AH_BOOTSTRAP_PAYLOAD_BASE64` env var, and the in-container
enrollment-daemon dials back.

## Examples

> **Note.** The base-image artifacts these examples reference
> (`ah-linux-ubuntu-24.04-latest`, `agent-harbor-agents-base-ubuntu:latest`,
> the future `ah-linux-nixos-base` SC27 Family A alias) all need a
> Linux build host to actually publish. → See
> [`Linux-Build-Host-Required-Work.md`](Linux-Build-Host-Required-Work.md)
> §3 (SC27 VM bases) + §4 (SC28 devcontainer bases) + §5 (publishing
> pipeline) for what the recipe driver consumes once those artifacts
> land in their respective registries.

### Rust crate (`flake.nix` + `cargo build`)

```toml
[recipe]
name = "my-rust-crate"
description = "Pre-warmed cargo target/ + nix devshell"
output_image_pattern = "ah-{family}-{project}"

[base]
image = "ah-linux-ubuntu-24.04-latest"
family = "linux-ubuntu-24.04"

[[stage]]
name = "nix-devshell-warmup"
script = ".ah/build-stages/nix-warmup.sh"
timeout_secs = 3600
cache_key_inputs = ["flake.lock", "flake.nix"]

[[stage.share]]
host = "."
tag = "src"
mode = "ro"

[[stage]]
name = "cargo-build-tests"
script = ".ah/build-stages/cargo-build.sh"
timeout_secs = 1800
cache_key_inputs = ["Cargo.lock", "Cargo.toml", "crates/**/Cargo.toml"]

[output]
tags = ["latest"]
retention = { keep_count = 5 }
```

```sh
# .ah/build-stages/nix-warmup.sh
#!/usr/bin/env bash
set -euo pipefail
sudo mkdir -p /workspace && sudo chown agent:agent /workspace
if [[ ! -d /workspace/.git && ! -f /workspace/.git ]]; then
  git clone /mnt/src /workspace
else
  git -C /workspace fetch /mnt/src
  git -C /workspace reset --hard FETCH_HEAD
fi
cd /workspace && nix develop --command true
```

```sh
# .ah/build-stages/cargo-build.sh
#!/usr/bin/env bash
set -euo pipefail
cd /workspace
nix develop --command cargo build --workspace --tests --locked
```

### Node monorepo (`pnpm install`)

```toml
[recipe]
name = "my-node-monorepo"
description = "pnpm-installed node_modules across the workspace"
output_image_pattern = "ah-{family}-{project}"

[base]
image = "ah-linux-ubuntu-24.04-latest"
family = "linux-ubuntu-24.04"

[[stage]]
name = "pnpm-install"
script = ".ah/build-stages/pnpm-install.sh"
timeout_secs = 1800
cache_key_inputs = ["pnpm-lock.yaml", "pnpm-workspace.yaml", "package.json", "packages/*/package.json"]

[[stage.share]]
host = "."
tag = "src"
mode = "ro"

[output]
tags = ["latest"]
```

### Devcontainer with `flavor = "ubuntu"` (SC28 Family B)

```toml
[recipe]
name = "my-app-ubuntu-devcontainer"
description = "Layer-3 project devcontainer on the SC28 Family B (Ubuntu, no Nix) base"
output_image_pattern = "ah-{family}-{project}"

[base]
kind = "devcontainer"
# Layer-2.5 image name follows the SC28 convention
# agent-harbor-agents-base-<flavor>:latest.
image = "agent-harbor-agents-base-ubuntu:latest"
family = "linux-ubuntu-24.04"
# SC27/SC28 [base].flavor — pick Family B (Ubuntu, no Nix) so the
# project image inherits the static-musl `ah` from the apt deb
# instead of the flake-built Nix-store binary.
flavor = "ubuntu"

[[stage]]
name = "project-bootstrap"
script = ".ah/build-stages/ubuntu-bootstrap.sh"
user = "agent"
timeout_secs = 1800
cache_key_inputs = ["package.json", "yarn.lock", ".ah/build-stages/ubuntu-bootstrap.sh"]

[[stage.share]]
host = "."
tag = "src"
mode = "ro"

[output]
tags = ["latest"]
retention = { keep_count = 3 }
```

```sh
# .ah/build-stages/ubuntu-bootstrap.sh
#!/usr/bin/env bash
set -euo pipefail
# Family B carries `ah` as a static-musl binary; no `nix develop`
# step needed. Project-specific tooling installs via apt / npm.
sudo mkdir -p /workspaces/my-app && sudo chown agent:agent /workspaces/my-app
if [[ ! -d /workspaces/my-app/.git && ! -f /workspaces/my-app/.git ]]; then
  git clone /mnt/src /workspaces/my-app
else
  git -C /workspaces/my-app fetch /mnt/src
  git -C /workspaces/my-app reset --hard FETCH_HEAD
fi
cd /workspaces/my-app && yarn install --frozen-lockfile
```

### Python with `uv`

```toml
[recipe]
name = "my-python-app"
description = "uv-resolved virtualenv pre-warmed against the repo's pyproject"
output_image_pattern = "ah-{family}-{project}"

[base]
image = "ah-linux-ubuntu-24.04-latest"
family = "linux-ubuntu-24.04"

[[stage]]
name = "uv-sync"
script = ".ah/build-stages/uv-sync.sh"
timeout_secs = 1800
cache_key_inputs = ["pyproject.toml", "uv.lock"]

[[stage.share]]
host = "."
tag = "src"
mode = "ro"

[stage.env]
UV_LINK_MODE = "copy"
UV_CACHE_DIR = "/var/cache/uv"

[output]
tags = ["latest"]
retention = { keep_count = 3, keep_for = "30d" }
```

## Future work

The reviewer suggested several enhancements that the SC4 / SC5
deliverables in [AH-Server-Consolidation.plan.org](../milestones/AH-Server-Consolidation.plan.org)
do NOT cover and that are explicitly out of scope for the first
release of this spec:

- **Signature verification for third-party recipes.** Recipes that
  arrive from a repo the operator did not author run arbitrary
  scripts inside the build VM. A future revision SHOULD define a
  signing model (cosign / minisign / Sigstore) and a trust policy
  knob (`recipes.requireSignedFromUnknownOrigins = true`). For the
  first release the threat model is "the recipe author is the repo
  owner; vetting is by the developer who checked the recipe into
  their tree", bounded by item 5 of "Secret + host-file hygiene": the
  recipe reads nothing outside its checkout.
- **CI integration walkthroughs.** A `docs/guides/recipes-in-ci.md`
  with a worked GitHub Actions YAML for `ah vm build` (Tart on a
  self-hosted macOS runner; QEMU on `ubuntu-latest`) is a useful
  follow-up but not part of the SC4 deliverables.
- **Multi-arch from one recipe.** Today an `aarch64` build and an
  `x86_64` build produce different cache keys and must be run
  separately. A future `arches = ["aarch64", "x86_64"]` array on
  `[recipe]` could fan a single `ah vm build` invocation out to N
  per-arch builds and produce a multi-arch manifest at the end.
- **Recipe variant inheritance.** Today the `agent-harbor` Linux
  variant duplicates most of the macOS recipe's fields. A future
  `[recipe].extends = "agent-harbor.toml"` mechanism could let
  variants override only the differing fields. Punted because the
  duplication is cheap and the merge semantics need careful design.
- **Cross-host cache via OCI registry.** Today `--cache-from
<IMAGE>` reads a _local_ image's embedded cache key. A future
  `--cache-from oci://ghcr.io/agent-harbor/recipe-cache:agent-harbor`
  would let a team share warm cache results across developer
  machines. Punted because it requires defining the cache-blob
  format and a publishing pipeline that doesn't exist yet.

## See also

- [Cloud-VM-Base-Images.md](Cloud-VM-Base-Images.md) — Layer-2 base
  image content and the cloud-side publishing pipeline `ah vm push`
  delegates to.
- [ah-vm-image-templates/docs/layered-image-architecture.md](https://github.com/metacraft-labs/ah-vm-image-templates/blob/main/docs/layered-image-architecture.md)
  — the four-layer model.
- [Auto-Daemonization.md](Auto-Daemonization.md) — the `ah server
start` surface (post-SC2; was `ah daemon`) this spec interacts
  with via `ah vm build`'s discovery of the local server (for
  caching across users, future work).
- [Session-Starting-Points.md](Session-Starting-Points.md) — Layer 4,
  the per-commit workspace materialization that builds **on top of**
  a Layer-3 image produced by this spec.
- [User-Onboarding.md](User-Onboarding.md) — the wider `ah onboard`
  surface the recipe-scaffolding wizard plugs into.
- [REST-Service/API.md §"Single-topology architecture"](REST-Service/API.md#single-topology-architecture-persistent-executor--server)
  — the server-side context that `ah vm build` runs alongside (the
  build itself does not require an enrolled executor).
