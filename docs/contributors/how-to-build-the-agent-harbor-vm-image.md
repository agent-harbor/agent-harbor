# How to Build the Agent Harbor VM Image

This guide explains how to produce the `ah-macos-agent-harbor` Layer-3
project image using agent-harbor's own dogfooded recipe at
`.ah/vm-recipe.toml`.

## Background

Agent Harbor ships a four-layer VM model
(see [Project-VM-Recipes.md](../../specs/Public/Project-VM-Recipes.md)):

1. **Layer 1** — upstream cloud base (cirruslabs golden, etc.).
2. **Layer 2** — the AH base image (`ah-test-runner-macos-v2` today;
   `ah-macos-tahoe` once the released base lands). Carries the `ah`
   binary, SPIFFE enrollment stack, agentic toolchain, and the FSKit
   extension entitlement on macOS. Built by
   `scripts/dev-vm/build-tart-image.sh`.
3. **Layer 3** — the project image (`ah-macos-agent-harbor`,
   `ah-linux-blocksense`, …). Carries the project-specific Nix
   devshell warm cache, pre-built test binaries, deployed plugins.
   Built by `ah vm build` from a project's `.ah/vm-recipe.toml`.
4. **Layer 4** — per-commit starting points, not part of this guide.

This guide covers Layer 3 only; the agent-harbor dogfood image is the
first consumer of the `ah vm build` framework. Every other project
will follow the same shape — there is no agent-harbor-specific build
path.

## Pre-requisites

- macOS host with [Tart](https://github.com/cirruslabs/tart) installed
  (`brew install cirruslabs/cli/tart`) and `sshpass`
  (`brew install hudochenkov/sshpass/sshpass`).
- The AH base image present locally:
  ```sh
  tart list | grep ah-test-runner-macos-v2
  ```
  If absent, build it once via
  `scripts/dev-vm/build-tart-image.sh --ah-binary $PWD/"${CARGO_TARGET_DIR:-target}"/debug/ah`.
- A built `ah` binary at `target/debug/ah` (or `target/release/ah`; under `$CARGO_TARGET_DIR` if set):
  ```sh
  direnv exec . cargo build -p ah-cli --bin ah
  ```
- **Optional**: Apple Developer codesign credentials, set in your shell:
  - `CODESIGN_IDENTITY` — the SHA-1 of your `Apple Development:` cert.
  - `CSC_NAME` — the human-readable cert name.
  - `AH_CODESIGN_P12` — path to a `.p12` export of the cert.
  - `~/.ah-codesign-p12-password` — file containing the `.p12` password.

  Without these, the recipe still runs; the FSKit extension deploy
  step degrades gracefully and produces an image suitable for
  everything except FSKit-extension activation. See
  [how-to-set-up-code-signing-for-fskit-development.md](how-to-set-up-code-signing-for-fskit-development.md).

## Build invocation

From the repository root:

```sh
direnv exec . "${CARGO_TARGET_DIR:-target}"/debug/ah vm build --recipe .ah/vm-recipe.toml
```

The driver will:

1. Compute the recipe's cache key (sha256 over the resolved base image
   digest, the recipe TOML bytes, every stage script's content, the
   sorted `cache_key_inputs` glob expansions, the `ah` binary's own
   self-digest, the host arch, and the target backend).
2. Look up the cache key in `~/.cache/agent-harbor/vm-images/index.json`.
   On a hit, re-tag the existing image and exit. On a miss, continue.
3. Clone `ah-test-runner-macos-v2` into a working VM named
   `ah-macos-tahoe-agent-harbor-build-<ts>`, attaching the repo root
   as a virtio-fs share at tag `host-ah` (read-only).
4. Boot the working VM, wait for SSH.
5. Run each stage script against the booted VM (the host invokes the
   script over SSH as the recipe-declared `user`; today that's
   `admin`).
6. On success, stop the VM, `tart clone <working> ah-macos-agent-harbor`,
   delete the working VM, record the cache key, and apply the
   recipe's tags (`latest`, `dirty`).

Expect the first cold build to take **30–60 minutes** depending on
your nixpkgs binary cache state. Subsequent rebuilds hit the cache
on the cheap stages.

