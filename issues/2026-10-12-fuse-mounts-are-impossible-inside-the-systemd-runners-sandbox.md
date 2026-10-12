# FUSE mounts are impossible inside the systemd runners' sandbox, so fs-tests.yml cannot pass there

|             |                                                                     |
| ----------- | ------------------------------------------------------------------- |
| Status      | resolved for the ephemeral runners; open for bare-metal             |
| Recorded    | 2026-10-12                                                          |
| Observed in | agent-harbor `e2ca99699` (`docs/zfs-namespace-delegation-research`) |
| Area        | CI runner configuration, FUSE harness, fs-tests.yml                 |

## Observed

`fs-tests.yml` fails on the `bare-metal` self-hosted runners at the very first
harness, always in the same place:

```
fusermount3: unsafe option suid ignored
fusermount3: mount failed: Permission denied
```

The identical harness passes on the same physical machine from a developer
shell: `just ci-fuse-harness` is 7/7 green on `gpu-server-002`, which is the host
that served the failing run `38186605414`.

## Cause

The runner is a systemd service with a sandbox:

```
# systemctl cat github-runner-agent-harbor-001.service
ProtectSystem=strict
PrivateTmp=true
ProtectHome=true
NoNewPrivileges=no
CapabilityBoundingSet=CAP_SYS_ADMIN
```

**The cause is `CapabilityBoundingSet=CAP_SYS_ADMIN`.** Reproduced with
`systemd-run`, as the runner's own user, running
`scripts/check-fuse-prereqs.sh --provision` (whose last check is a real mount):

| property set                                       | mount      |
| -------------------------------------------------- | ---------- |
| the full runner sandbox                            | fails      |
| the full sandbox **minus** `CapabilityBoundingSet` | **mounts** |
| `CapabilityBoundingSet=CAP_SYS_ADMIN` alone        | fails      |
| no sandboxing at all                               | mounts     |

Restricting the bounding set to _only_ `CAP_SYS_ADMIN` strips the capability
root normally relies on to bypass file permission checks, so the setuid
`fusermount3` cannot open what it needs and the kernel answers **EACCES**. That
is why the error is `Permission denied` rather than the `Operation not
permitted` a missing mount privilege produces.

The minimal fix is one token — add a DAC capability back:

| bounding set                          | mount      |
| ------------------------------------- | ---------- |
| `CAP_SYS_ADMIN`                       | fails      |
| `CAP_SYS_ADMIN CAP_SETUID CAP_SETGID` | fails      |
| `CAP_SYS_ADMIN CAP_SETPCAP`           | fails      |
| `CAP_SYS_ADMIN CAP_DAC_READ_SEARCH`   | **mounts** |
| `CAP_SYS_ADMIN CAP_DAC_OVERRIDE`      | **mounts** |

`CAP_DAC_READ_SEARCH` is the narrower of the two that work (read and traverse
only, no write override) and is the recommended change. Every other hardening
property — including `ProtectSystem=strict` — can stay exactly as it is.

### Correction

This document first claimed `ProtectSystem=strict` was the cause, on the
strength of a bisection that varied one property at a time against a
_different_ baseline. That was wrong: with the rest of the sandbox in place,
`ProtectSystem=no` fails just as `ProtectSystem=strict` does. The earlier
single-property runs each omitted `CapabilityBoundingSet`, which is what
actually mattered, so they all passed and pointed at the wrong property. The
mount location is likewise irrelevant — `/tmp`, the runner work directory and
`/dev/shm` all fail together and all succeed together.

## What this is NOT

Three plausible causes were ruled out with measurements, because each had been
asserted somewhere:

- **Not missing sudo.** `sudo -l -U github-runner-agent-harbor-001` reports
  `(ALL : ALL) SETENV: NOPASSWD: ALL`, and the user is in `wheel`. The old
  concern that "the CI servers lacked proper sudo access" no longer holds on
  these runners.
- **Not `user_allow_other`.** `/etc/fuse.conf` contains `user_allow_other`, and
  the mount fails with _and_ without `--allow-other`. `mount-fuse.sh` used to
  print exactly that guess on the failure path; it now prints real diagnostics.
