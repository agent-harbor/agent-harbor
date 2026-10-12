# FUSE mounts are impossible inside the systemd runners' sandbox, so fs-tests.yml cannot pass there

|             |                                                                     |
| ----------- | ------------------------------------------------------------------- |
| Status      | open                                                                |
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

Reproduced locally with `systemd-run`, as the runner's own user, invoking
`/run/wrappers/bin/fusermount3` with the option string the FUSE host uses:

| environment                          | result                       |
| ------------------------------------ | ---------------------------- |
| runner user, **no** sandbox          | `rc=0` — mounts              |
| runner user, **full** runner sandbox | `rc=1` — `Permission denied` |
| `PrivateTmp=true` alone              | `rc=0` — mounts              |
| `ProtectHome=true` alone             | `rc=0` — mounts              |
| `ProtectSystem=strict` alone         | `/tmp` not even writable     |

`ProtectSystem=strict` is the property that matters. With `PrivateTmp` the
directory is writable, but mounting onto it is still refused.

**No mount location escapes it.** Under the full sandbox, all three fail
identically:

| target                                          | result            |
| ----------------------------------------------- | ----------------- |
| `/tmp`                                          | Permission denied |
| `/var/lib/github-runner-work/agent-harbor-001/` | Permission denied |
| `/dev/shm`                                      | Permission denied |

So this is **not** fixable by changing where the harness mounts, and not
fixable in this repository at all.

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

## Possible resolutions

1. **Relax the sandbox for runners that need FUSE** — drop
   `ProtectSystem=strict` (or carve out what FUSE needs) in the NixOS
   `github-runner` module for these hosts. Host configuration, outside this
   repository.
2. **Move the job to the ephemeral Incus runners.** Those do not run the test
   inside this systemd sandbox, which makes them the more promising target and
   lines up with the standing goal of decommissioning the systemd runners. Not
   yet measured: an unprivileged container also needs `/dev/fuse` and
   `user_allow_other`.
3. **Give FUSE its own runner class** with the sandbox relaxed, keeping the
   stricter configuration for everything else.

Until one of these lands, the harnesses are only runnable by hand, where they
pass.
