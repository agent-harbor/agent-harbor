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

## Cause: `mknod` of arbitrary device nodes is denied in the guests

Established from the per-file output of dispatch run 38480582353, which the
`if: always()` log capture preserved.

The divergence is **one root failure with a large cascade**. pjdfstest creates
device nodes as fixtures, and in the guests that is refused:

```
not ok 8  - tried 'mknod .../pjdfstest_3cd78... b 0644 1 2', expected 0, got EPERM
not ok 9  - tried 'chmod .../pjdfstest_3cd78.../test 0644', expected ENOTDIR, got ENOENT
not ok 10 - tried 'unlink .../pjdfstest_3cd78...', expected 0, got ENOENT
```

Every later assertion against that node reports `ENOENT` because the node was
never created. Across 1817 failing assertions:

| shape                                        | count |
| -------------------------------------------- | ----- |
| `got ENOENT` (operating on the missing node) | 1127  |
| `got EPERM` (337 of 340 are `mknod`)         | 340   |
| `expected EEXIST, got 0` and similar         | ~336  |
| other (`EISDIR`, `EEXIST`, `EADDRINUSE`)     | 14    |

The third group is the same cascade in another shape: a test pre-creates a node
and then expects a second create to fail with `EEXIST`; because the first
`mknod` silently failed, the second succeeds and returns 0.

### Why the guests refuse it

Incus's `security.syscalls.intercept.mknod` — which the GARM instances set —
performs `mknod` on the container's behalf for a **whitelist of safe devices
only** (null, zero, full, random, urandom, tty). pjdfstest uses arbitrary
majors/minors, e.g. `1 2`, which is not on it. Measured directly:

| environment                     | `c 1 3` (`/dev/null`) | `c 1 2`   | `b 1 2`   |
| ------------------------------- | --------------------- | --------- | --------- |
| unprivileged GARM guest         | OK                    | **EPERM** | **EPERM** |
| privileged instance, same image | OK                    | OK        | OK        |
| bare-metal host as root         | —                     | OK        | —         |

This is **not** about id-mapping, the earlier withdrawn explanation, and it is
not about `chown`: the unprivileged guest chowns to arbitrary uids perfectly
well. An earlier probe of `mknod` here was misleading because it happened to
use `c 1 3`, which is on the whitelist.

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

## Recommendation: make the ephemeral instances privileged

This is the change that fixes it, and the objection raised against it earlier
does not apply. These CI workloads are our own code; the ephemeral runners exist
to contain disk and memory, not to defend against the payload. Privileged
instances keep that containment fully intact — measured on a privileged instance
of the same image with `limits.memory=4096MiB`:

| property                        | result                                  |
| ------------------------------- | --------------------------------------- |
| `memory.max`                    | 4 GiB, as configured                    |
| allocating 8 GiB against it     | killed, exit 137 — contained            |
| `nproc` / `cpu.max`             | limited to the configured 4             |
| root filesystem                 | own ZFS dataset, dies with the instance |
| FUSE mount as the `runner` user | mounts                                  |
| arbitrary `mknod`               | works                                   |

So the containment that justifies the ephemeral runners survives, and the one
operation pjdfstest needs becomes available.

**Not yet confirmed end to end.** What is measured is the mechanism — that
`mknod c 1 2` is refused in the guests, that essentially every failing assertion
traces to that refusal, and that a privileged instance permits it. The full
suite has not been run inside a privileged instance, so "the suite then matches
the baseline" is a well-founded prediction, not a result. Confirm it by
dispatching this workflow once a privileged pool exists.

### Alternative, if privileged instances are unwanted

Run pjdfstest in a **KVM guest on the ephemeral runners** — a real kernel
imposes no mknod whitelist. This was the original design: `git log` shows the
workflow was written for `runs-on: [self-hosted, nixos, x86-64-v3, microvm]` and
moved to `bare-metal` only because no runner served `microvm`. The guests can
host one today: `/dev/kvm` is present as `crw-rw-rw-`, the `runner` user can
open it, `qemu-system-x86_64` is in the image, the CPU exposes `vmx`, and the
repo ships `vm-harness`, `nix/vm-recipes/` and `.ah/vm-recipe-linux.toml`. More
work than a config flag, and the right answer only if privileged is ruled out.

The bare-metal `CAP_DAC_READ_SEARCH` fix remains valid for letting those runners
mount FUSE at all, but it is no longer the recommended home for this suite.

### Rejected

- **A second baseline for the unprivileged environment.** Cheapest, and still
  the worst option: it would bake whatever the container does into an
  expectation, so a genuine permission bug in our FUSE implementation could land
  green on that leg. Catching exactly that is why pjdfstest exists. This holds
  regardless of what the diagnosis above finds.

### Noted, no longer a blocker

An earlier draft rejected privileged ephemeral instances on the grounds that
they hand untrusted CI workloads host root. That reasoning does not apply: the
code under test is our own, and the ephemeral runners exist to contain disk and
memory, which privileged instances still do (measured above). The option is
rejected now only for lack of a problem it solves.
