---
name: onboard-project-vm
description: Author project-specific scripts that prepare a sandboxed VM for development of a particular project (clone, build, test). Use when the user asks to "set up VM-based testing", "onboard project X to Agent Harbor", "prepare a dev VM for project Y", or whenever a project needs reproducible, Docker-like layered VM provisioning on top of an Agent-Harbor base image.
---

<!-- cspell:words fooding startingpoint storepath rebundle cirruslabs lsregister initialised dogfooding -->

## Onboard Project VM — Authoring Guide

This skill helps you produce project-specific scripts that bring a sandboxed VM (Tart on macOS hosts, libvirt/QEMU on Linux, Hyper-V on Windows) from the Agent-Harbor base image to a state where the project's `just test` (or equivalent) succeeds — and structures that work as **cacheable layers** so re-running is cheap.

It is the operator-facing companion to `specs/Public/Session-Starting-Points.md` (which defines the runtime starting-point model) and `specs/Public/VM-Recipes-for-Multi-OS-Testing.md` (which defines the base-image pipelines).

### When to use this skill

- The user asks to "set up a VM for project X" or "onboard project to Agent Harbor sandboxed development."
- You're dog-fooding the architecture inside the agent-harbor repo itself (writing `scripts/dev-vm/` for agent-harbor).
- A project's CI keeps re-running expensive setup steps every job; the user wants a snapshot-based fast path.
- A project's tests fail with "binary X not found" / "extension not deployed" / "codesign failed" inside a fresh VM — those failures usually mean the project needs a proper layered prep script.

Do **not** use this skill to author the base image itself — that lives in `metacraft/ah-vm-image-templates/` (Tart Packer) and is shipped per release by Agent Harbor. Your output assumes a working base image exists.

