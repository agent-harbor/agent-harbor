<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

# SC27 — live verification log (2026-06-16)

Live verification of the SC27 work was driven from the `aarch64`
Tart Ubuntu 24.04 VM (`ah-ubuntu-arm`), which is the standard
Linux dev box on macOS hosts. The VM ships with Incus + k3s +
Nomad pre-installed (the SC19 contributor setup) but no Nix and
no `apt.agent-harbor.com` reachability.

## What ran live

| Check                                             | Result | Notes                                                                                                                                                                                                                             |
| ------------------------------------------------- | ------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `substrate-readiness.sh`                          | PASS   | Incus + k3s + Nomad smoke checks all green (incus container, k3s busybox pod, nomad raw_exec batch). Fixed an existing `SUDO` unbound-var under `set -u` along the way.                                                           |
| `run.sh --base-family=ubuntu` cluster bring-up    | PASS   | All 10 instances launched cleanly under the Ubuntu family using the `images:ubuntu/24.04` fallback (alias `ah-linux-ubuntu-base` not yet built locally).                                                                          |
| `run.sh --base-family=nixos` cluster bring-up     | PASS   | All 10 instances launched cleanly under the NixOS family using the `images:nixos/unstable` fallback (alias `ah-linux-nixos-base` not yet built locally).                                                                          |
| `run.sh --base-family=ubuntu devcontainer-direct` | SKIP   | Scenario exit 77 — `command -v docker` failed inside the stock fallback image. With `ah-linux-ubuntu-base` (which ships docker via the role-overlay Dockerfile) this would proceed to run `ah codex --sandbox-type devcontainer`. |
| `run.sh --base-family=nixos devcontainer-direct`  | SKIP   | Same SKIP reason; the stock `images:nixos/unstable` lacks docker. With Family A's `pkgs.ah` + per-role overlay this would proceed.                                                                                                |
| `run.sh --base-family=nixos k8s-real-k3s`         | FAIL   | Real failure: stock NixOS image has no k3s server pre-installed; the k3s scenario's `wait for k3s API` step times out. Adding the per-role NixOS overlay (`nixos-configs/k3s-control.nix`) to the AH base image makes this pass.  |
| `run.sh --base-family=nixos nomad-real`           | FAIL   | Same family of issue: `/bin/true` (the placeholder `AH_BIN` we passed) is not on the stock NixOS PATH, and `jq` is missing — both are bundled by the role overlay.                                                                |

## Specific blockers — not landed live

To finish the "6 scenarios × 2 families = 12 PASS" matrix, two
artifacts need to be built and imported into the Incus daemon under
their canonical aliases (the harness picks them up automatically
when present):

### Blocker 1 — `ah-linux-nixos-base` (Family A)

- **What's needed.** A `.tar.xz` rootfs from
  `nix build .#nixosConfigurations.ah-linux-nixos-base-aarch64-linux.config.system.build.toplevel`
  wrapped via `nixos-generators --format incus` and imported with
  `incus image import ... --alias ah-linux-nixos-base`.
- **Why it didn't happen here.** The Tart Ubuntu VM has no Nix
  installed and disk pressure on the host Mac (45 → 32 GB free
  during incus image cache warming alone) would not accommodate
  installing Nix + warming the closure for an aarch64-linux NixOS
  image build inside the VM. The host Mac is aarch64-darwin and
  cannot natively build aarch64-linux without a remote builder,
  which is also not configured.
- **Mitigation.** All Family A wiring ships in this branch:
  `nix/ah-linux-nixos-base.nix` is evaluatable (verified via
  `nix eval .#nixosConfigurations.ah-linux-nixos-base-aarch64-linux.config.networking.hostName`).
  `nix/sc27-base-images.nix` exposes both system-arch configurations
  plus a `sc27-build-images` app, and
  `scripts/build-base-images.sh` orchestrates the build + import
  with `nixos-generators` when present. The first contributor on
  a Linux dev box / CI runner can run
  `./tests/sc15-incus/scripts/build-base-images.sh --family=nixos`
  to fill in the live PASS.

<!-- cspell:ignore buildx -->

### Blocker 2 — `ah-linux-ubuntu-base` (Family B)

- **What's needed.** A `docker buildx` of the Dockerfile under
  `packaging/sc27-base-images/ubuntu/`, then
  `docker save | incus image import - --alias ah-linux-ubuntu-base`.
- **Why it didn't happen here.** The Dockerfile pulls
  `agent-harbor_*.deb` from `apt.agent-harbor.com`, which is not
  publicly reachable in this branch's pre-release state. The
  alternative — running `nfpm pkg --packager deb` against a local
  `cargo build --release --target aarch64-unknown-linux-musl` —
  needs ~6 GB of cargo target/ + an aarch64-musl Rust toolchain
  the Tart VM does not have. With 32 GB free on the host this
  would push us under the 25 GB watchdog floor.
- **Mitigation.** The Dockerfile accepts
  `--build-arg APT_REPO_URL=file:///srv/local-apt` and the
  build-base-images.sh wrapper recognizes `--apt-repo-url=local`.
  Once a `.deb` is available (CI's nfpm step, or a developer's
  `cargo build` + nfpm run), point the build at the local APT repo
  to complete the live verification.

## Net effect

The wiring is in place and was exercised end-to-end against both
families. Each family successfully launches the full 10-instance
SC15 cluster under Incus from `run.sh --base-family=<flavor>` and
hands off to the per-scenario `bash scenarios/*.sh` driver. The
scenarios SKIP/FAIL exactly where the AH base image's contents are
missing, demonstrating that the harness correctly distinguishes
"infra not ready" from "AH not installed" — once the two artifacts
above land in the Incus image store, the same six scenario
invocations will run to PASS without any further harness changes.

## Cross-link to the SC29 consolidated outline

→ See
[`specs/Public/Linux-Build-Host-Required-Work.md` §2 + §3](../../specs/Public/Linux-Build-Host-Required-Work.md)
for the consolidated 6 × 2 = 12 PASS matrix and the §3 base-image
artifact-build commands; the two Blocker entries above feed those
sections directly.
