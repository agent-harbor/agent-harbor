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

## Cause — NOT yet established

**The earlier claim in this document was unsupported and is withdrawn.** It said
the ephemeral guests are unprivileged id-mapped containers, so "ownership
behaves differently" and the `chown`/`unlink` failures follow. Probing both
container kinds directly does not support that:

| probe (as root inside)     | unprivileged GARM guest | privileged container |
| -------------------------- | ----------------------- | -------------------- |
| `chown 12345:12345`        | works                   | works                |
| `chown 1000001:1000001`    | works                   | works                |
| `mknod` a character device | works                   | works                |
| `CapEff`                   | `000001ffffffffff`      | `000001fcfdfcffff`   |

The unprivileged guest's root is _not_ obviously weaker here — it chowns to
arbitrary uids, and its effective capability set is actually **fuller** than the
privileged container's, because Incus drops a few capabilities (e.g.
`CAP_SYS_MODULE`, `CAP_SYS_TIME`) from privileged instances. So id-mapping is
not a demonstrated explanation, and making the guests privileged cannot be
assumed to fix these two files.

What is known: the same suite, same 237 files / 8784 tests, produces
baseline-matching results on the bare-metal host and extra failures in
`chown/00.t` and `unlink/00.t` on an ephemeral guest. The differing variable has
**not** been isolated. Untested candidates, roughly in order of suspicion:

- The FUSE server runs as the unprivileged `runner` while the tests run as root
  through `sudo`, so every ownership change has to be performed by an
  unprivileged server against its HostFs backstore. (The local run has the same
  shape, which argues against it — but the backstores differ.)
- The backstore's own filesystem differs: the container's ZFS rootfs or its
  tmpfs `/tmp`, versus whatever `/tmp` is on the bare-metal host.
- `security.syscalls.intercept.mknod` / `.setxattr`, which the GARM guests set
  and a bare-metal host does not, changing what the backstore sees.
- A different host kernel: CI run 38239196741 was served by a guest on a
  different machine than the one the local comparison ran on.

Diagnosing this is now cheap: the capture and upload steps run with
`if: always()`, so a dispatch run keeps `logs/pjdfstest-full-*/` including the
per-file output and `summary.json`. Running just `chown/00.t` and `unlink/00.t`
via `PJDFSTEST_SUDO_TESTS` on both runner classes would isolate it.

**Until that is done, no infrastructure change should be made on the strength of
this document.**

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

## Recommended next step: diagnose before changing anything

The honest state is that `chown/00.t` and `unlink/00.t` diverge between the two
runner classes and **the reason is unknown**. Run those two files alone on each
class (`PJDFSTEST_SUDO_TESTS`, dispatch-only workflow, logs now captured on
failure) and compare. Everything below is contingent on what that shows.

### If it turns out the bare-metal class is the right home

The one thing stopping those runners from mounting FUSE is a stripped
capability, and the fix is a single token of host configuration:

```diff
-CapabilityBoundingSet=CAP_SYS_ADMIN
+CapabilityBoundingSet=CAP_SYS_ADMIN CAP_DAC_READ_SEARCH
```

That is isolated and measured — see
[2026-10-12-fuse-mounts-are-impossible-inside-the-systemd-runners-sandbox](2026-10-12-fuse-mounts-are-impossible-inside-the-systemd-runners-sandbox.md).
Those runners also hold the baseline's own provenance, since it was recorded on
a privileged host.

### On making the ephemeral guests privileged

Worth recording because it was measured, and because the obvious objection to it
does not apply here: these CI workloads are our own code, so the point of the
ephemeral runners is resource containment, not defence against the payload.
Privileged instances keep that containment intact — verified on a privileged
instance of the same image with `limits.memory=4096MiB`:

| property                        | result                                  |
| ------------------------------- | --------------------------------------- |
| `memory.max`                    | 4 GiB, as configured                    |
| allocating 8 GiB against it     | killed, exit 137 — contained            |
| `nproc` / `cpu.max`             | limited to the configured 4             |
| root filesystem                 | own ZFS dataset, dies with the instance |
| FUSE mount as the `runner` user | mounts                                  |
| `uid_map`                       | `0 0 4294967295` (identity)             |

So it is a cheap option with no containment cost. **But it should not be done
for pjdfstest's sake**, because the probes above give no reason to think it
would change those two files — and FUSE already works on the _unprivileged_
guests, which is where `fuse-harness` passes today. There is currently no
established problem that privileged instances solve.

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
