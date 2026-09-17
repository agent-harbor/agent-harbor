<!-- cspell:ignore lsregister -->

# scripts/dev-vm — Layered VM-prep pipeline for agent-harbor

This directory implements the 3-stage cacheable VM-prep pattern described in
[`ah-lib/skills/Onboard-Project-VM.md`](../../ah-lib/skills/Onboard-Project-VM.md),
specialized for the agent-harbor workspace.

It takes a fresh `ah-macos-tahoe` Tart base image and produces a VM whose
`cargo nextest run --workspace` succeeds with FSKit + the snapshots daemon
fully wired up.

## Layout

```
scripts/dev-vm/
├── prepare.sh              ← orchestrator (entry point)
├── stage1-toolchain.sh     ← Nix install, cert import, codesign-shim, libfuse stub
├── stage2-project.sh       ← Repo clone, nix-develop warmup, FSKit deploy, helper bins
├── stage3-starting-point.sh ← `$AH_STARTING_POINT_BUILD_COMMAND` at HEAD (clean | dirty)
└── lib/
    ├── tart.sh             ← Tart clone/run/stop/wait helpers
    ├── vm-exec.sh          ← SSH/SCP wrappers + `vm_run_resilient` for long commands
    ├── cache-key.sh        ← Stage cache keys (sha256 of inputs)
    └── cert-export.sh      ← HOST: split multi-identity .p12 → single-identity
```

## Prerequisites

1. **Tart** installed on the host (`brew install cirruslabs/cli/tart`). <!-- cspell:ignore cirruslabs -->
2. **`ah-macos-tahoe` base image** in your local Tart store:
   - Either pulled from `ghcr.io/agent-harbor/macos-tahoe:latest` (the orchestrator does this automatically), or
   - Built locally from `metacraft/ah-vm-image-templates/templates/ah-macos-tahoe.pkr.hcl`.
3. **Code-signing config** in `~/.config/agent-harbor-dev/env`:
   ```
   CODESIGN_IDENTITY=<sha1-of-your-apple-development-cert>
   APPLE_PROVISIONING_PROFILE=Agent_Harbor_Development
   ```
   Find your cert SHA-1 via `security find-identity -v -p codesigning`.
   Get the provisioning profile from `~/Library/MobileDevice/Provisioning Profiles/`.
   See [`docs/contributors/how-to-set-up-code-signing-for-fskit-development.md`](../../docs/contributors/how-to-set-up-code-signing-for-fskit-development.md).
4. **SSH keypair** at `~/.ssh/ah-test-vm` (auto-installed into the VM by Stage 1).
   Generate with `ssh-keygen -t ed25519 -N "" -f ~/.ssh/ah-test-vm` if missing.

## Usage

```bash
# Full prep, clean starting point
just prepare-dev-vm

# Equivalent
./scripts/dev-vm/prepare.sh --vm-name ah-test-runner-macos --stage starting-point --clean

# Legacy Tart dirty mode is only valid after an ah-workspace-delta payload has
# already been applied inside the VM/container.
AH_WORKSPACE_DELTA_APPLIED=1 ./scripts/dev-vm/prepare.sh --vm-name ah-test-runner-macos --stage starting-point --dirty

# Only Stage 1 (toolchain) — useful when developing the pipeline itself
just prepare-dev-vm stage=toolchain

# Stage 3 from a clean commit (CI shape)
just prepare-dev-vm --clean

# Force re-do of Stages 2+3 (e.g., after editing devshell.nix)
just prepare-dev-vm "--rebuild-from project"

# Burn all caches and start over
just prepare-dev-vm "--no-cache"
```

After the orchestrator completes, the working VM is left running. Run tests:

```bash
IP=$(tart ip ah-test-runner-macos)
ssh -i ~/.ssh/ah-test-vm admin@$IP '
  cd ~/agent-harbor && \
  source /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh && \
  STUBS=$(nix build --no-link --print-out-paths nixpkgs#macfuse-stubs) && \
  nix develop --command bash -c "
    export PKG_CONFIG_PATH_FOR_TARGET=$STUBS/lib/pkgconfig:\$PKG_CONFIG_PATH_FOR_TARGET
    export AH_TEST_RESOURCE_GUARD=1
    cargo nextest run --workspace
  "
'
```

## Cache invalidation

Snapshot names embed the first 12 hex chars of a sha256 of stage inputs:

