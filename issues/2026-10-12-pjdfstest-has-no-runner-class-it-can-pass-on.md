# pjdfstest needs FUSE and real uid semantics, and no runner class offers both

|             |                                                                     |
| ----------- | ------------------------------------------------------------------- |
| Status      | open                                                                |
| Recorded    | 2026-10-12                                                          |
| Observed in | agent-harbor `f771aadfd` (`docs/zfs-namespace-delegation-research`) |
| Area        | CI runner configuration, pjdfstest, fs-tests.yml                    |

## Observed

The `pjdfstest` job of `fs-tests.yml` fails on the ephemeral Incus runners, in a
way the local run on bare metal does not. Both ran the same amount of work —
`Files=237, Tests=8784` — but the results diverge:

| run                                  | failing programs                                            |
| ------------------------------------ | ----------------------------------------------------------- |
| gpu-server-002, by hand              | `chown/00.t` (TODO passes), `chmod/12.t` — matches baseline |
| ephemeral runner, CI run 38239196741 | `chown/00.t` **and** `unlink/00.t`, hundreds of subtests    |

`specs/AgentHarborFS/pjdfstest.baseline.json` records the first set, so the
harness's own baseline comparison rejects the second. Examples of the new
failures: `unlink/00.t` subtests 14-16, 18-20, 36-45, 59-66, 84-87, 90-93;
`chown/00.t` across most of its range.

## Cause

The ephemeral guests are **unprivileged, id-mapped containers**
(`volatile.idmap.current` maps nsid 0 to host uid 1000000). Inside them,
container-root is not host-root, and `/dev/fuse` itself shows as
`65534:65534`. pjdfstest's `chown` and `unlink` files assert POSIX ownership
and sticky-bit behaviour that depends on real uid/gid semantics, so they
legitimately behave differently there. These are **environment divergence, not
regressions**, and the baseline — recorded on a privileged host — cannot
adjudicate them.

That leaves the suite with two requirements that no available runner class
satisfies together:

| requirement              | bare-metal runners            | ephemeral Incus guests          |
| ------------------------ | ----------------------------- | ------------------------------- |
| mount FUSE               | **no** (ProtectSystem=strict) | yes                             |
| real POSIX uid semantics | yes                           | **no** (unprivileged, idmapped) |

The FUSE half is documented in
`issues/2026-10-12-fuse-mounts-are-impossible-inside-the-systemd-runners-sandbox.md`.

## Also fixed while establishing this

Two defects were in the way and are repaired, so a future attempt starts from a
cleaner place:

- **The privileged phase could not start on Debian.** It exited 127 at
  "Preparing privileged mount for sudo-only subset". Debian's sudoers sets
  `Defaults secure_path="/usr/local/sbin:...:/bin"`, which replaces PATH for
  the sudo'd command, so no Nix path survived and a bare `just` was not found.
  NixOS sets no `secure_path`, which is why it worked by hand. The script now
  names `just` by absolute path and forwards PATH.
- **The log capture did not run on failure.** "Capture pjdfstest logs path" had
  no `if: always()`, so it was skipped exactly when the suite failed, leaving
  "Upload pjdfstest logs" with no path and failing too — the step meant to
  explain a failure was disabled by it. Both now run with `if: always()`.

## Consequence

`pjdfstest` is now **dispatch-only** (`if: github.event_name ==
'workflow_dispatch'`) and no longer `needs: fuse-harness`, so it cannot report
red on every pull request while this is unresolved. `fuse-harness` is
unaffected and passes on the ephemeral runners.

## Recommended resolution

**Add `CAP_DAC_READ_SEARCH` to the bare-metal runners' bounding set, and move
pjdfstest back there.** One token of host configuration:

```diff
-CapabilityBoundingSet=CAP_SYS_ADMIN
+CapabilityBoundingSet=CAP_SYS_ADMIN CAP_DAC_READ_SEARCH
```

Those runners already have the real uid semantics this suite needs; the only
thing they lacked was the ability to mount FUSE, and that turned out to be a
capability the sandbox stripped rather than anything about filesystem
protection. Every other hardening property stays, `ProtectSystem=strict`
included. Measured in
[2026-10-12-fuse-mounts-are-impossible-inside-the-systemd-runners-sandbox](2026-10-12-fuse-mounts-are-impossible-inside-the-systemd-runners-sandbox.md).

### The durable answer, if the systemd runners are decommissioned

Run pjdfstest in a **KVM guest on the ephemeral runners**. A real kernel gives
real uid semantics, and FUSE works inside it. This was the original design:
`git log` shows this workflow was written for
`runs-on: [self-hosted, nixos, x86-64-v3, microvm]` and only moved to
`bare-metal` because no runner served the `microvm` label — not because a VM
was the wrong shape. The ephemeral guests can host one today: `/dev/kvm` is
present as `crw-rw-rw-` (the GARM instance config passes it explicitly with
`mode: "0666"`), the `runner` user can open it, `qemu-system-x86_64` is already
in the image, and the host CPU exposes `vmx`. The repo also already ships VM
tooling (`vm-harness`, `nix/vm-recipes/`, `.ah/vm-recipe-linux.toml`).

Costs more to build than one token, so it is the second step, not the first.

### Rejected

- **Privileged ephemeral guests** (`security.privileged=true`). It would work,
  but it gives untrusted CI workloads effective host root, and it is no longer
  necessary now that the bare-metal fix is a single capability.
- **A second baseline for the unprivileged environment.** Cheapest, and the
  worst of the three: it would bake the unprivileged container's ownership
  behaviour into an expectation, so a genuine permission bug in our FUSE
  implementation could land green on that leg. Catching exactly that is why
  pjdfstest exists.
