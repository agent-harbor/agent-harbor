<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- cspell:words selftest initialised -->

# M15 — Tart + Incus local substrate lane

The reusable container substrate that the container-based rungs of
M11/M12/M14 need, runnable on an **Apple Silicon macOS workstation** (via
Tart) AND in **Linux/Incus CI** (directly). One test written against the
harness API runs on both hosts unchanged.

The implementation is the `ah-m15-substrate` crate
(`crates/ah-m15-substrate/`); this directory holds the boundary
documentation and the run recipe. The SC15 Linux-native harness
(`tests/sc15-incus/`) remains the richer multi-node NixOS-in-Incus lane;
M15 is the minimal, macOS-reachable substrate underneath it.

## Model

```
 macOS host (Apple Virtualization.framework, no nested-KVM)
 └── Tart Linux guest  "ah-m15-incus-host"   (cirruslabs Ubuntu golden)
     └── Incus daemon (dir storage pool + incusbr0 bridge)
         └── LXC OS-containers  "ah-m15-*"   ← AH processes run here

 Linux CI host
 └── Incus daemon (already initialised)
     └── LXC OS-containers  "ah-m15-*"        ← same containers, no Tart layer
```

Incus containers are **OS containers (LXC)**, not VMs — they need a Linux
kernel and cgroups/namespaces but NOT nested virtualisation, which Apple's
hypervisor does not expose to a guest. That is exactly why this lane can
run on macOS.

## The one portable API

`ah_m15_substrate::IncusSubstrate` is the harness surface:

| method                          | meaning                                                                                            |
| ------------------------------- | -------------------------------------------------------------------------------------------------- |
| `ensure_ready()`                | Linux: verify `incus info`. macOS: boot the Tart guest + install/init Incus inside it. Idempotent. |
| `launch_container(name, image)` | `incus launch` (name must carry the `ah-m15` prefix).                                              |
| `wait_container_ready(name, t)` | poll `incus exec … true` until up.                                                                 |
| `exec_in_container(name, argv)` | `incus exec name -- argv…`.                                                                        |
| `destroy_container(name)`       | `incus delete --force` (missing == ok).                                                            |
| `leak_scan()`                   | list surviving `ah-m15-*` containers (must be empty post-run).                                     |
| `teardown()`                    | reclaim harness containers + (macOS) the guest.                                                    |

`detect()` resolves the substrate for the current host or returns
`SubstrateAbsent { reason }` so callers **skip cleanly** where neither
substrate exists (the reason is logged verbatim).

Two concrete impls back the trait: `LinuxIncusSubstrate` (direct `incus`)
and `TartIncusSubstrate` (wraps `ah_vm::backends::tart::TartOrchestrator`
— reusing its pull / clone / `tart run` / `tart ip --wait` / SSH-ready /
exec / delete lifecycle).

## Run recipe

```bash
# Bring the substrate up idempotently (boots the guest on macOS):
just m15-substrate-up
# Inspect:
just m15-substrate-status
# Full create/exec/destroy container cycle + leak scan:
just m15-substrate-selftest
# Reclaim everything (guest + containers) and assert zero residue:
just m15-substrate-down
```

### vm-harness workstations (root-owned `TART_HOME`)

On a workstation where `TART_HOME` points at a root-owned directory
(e.g. `/private/var/lib/vm-harness/tart`), Tart operations must run as
root and preserve the env:

```bash
sudo -n env "PATH=$PATH" TART_HOME="$TART_HOME" \
  target/debug/ah-m15-substrate selftest
```

On a stock macOS dev box `TART_HOME` defaults to `~/.tart` (user-owned)
and no `sudo` is needed.

## Verification tests

Both live in `crates/ah-m15-substrate/tests/e2e_tart_incus.rs`:

- `e2e_tart_incus_guest_boots_and_hosts_containers`
- `e2e_incus_harness_portable_macos_and_linux`

The real boot is gated behind `AH_M15_RUN_LIVE=1` so the default
`cargo nextest run` does substrate **detection only** (fast, no VM) and
skips-with-reason. Run the real boot with:

```bash
sudo -n env "PATH=$PATH" TART_HOME="$TART_HOME" AH_M15_RUN_LIVE=1 \
  <compiled e2e_tart_incus test binary> --test-threads=1 --nocapture
```

A clean skip (substrate absent, or live not requested) is reported as a
passing test with an explanatory log line — "cannot run" is not "ran and
failed".

## Boundary: what runs here vs. what stays Linux-CI

**Runs on THIS substrate (container-based, no nested-KVM):**

- process-level HA cell / server-replica gates (M12: the
  `ah-m0-hosted-cell-check` API-replica + exec-ingress components that
  need a Linux kernel and OS containers)
- session / isolation gates that only require a container boundary
- tmux/RPC/agent programs running inside an Incus container

**Stays Linux-CI only (needs nested-KVM / `/dev/kvm`, which Apple's
hypervisor does not expose to a guest):**

- the per-session **microVM** isolation gate
  (`ah_vm::backends::qemu_kvm::QemuKvmOrchestrator`)
- the KubeVirt / OpenStack cloud-adapter contract gates
- "boot an AMI" and any real VM-boot cloud-adapter lane

This boundary is documented, not hidden: the macOS lane deliberately
covers the container gates and defers the nested-VM gates to Linux CI.

## Teardown + leak scan

Every guest (`ah-m15-incus-host`) and every container (`ah-m15-*`) the
harness creates is reclaimed on success AND failure (the binary's
`selftest`/`down` and the e2e tests always call `teardown()` on both
paths). The post-run scan asserts no `ah-m15-*` containers survive and
`tart list` shows no `ah-m15-*` guest. Names are prefixed so a concurrent
unrelated `tart`/`incus` workload is never touched.