- `ah-toolchain-<key>` invalidates when your cert SHA, the cachix substituters
  block in `flake.nix`, or the pinned nixpkgs narHash changes.
- `ah-project-<key>` invalidates when `flake.lock`, `Cargo.lock`,
`nix/devshell.nix`, any `*.swift`/`*.entitlements`/`*.plist` under the
FSKit-extension or Swift app paths, or the relevant `Justfile` recipes
(`build-fskit-*`, `deploy-fskit-*`, `create-test-filesystems`, etc.) change.
<!-- cspell:ignore startingpoint -->
- `ah-startingpoint-{clean,dirty}-<key>` invalidates per commit (clean) or
  per commit + working-copy patch (dirty).

When the orchestrator finds a matching snapshot, it clones it and skips that
stage. If none match it starts from the base image and runs all stages.

## What each stage does

### Stage 1 — Toolchain

Per-developer-machine setup that's stable for months:

- APFS resize (`diskutil apfs resizeContainer disk1s2 0`) to consume the
  full `tart set --disk-size` bump.
- SSH pubkey for admin + agent users via `tart exec` (uses default
  password `admin`; override with `AH_VM_ADMIN_PASSWORD`).
- Determinate Nix install (idempotent — installer no-ops if present).
- `/etc/nix/nix.custom.conf` written with `extra-trusted-users = admin` and
  `accept-flake-config = true`. No public AH binary cache exists; set
  `AH_CACHIX_URL`/`AH_CACHIX_KEY` to add a private substituter.
- Apple Development cert exported from host login keychain (single-identity
  via openssl `-legacy` split + modulus matching), imported into the VM's
  login keychain alongside Apple WWDR G3 intermediate. `set-key-partition-list`
  grants codesign access without GUI prompts.
- `~/codesign-shim/codesign` wrapper that translates `codesign` invocations
  into `rcodesign sign --p12-file …` — bypasses `errSecInternalComponent`
  in SSH sessions by reading the `.p12` directly instead of going through
  the keychain framework.
- `macfuse-stubs` nixpkgs store path + a stub `/usr/local/lib/libfuse.2.dylib`
  compiled from the `.tbd` symbol list (lets cargo link `fuser` without
  macFUSE installed).
- Provisioning profile copied to `~/Library/MobileDevice/Provisioning Profiles/`.

### Stage 2 — Project

Per-(flake.lock + deploy recipes) setup that's stable for weeks:

- Clone agent-harbor from the host's Tart 9p share into `~/agent-harbor`
  (no GitHub auth needed inside the VM).
- Init the `platform` submodule with `protocol.file.allow=always` (modern
  git refuses `file://` submodule fetches by default).
- Pre-warm `nix develop --command true` (one-shot fetch + build of the
  dev-shell closure — codex from source if the cachix doesn't have it
  for this nixpkgs pin).
- `just deploy-fskit-extension-dev` with the codesign-shim on PATH and
  the cert env vars wired up. Builds + signs the AgentHarborFSKit Swift
  extension, copies to `/Applications/Agent Harbor.app`.
- `lsregister -f /Applications/Agent\ Harbor.app` + `open` to trigger
  pluginkit registration. Polls `pluginkit -m -p com.apple.fskit.fsmodule`
  until the extension is listed.
- `scripts/create-test-filesystems.sh` (Btrfs loop / FUSE / etc.).
- `scripts/start-ah-fs-snapshots-daemon.sh` to start `ah-fs-snapshots-daemon`.
- `just build-rust-test-binaries` (agentharborfs-e2e-test-helper,
  mock-tui-dashboard, all the shims, etc. — without these many tests panic
  with "binary not found" instead of running).

### Stage 3 — Starting point

Per-commit workspace build:

- **clean mode**: `git fetch` from the share + `git reset --hard FETCH_HEAD`.
  Reproducible against a specific commit, ignores uncommitted edits.
- **dirty mode**: the legacy Tart wrapper accepts only an already-applied
  `ah-workspace-delta` state. The recipe-driven Layer-4 stage used by
  `ah vm starting-point --dirty` first materializes the same clean VCS
  baseline, then applies the host-computed `ah-workspace-delta` payload inside
  the target VM or container. This transfers committed, staged, and unstaged
  VCS-tracked source changes (plus optional untracked files when configured)
  and lets the guest rebuild OS-specific artifacts locally. Both paths
  intentionally refuse to copy the host share over the guest workspace.