## Using the image

(This section will be filled in once SC6 lands the
`ah codex --sandbox vm --project-image ah-macos-agent-harbor` flow.
For now the image is reachable directly:)

```sh
tart run --no-graphics ah-macos-agent-harbor &
sleep 30
TART_IP=$(tart ip ah-macos-agent-harbor)
sshpass -p admin ssh \
  -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null \
  admin@${TART_IP} \
  "cd ~/agent-harbor && nix develop --command which cargo"
tart stop ah-macos-agent-harbor
```

## Troubleshooting

### Cache miss when nothing visible changed

The cache key includes the SHA-256 of the `ah` binary itself
(`ah --self-digest`). A nightly rebuild of `ah-cli` produces a new
binary even when no source changed (timestamp embedded by `cargo`),
which invalidates every recipe's cache. If you want a stable cache
across rebuilds, use a release-mode `ah` binary built with a fixed
`SOURCE_DATE_EPOCH`.

### Codesign step skipped

The recipe's `[[stage.secret]]` and `[[stage.host_file]]` entries for
the Apple codesign material are all marked `optional = true`. If
`CODESIGN_IDENTITY` is unset (or `AH_CODESIGN_P12` points at nothing),
the driver silently omits them from the stage env and `stage2-project.sh`
falls through its `if [[ ! -x "$HOME/codesign-shim/codesign" || ! -f
"$HOME/.ah-codesign-p12-password" ]]` guard, exiting that sub-step
without running. The image still builds and is useful for everything
except FSKit extension activation.

### `tart clone` fails with "image not found"

The recipe's `[base].image` is `ah-test-runner-macos-v2`. If the
base image is not in your local Tart store you'll see
`Error: image_digest(ah-test-runner-macos-v2): VM 'ah-test-runner-macos-v2' not found`.
Build the base first with
`scripts/dev-vm/build-tart-image.sh --ah-binary $PWD/"${CARGO_TARGET_DIR:-target}"/debug/ah`.

### Stage script errors

Some failure modes are inherent to today's SC4 driver. See
[Known limitations](#known-limitations) below.

## Known limitations

The recipe-driven build pipeline (SC4) is new in AH 1.6, and a handful
of seams are still being shaken out:

- **`stage2-project.sh` is host-side.** The current script is the
  hand-rolled host-orchestrator (`vm_ssh "$IP" …`, `vm_scp "$IP" …`).
  The recipe driver, however, scp's the stage script into the VM and
  runs it INSIDE the VM. The two models don't compose cleanly: an
  in-VM copy of `stage2-project.sh` would try to SSH into its own
  IP, which fails. Until the script is refactored to be in-VM-native
  (drop the `vm_*` wrappers, just run the commands directly) the
  recipe-driven build of agent-harbor itself cannot complete. Run the
  legacy `scripts/dev-vm/prepare.sh` pipeline instead while the
  refactor is in flight; the recipe is in tree so the cache-key
  machinery, parser, and Tart backend mount/finalize paths can be
  validated end-to-end as their own seams.
- **`ah vm shell` and `ah vm import`** are stubs (SC4 ships a clear
  "not yet implemented" message).
- **Per-stage cache index.** `--from-stage <NAME>` is parsed but the
  driver does not yet have per-stage cache entries — only the
  top-level recipe key.
- **`[output].retention.older-than`** is parsed but not enforced
  (creation timestamps aren't surfaced by every backend yet).

These are tracked under SC4 / SC5 in
[AH-Server-Consolidation.plan.org](../../specs/Public/AH-Server-Consolidation.plan.org).

## See also

- [Project-VM-Recipes.md](../../specs/Public/Project-VM-Recipes.md) —
  the recipe format and driver semantics spec.
- [Cloud-VM-Base-Images.md](../../specs/Public/Cloud-VM-Base-Images.md)
  — the Layer-2 base image pipeline `ah vm push` delegates to.
- `scripts/dev-vm/build-tart-image.sh` — the Layer-2 base image
  builder this recipe layers on top of.
- `scripts/dev-vm/prepare.sh` — the legacy host-side orchestrator that
  the recipe will replace once the stage-script refactor lands.