For the broader image-layering model (pristine OS → AH base image → project layer → starting point), see [`metacraft/ah-vm-image-templates/docs/layered-image-architecture.md`](https://github.com/agent-harbor/agent-harbor/blob/main/ah-lib/skills/Onboard-Project-VM.md). The base image is expected to include the Agent Harbor app installed in `/Applications`, the FSKit extension activated, and `systemextensionsctl developer on` already executed — your project layer just overwrites the app bundle when iterating on extension code.

### Architecture: three cacheable layers

Think of this as Docker for VMs. Each layer is a Tart snapshot (or libvirt/QEMU equivalent). Re-runs **resume from the deepest matching snapshot**.

```
Stage 0:  BASE                  shipped by AH (ah-{macos-tahoe,ubuntu-arm,…})
Stage 1:  TOOLCHAIN             per-developer machine, rarely changes
            └─ snapshot: ah-toolchain-<hash>
Stage 2:  PROJECT               per-(flake.lock + devshell + deploy recipes)
            └─ snapshot: ah-<project>-<hash>
Stage 3:  STARTING POINT        per-commit, frequent
            └─ snapshot: ah-<project>-startingpoint-<commit-or-patch-hash>
```

**Stage boundaries** are about **change frequency**, not size:

- **Stage 1 (Toolchain)** changes when the operator's machine identity changes: Nix version, code-signing cert rotation, GitHub credentials, macFUSE-stub bundle version. Typical lifetime: months.
- **Stage 2 (Project)** changes when the project's pinned dependencies or deployment recipes change: `flake.lock`, `Cargo.lock`, `package.json`, Apple-Extension Swift sources, `Justfile` deployment recipes, `nix/devshell.nix`. Typical lifetime: weeks.
- **Stage 3 (Starting Point)** changes per commit (or per dirty working-copy hash). Typical lifetime: hours.

If two stages would have the same cadence, **merge them** — extra layers cost orchestration complexity without buying you anything. The split above is the right default for medium-to-large multi-language projects.

### Cache-resume algorithm

```
desired_stage = "starting-point"  # default; CLI flag --stage can lower it
for stage in [starting_point, project, toolchain]:
    key = compute_cache_key(stage)
    snapshot = "ah-<project>-<stage>-<key>"
    if tart_snapshot_exists(snapshot):
        clone(snapshot) -> work_vm
        for s in stages_above(stage, desired_stage):
            run_stage(s, work_vm)
            snapshot_after_stage(s)
        return work_vm
# no cache hit anywhere — start from base
clone(base) -> work_vm
run_stage(toolchain, ...); snapshot
run_stage(project, ...);   snapshot
run_stage(starting_point, ...); snapshot
```

Snapshot creation in Tart: `tart stop <work>` → `tart clone <work> <snapshot-name>` → `tart run <work>`. The snapshot is content-addressed by its name; future runs match exactly.

### Cache-key inputs (what to hash per stage)

**Stage 1 (Toolchain):**

- Pinned Nix installer version (or `nix --version` output if pre-installed)
- Cachix substituter list (URLs + public keys)
- Code-signing identity SHA-1 (if the project signs binaries; macOS/iOS only)
- macFUSE-stubs nixpkgs storepath (if the project links libfuse)
- Provisioning profile content hash (if applicable)
- Shim/wrapper script versions (e.g. `codesign-shim`, `pkg-config-wrapper`)

**Stage 2 (Project):**

- `flake.lock` (if using Nix)
- Top-level lock files: `Cargo.lock`, `package.json` + `yarn.lock`/`package-lock.json`, `Gemfile.lock`, `go.sum`, etc.
- Files that drive deployment of system-level extensions: e.g. for AgentHarborFS that's `nix/devshell.nix` + `adapters/macos/xcode/AgentHarborFSKitExtension/**/*.swift` + the relevant `Justfile` lines
- Test-fixture setup scripts (`scripts/create-test-filesystems.sh`, daemon launchers)

**Stage 3 (Starting Point):**

- `git rev-parse HEAD` for clean mode
- For dirty mode across VM/container boundaries: hash the
  `ah-workspace-delta` payload that will be applied inside the target
  environment. The payload is computed through `ah-repo` and contains
  committed, staged, and unstaged VCS-tracked source changes; untracked
  files are included only when the project enables the starting-point
  `include-untracked` option.

Always **hash the bytes that drive the stage's commands, not the timestamps**. A `flake.lock` whose contents didn't change shouldn't invalidate the project layer just because its mtime moved.

### Concrete output structure

Generate this skeleton in the project's repo:

```
scripts/dev-vm/
├── prepare.sh                  # orchestrator: walks stages, resumes from deepest cached snapshot
├── stage1-toolchain.sh         # per-machine setup (rare)
├── stage2-project.sh           # per-flake.lock + extension build (occasional)
├── stage3-starting-point.sh    # cargo/yarn/etc. build at HEAD (frequent)
└── lib/
    ├── tart.sh                 # snapshot/clone/run/wait_ssh wrappers
    ├── cache-key.sh            # sha256 of inputs per stage
    ├── cert-export.sh          # HOST: split multi-identity .p12 into single-identity
    └── vm-exec.sh              # in-VM command execution with consistent env
```

Plus a Justfile entry:

```just
# Bring a sandboxed VM to a state where the project's test suite can run.
# Resumes from the latest cached snapshot; only re-runs invalidated stages.
prepare-dev-vm vm-name="<project>-dev" stage="starting-point":
    ./scripts/dev-vm/prepare.sh --vm-name "{{vm-name}}" --stage "{{stage}}"
```

### macOS-specific gotchas (write defenses for these)

1. **`codesign` returns `errSecInternalComponent` in SSH sessions.** macOS's security framework needs a GUI launchd user agent that SSH doesn't bootstrap. Solution: ship a `codesign` shim in `$HOME/codesign-shim/codesign` that forwards to [`rcodesign`](https://github.com/indygreg/apple-platform-rs/tree/main/apple-codesign) (already in nixpkgs as `pkgs.rcodesign`) with `--p12-file …`. rcodesign reads `.p12` directly and bypasses the keychain framework entirely. Prepend `$HOME/codesign-shim` to `PATH` when invoking project build recipes that call `codesign`.

2. **`security export -t identities -f pkcs12` exports ALL identities.** `rcodesign` then picks the **first** one, which is rarely the one you want. Use openssl `-legacy` to split the bundle, match cert ↔ key by modulus, and rebundle a single-identity .p12. See `cert-export.sh` skeleton below.

3. **macFUSE / FSKit / System Extensions need user approval via System Settings** in the general case. In a fresh test VM you usually don't want to handle that interactively. Two escape hatches:
   - **macFUSE**: don't install it; generate a stub `/usr/local/lib/libfuse.2.dylib` from the macFUSE-stubs `.tbd` symbol list (sufficient for dyld load; tests that _actually mount_ still need a runtime gate — typically an `AH_TEST_FUSE_UNAVAILABLE` env var consulted by the test's `transport_available()`).
   - **FSKit/System Extensions**: when SIP is disabled in the VM (it is in cirruslabs base images), the `pluginkit` registration that `LaunchServices.lsregister` performs is enough for `pluginkit -m -p com.apple.fskit.fsmodule` to list the extension. No explicit `systemextensionsctl developer on` (which needs GUI auth) and no `OSSystemExtensionRequest` (also GUI) is required.

4. **Apple WWDR intermediate cert is not in fresh VM keychains** even if SIP is disabled. Cert imports succeed but `security find-identity -v -p codesigning` shows zero matches because the trust chain can't be built. Always fetch `https://www.apple.com/certificateauthority/AppleWWDRCAG3.cer` and `security import` it alongside.

5. **APFS doesn't auto-grow** when `tart set --disk-size` is applied. After the bump, run `diskutil apfs resizeContainer disk1s2 <new-size-g>` inside the guest.

6. **Tart 9P shared-folder caching can serve stale `.git/refs`** to the guest even after the host commits new refs. Don't rely on `git fetch /Volumes/My\ Shared\ Files/host-share` to see freshly-pushed branches; either re-mount the share, change the remote to `https://github.com/...`, or copy specific files (not the .git dir) when iterating.

### Linux-specific gotchas

1. **`/etc/fuse.conf` needs `user_allow_other`** for tests that mount with `allow_other`. Off by default on Ubuntu; the toolchain layer should `sudo sed -i 's/^#user_allow_other/user_allow_other/' /etc/fuse.conf` once.
2. **`kernel.unprivileged_userns_clone=1`** is needed by Btrfs sandbox tests on older kernels; `scripts/create-test-filesystems.sh` already does the right `sudo sysctl` call.
3. **The repo's pre-push hook** assumes the host's `pre-commit`/`prek` binary path — fine inside a Nix dev shell, fragile in CI. The toolchain layer should `git config --local core.hooksPath /dev/null` for the in-VM clone if you don't want hooks running during automated builds.

### Pattern: in-VM command execution

Always invoke project commands **inside `nix develop --command bash -c "…"`** (or the project's equivalent dev-environment entry), even when running individually-named tools. Don't `nix develop --command true` then assume the env survives — `nix develop` is one-shot. For long sessions, source the env via `nix print-dev-env | source /dev/stdin`. Document this pattern in the project's `scripts/dev-vm/lib/vm-exec.sh` and use it consistently.

### Pattern: resilient long-running commands over SSH

For commands that take >5 min (cargo workspace build, `nix develop` first-run), SSH sessions die at unpredictable times (NAT timeouts, host sleep, etc.). Two defenses:

1. Use `ssh -o ServerAliveInterval=60` on every long-running invocation.
2. Wrap the command in `nohup setsid bash -c 'CMD >/tmp/X.log 2>&1; echo exit=$? >>/tmp/X.log' </dev/null >/dev/null 2>&1 &` so it survives SSH-session death. Poll `/tmp/X.log` from a separate session.

`scripts/dev-vm/lib/vm-exec.sh` should expose `vm_exec_resilient <name> <cmd>` that does this and prints a tail-following helper.

### Pattern: disk-budget defense

Stages 2 and 3 produce a lot of build artifacts (cargo `target/`, electron-builder, etc.). The VM disk fills predictably. Defenses:

1. **Don't `cargo clean` mid-build** — incremental-cache deletion corrupts in-flight compiles (dep-graph.bin not-found errors).
2. **`CARGO_INCREMENTAL=0` for stage scripts** — sacrifices iteration speed for ~30% smaller `target/`. Worth it inside the snapshot pipeline; not worth it for interactive development.
3. **Bump the Tart disk image early** rather than recovering from mid-run ENOSPC. `tart set --disk-size 280` + APFS resize is much cheaper than re-running a build from scratch.

### Pattern: minimum viable Stage 1 (toolchain) for macOS

```bash
#!/usr/bin/env bash
# stage1-toolchain.sh — invoked with $VM_NAME already booted and SSH-ready.
set -euo pipefail
source "$(dirname "$0")/lib/tart.sh"     # tart_ssh, tart_scp
source "$(dirname "$0")/lib/cert-export.sh"  # exports apple-dev.p12 on host

# Disk resize (must be done while guest is up; tart set already applied)
tart_ssh "$VM_NAME" 'sudo diskutil apfs resizeContainer disk1s2 0' || true

# SSH pubkey (idempotent)
PUBKEY=$(cat ~/.ssh/ah-test-vm.pub)
tart exec "$VM_NAME" sh -c "mkdir -p ~/.ssh && grep -qF '$PUBKEY' ~/.ssh/authorized_keys || echo '$PUBKEY' >> ~/.ssh/authorized_keys"

# Determinate Nix (idempotent: installer no-ops if already installed)
tart_ssh "$VM_NAME" 'command -v nix || curl --proto "=https" --tlsv1.2 -sSf -L https://install.determinate.systems/nix | sh -s -- --determinate --no-confirm'

# Nix trust config (idempotent: append-if-missing). There is no public AH
# binary cache; add `extra-substituters`/`extra-trusted-public-keys` lines
# here only if you have a private/self-hosted cache to point at.
tart_ssh "$VM_NAME" 'grep -q "extra-trusted-users = admin" /etc/nix/nix.custom.conf || sudo tee -a /etc/nix/nix.custom.conf <<EOF
extra-trusted-users = admin
accept-flake-config = true
EOF
sudo launchctl kickstart -k system/systems.determinate.nix-daemon || true'

# Apple Dev cert + WWDR + provisioning profile
P12_PW=$(host_export_single_identity_p12)  # writes to /tmp/ah-dev-vm-cert-export/
tart_scp "$VM_NAME" /tmp/ah-dev-vm-cert-export/apple-dev.p12         /tmp/apple-dev.p12
tart_scp "$VM_NAME" /tmp/ah-dev-vm-cert-export/wwdr.cer              /tmp/wwdr.cer
tart_scp "$VM_NAME" /tmp/ah-dev-vm-cert-export/*.provisionprofile    "/tmp/profile.provisionprofile"
tart_ssh "$VM_NAME" "security unlock-keychain -p admin ~/Library/Keychains/login.keychain-db
    security import /tmp/apple-dev.p12 -k ~/Library/Keychains/login.keychain-db \
        -P '$P12_PW' -T /usr/bin/codesign -T /usr/bin/security -A
    security set-key-partition-list -S apple-tool:,apple:,codesign: \
        -s -k admin ~/Library/Keychains/login.keychain-db
    security import /tmp/wwdr.cer -k ~/Library/Keychains/login.keychain-db || true
    mkdir -p ~/Library/MobileDevice/Provisioning\ Profiles
    cp /tmp/profile.provisionprofile ~/Library/MobileDevice/Provisioning\ Profiles/"

# codesign-shim
tart_ssh "$VM_NAME" 'mkdir -p ~/codesign-shim
cat > ~/codesign-shim/codesign <<SHIM
#!/bin/bash
# (... full shim that translates codesign args → rcodesign sign ...)
SHIM
chmod +x ~/codesign-shim/codesign'

# macfuse-stubs + libfuse stub at /usr/local/lib/
tart_ssh "$VM_NAME" 'source /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh
STUBS=$(nix build --no-link --print-out-paths nixpkgs#macfuse-stubs)
# Generate stub libfuse.2.dylib from the .tbd export list
# (... see project-specific implementation ...)'
```

The above is the **shape**; specifics depend on the project. Adapt the cachix URL, the provisioning profile name, and the FSKit/macFUSE handling to the project's actual needs.

### Verifying a stage worked

Each stage script must end with a **verification probe** that runs before the snapshot is taken:

```bash
# Stage 1 verification
tart_ssh "$VM_NAME" 'security find-identity -v -p codesigning | grep -q '"$CERT_SHA1"' && \
                     command -v rcodesign && \
                     ls /usr/local/lib/libfuse.2.dylib && \
                     nix develop --command bash -c "which cargo rustc just"'

# Stage 2 verification
tart_ssh "$VM_NAME" 'pluginkit -m -p com.apple.fskit.fsmodule | grep -q "'"$EXTENSION_BUNDLE_ID"'" && \
                     ls ~/agent-harbor/"${CARGO_TARGET_DIR:-target}"/debug/agentharborfs-e2e-test-helper'

# Stage 3 verification (just confirms cargo can find everything)
tart_ssh "$VM_NAME" 'cd ~/agent-harbor && nix develop --command cargo check --workspace 2>&1 | tail -3'
```

If verification fails, **do not** take the snapshot — the orchestrator should fall back to retrying that stage from scratch on the next run.

### Testing the result

End-to-end test: delete all cached snapshots, run `just prepare-dev-vm --stage starting-point`, time how long it takes. That's your worst-case cold start. Then run again; the second invocation should be near-instant (just `tart run` of the cached starting-point snapshot).

Quick smoke test: `just prepare-dev-vm --stage starting-point && tart_ssh "$VM_NAME" 'cd ~/agent-harbor && nix develop --command cargo nextest run -p <small-crate>'`. If the workspace's small-crate test set passes, the pipeline is sound.

### Common pitfalls (avoid these)

- **Don't run `nix-collect-garbage -d` mid-pipeline.** It deletes nix store paths that the dev shell needs (codex, neovim, …) and forces a rebuild that easily blows past an hour.
- **Don't `cargo clean` mid-pipeline.** Same reason; see the disk-budget pattern above.
- **Don't bake credentials into snapshots that you publish.** The Stage 1 snapshot contains the operator's signing identity. Keep it local to the operator; do not push it to `ghcr.io/agent-harbor/<project>-toolchain`.
- **Don't merge Stage 1 + Stage 2** unless you've audited cert-rotation frequency. Merging means every quarterly cert rotation invalidates the whole project layer (including `nix develop` warmup which can take 30+ minutes).
- **Don't skip the verification probe.** Snapshotting a half-broken state is the worst failure mode — you've made the bug _fast_.

### Reading further

- `specs/Public/Session-Starting-Points.md` — runtime model for selecting starting points per-task
- `specs/Public/VM-Recipes-for-Multi-OS-Testing.md` — base-image build pipelines (Stage 0)
- `specs/Internal/Multi-OS-VM-Infrastructure-Architecture.md` — three-audience framing + Tart adoption notes
- `metacraft/ah-vm-image-templates/` — the actual Tart Packer templates for `ah-macos-tahoe`, `ah-ubuntu-arm`, etc.
- `docs/contributors/how-to-set-up-code-signing-for-fskit-development.md` — concrete macOS signing setup the operator runs once on their host before invoking the dev-VM scripts