- `$AH_STARTING_POINT_BUILD_COMMAND` with Cargo incremental compilation
  enabled by default so task sessions can reuse primed workspace state. Set
  `AH_STARTING_POINT_CARGO_INCREMENTAL=0` only for deliberately smaller images
  where slower post-launch builds are acceptable.

## Iterating

For day-to-day work on the agent-harbor codebase from your host:

```bash
# Bring VM up-to-date with your latest clean commit (cheap; only Stage 3 re-runs)
just prepare-dev-vm

# Re-run a specific test crate
IP=$(tart ip ah-test-runner-macos)
ssh -i ~/.ssh/ah-test-vm admin@$IP '
  cd ~/agent-harbor && source /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh && \
  nix develop --command bash -c "cargo nextest run -p ah-rest-server --test matrix_m2"
'

# When you edit devshell.nix or Swift extension sources:
just prepare-dev-vm "--rebuild-from project"
```

## Troubleshooting

- **`tart ip` returns empty for >2 minutes after VM start**: the base image
  probably failed to boot. Open Tart's `tart vnc` window (or `tart run`
  without `--no-graphics`) to see the boot screen.
- **`codesign errSecInternalComponent` despite the shim**: check the
  `AH_CODESIGN_P12_PASSWORD` env var is set when Stage 2's
  `deploy-fskit-extension-dev` runs. The orchestrator reads it from
  `~/.ah-codesign-p12-password` inside the VM.
- **`pluginkit -m -p com.apple.fskit.fsmodule` doesn't list AgentHarborFS
  even after Stage 2 completes**: try a manual `lsregister -f /Applications/Agent\ Harbor.app`
  followed by `open /Applications/Agent\ Harbor.app` (which may fail but
  triggers registration as a side effect).
- **Disk fills during Stage 3**: increase `TART_DISK_GIB` before re-running
  Stage 1, or `tart set --disk-size N` + `diskutil apfs resizeContainer disk1s2 0`
  inside the running VM.

## LR3: `ah-test-runner-macos-v2` image build

`build-tart-image.sh` is the LR3 deliverable that produces the dev image
the new `POST /api/v1/vm-sessions/launch` flow boots. It deliberately
sits beside the existing 3-stage prepare pipeline (which targets a
project-development workspace) — the LR3 image is bare and only ships
the AH binary plus the two LaunchDaemons (`com.agent-harbor.bootstrap.plist`

- `com.agent-harbor.enrollment-daemon.plist`) that materialize the
  in-VM enrollment chain.

### Build flow

```bash
# Build the AH binary you want baked into the image.
cargo build --release -p ah-cli --bin ah
cargo build --release -p ah-image-credential-guard

# Sanity-check the script's shape end-to-end without touching Tart.
bash scripts/dev-vm/build-tart-image.test.sh

# Real build (requires Tart + sudo + a pulled `macos-tahoe-base`).
sudo scripts/dev-vm/build-tart-image.sh
```

The result is a Tart image named `ah-test-runner-macos-v2`. The LR4
end-to-end verification (`live_e2e_session_runs_in_new_vm`) consumes
this image; see `specs/Public/Legacy-Retirement-Integration.plan.org`
§LR4.

### Re-provisioning after destroying

Tart images are local-only by default; if you delete the image
(`tart delete ah-test-runner-macos-v2`) just re-run
`build-tart-image.sh`. The script always clones from the base image so
state never accumulates across builds.

### Files

- `build-tart-image.sh` — LR3 image-build pipeline.
- `build-tart-image.test.sh` — `--dry-run` smoke test.
- `install-ah-enrollment-daemon.plist` — LaunchDaemon for the long-
  lived in-VM enrollment-daemon (paired with the BI2-shipped
  `com.agent-harbor.bootstrap.plist`).

## See also

- [`ah-lib/skills/Onboard-Project-VM.md`](../../ah-lib/skills/Onboard-Project-VM.md) — the project-agnostic pattern this script implements
- [`specs/Public/Session-Starting-Points.md`](../../specs/Public/Session-Starting-Points.md) — runtime starting-point model
- [`specs/Public/VM-Recipes-for-Multi-OS-Testing.md`](../../specs/Public/VM-Recipes-for-Multi-OS-Testing.md) — base-image build pipelines
- [`docs/contributors/how-to-set-up-code-signing-for-fskit-development.md`](../../docs/contributors/how-to-set-up-code-signing-for-fskit-development.md) — host-side codesign setup