- **Not a non-setuid `fusermount3`.** That is a real adjacent bug, fixed in
  `e2ca99699`: a PATH without `/run/wrappers/bin` resolves the store binary,
  which cannot escalate (`-r-xr-xr-x`) and fails with EPERM
  (`Operation not permitted`). The sandbox failure is a different errno —
  EACCES, `Permission denied` — and happens _with_ the setuid wrapper. The
  NixOS wrapper re-execs the store binary with an absolute argv[0], which is
  why the CI message names a `/nix/store/...` path even though the wrapper ran.

## Consequence

`fs-tests.yml` was enabled on 2026-10-12 on the strength of both jobs passing
locally on runner-class hardware, then disabled again once this was understood:
left enabled it would fail on every pull request into `dev`. Local evidence from
a developer shell does not transfer to these runners, because the shell is not
inside the service sandbox.

## Resolution: the ephemeral Incus runners can mount FUSE

Measured, and the jobs were moved there. A container was launched from the live
runner image (`vmh-linux-runner`, Debian bookworm) with the same configuration
the GARM guests carry (`security.nesting`,
`security.syscalls.intercept.mknod`), then exercised as the guests' real
`runner` user:

| fact                                  | ephemeral guest                                            |
| ------------------------------------- | ---------------------------------------------------------- |
| `/dev/fuse`                           | present, `crw-rw-rw-`                                      |
| `fusermount3`                         | setuid root, mode 4755 (Debian, not a wrapper)             |
| in-guest runner service               | `User=runner`, **no** ProtectSystem/PrivateTmp/ProtectHome |
| `runner` sudo                         | `(ALL) NOPASSWD: ALL`                                      |
| mount as `runner`, no `allow_other`   | **rc=0 — mounts**                                          |
| mount as `runner`, with `allow_other` | rc=1, `user_allow_other` not set                           |

The in-guest runner is an ordinary unhardened service, which is precisely what
the bare-metal runners are not. The only gap is `user_allow_other` being
commented out in the image's `/etc/fuse.conf`. The harnesses need it, because
several mount as the unprivileged user and then reach the mount through `sudo`
(the control-plane harness runs the control CLI with `sudo -E`, pjdfstest runs
`prove` under sudo), and without `allow_other` a FUSE mount is reachable only by
the mounting user — root included.

`scripts/check-fuse-prereqs.sh --provision` adds that line using the runner's
own passwordless sudo and then **proves the mount works** before any harness
runs, so a runner that cannot mount fails with one line rather than inside a
harness. Enabling `user_allow_other` in the image recipe would be the better
long-term home for it.

Verified to classify all three environments correctly:

| environment                                | result                                     |
| ------------------------------------------ | ------------------------------------------ |
| NixOS dev shell                            | 4/4 ok, exit 0                             |
| ephemeral image as `runner`, fresh         | `user_allow_other` + mount MISSING, exit 1 |
| ephemeral image as `runner`, `--provision` | 4/4 ok, exit 0                             |
| bare-metal systemd sandbox, `--provision`  | mount MISSING (EACCES), exit 1             |

`fs-tests.yml` now runs on `[self-hosted, linux, x64, ephemeral]` with that
prerequisite step, and its old comment — which justified `bare-metal` by
claiming FUSE "is not possible in an ephemeral container" — is corrected: the
ephemeral guests are the only place it is possible today. Timeouts were raised
to 180 minutes, matching ci.yml's ephemeral job, because a fresh guest builds
the closure cold.

### Still open for the bare-metal runners

Nothing in this repository fixes them, but the fix is now known and narrow: in
the NixOS `github-runner` module for these hosts, change

```
CapabilityBoundingSet=CAP_SYS_ADMIN
```

to

```
CapabilityBoundingSet=CAP_SYS_ADMIN CAP_DAC_READ_SEARCH
```

Host configuration, outside this repository, and it keeps every other hardening
property. That is worth doing even though the direction is to decommission
these runners, because it is the only thing standing between pjdfstest and a
runner class with real uid semantics — see
[2026-10-12-pjdfstest-has-no-runner-class-it-can-pass-on](2026-10-12-pjdfstest-has-no-runner-class-it-can-pass-on.md).
