# `test_drop_reaps_owned_dbus_and_removes_runtime` fails on every ephemeral GARM runner because the image cannot start a private D-Bus

|             |                                                               |
| ----------- | ------------------------------------------------------------- |
| Status      | fixed in repo (`92b080140`); awaiting an ephemeral-runner run |
| Recorded    | 2026-10-10                                                    |
| Observed in | agent-harbor `dev` (`4cd27fe47`), PR #649 CI                  |
| Area        | GARM ephemeral runner image, Rust tests gate, linux_substrate |

## Observed

`ah-cli use_cmd::desktop::linux_substrate::tests::test_drop_reaps_owned_dbus_and_removes_runtime`
fails whenever the `x86_64-linux` Rust shard is scheduled onto an ephemeral
GARM runner, and passes on the persistent ones:

| run                  | runner                            | pool       | result   |
| -------------------- | --------------------------------- | ---------- | -------- |
| #649 linux attempt 2 | a `garm-*` ephemeral guest        | ephemeral  | **FAIL** |
| #649 linux attempt 3 | a different `garm-*` guest        | ephemeral  | **FAIL** |
| #644 linux           | `gpu-server-001-agent-harbor-002` | persistent | pass     |

The failure is the private bus refusing to come up at all:

```
start private D-Bus: private D-Bus did not publish its socket
Caused by: managed child exited before publishing its socket: exit status: 1
```

panicking at `crates/ah-cli/src/use_cmd/desktop/linux_substrate.rs:860:14`.

Note what the error does **not** say. `managed child exited` means
`dbus-daemon` was found and ran: a missing binary fails at spawn with ENOENT,
not with an exit status. So the image HAS `dbus-daemon`, and it dies during
startup.

`start_private_dbus` (`linux_substrate.rs:351`) invokes it as

```text
dbus-daemon --session ... --address=unix:path=<runtime>/dbus-session-bus
```

(The elided flags only disable forking, the pid file and syslog; see
`linux_substrate.rs:353` for the exact argv.) `--session` is the part that
reaches outside the private runtime directory: it
loads the system-wide session configuration (`/usr/share/dbus-1/session.conf`
and the `session.d` includes it pulls in), and `dbus-daemon` separately
requires a machine id (`/var/lib/dbus/machine-id` or `/etc/machine-id`).
Either being absent makes it exit 1 immediately, which fits the 40-65 ms
failure. Those are the two things to check on the image first.

Which of them it is cannot be settled from the run: the daemon's own log is
written under the private runtime directory on the guest, and an ephemeral
guest is gone by the time the job is read.

## This is not the tail-starvation issue

It looks like the contention family recorded in
`2026-10-09-agent-spawning-tests-starve-at-the-tail-of-a-full-run.md`, and it
is not. Three properties separate them:

- **It fails in 40-65 ms**, because the child exits immediately rather than a
  deadline being missed.
- **It is independent of run length.** The same test failed in a 223s shard run
  and in a 707s one. The starving tests fail only in long runs.
- **It is at ~28% of the suite** (position 4259-4266 of 15077), not in the last
  1%.

What correlates is the runner pool, not the load. In the same window, that
file's own family behaved differently on the same PRs: #651's linux shard
failed on `ah-rest-server executor::tests::pty_stream_backlog_and_live_updates_are_recorded`
at position 10490/15077 on a PERSISTENT runner (`gpu-server-002`). Two
different mechanisms, both presenting as "Rust tests failed".

## Why it blocks everything

The `Rust tests` gate is `needs: [test, commercial-platform-pg, sandbox-isolation]`
and requires each to be `success`. `dev` requires that gate and requires
branches to be up to date. The matrix comment on the `test` job says Linux
shards "take any Linux x64 runner (ephemeral GARM pools or ...)", so which pool
a shard lands on is luck -- and landing on GARM means the gate cannot pass, so
nothing in the repository merges until a shard happens to draw a persistent
runner.

## Expected

Either the ephemeral image can start a private `dbus-daemon`, or the shard does
not run tests that need one.

**Not decided.** The options are not equivalent:

1. **Provision `dbus-daemon` in the GARM image.** Correct fix: the test is
   asserting real behaviour and should keep asserting it.
2. **Restrict the Rust shards to persistent runners by label.** Cheap, but it
   gives up the isolation the ephemeral pool exists to provide, and the pool was
   recently grown (10 -> 14 Linux runners), suggesting capacity is wanted.
3. **Let the test skip when no session bus is available.** Rejected as written:
   `sandbox-isolation` documents the project's standard directly -- the suites
   "FAIL rather than skip when a capability is missing ... so a runner that lost
   a capability shows up red, never as a vacuous green". A skip here would hide
   exactly the condition this issue is about.

## Traced into the image build

The guest is the `vmh-linux-runner` Incus image from vm-harness
(`guest-recipes/linux-x64-runner/build-runner-image.sh`), a Debian
system-container built on the `debian/12/cloud` base. Two things in that recipe
bear on this:

1. **`dbus` is installed conditionally, not unconditionally.** The base apt step
   installs `git xz-utils ca-certificates fuse3`. `dbus` appears only inside the
   HR1 docker-runtime block (`apt-get install -y -qq iptables uidmap dbus
fuse-overlayfs`), which is gated on `VMH_RUNNER_DOCKER=1`. An image built
   without that flag would have no `dbus-daemon` at all -- though that is NOT
   what we are seeing, because the failure is an exit status rather than a spawn
   error, so the deployed image does carry it.

2. **`--session` needs a config file, and Debian 12 ships it separately.**
   `/usr/share/dbus-1/session.conf` comes from `dbus-session-bus-common`, not
   from the package carrying the daemon, so a guest can have `dbus-daemon` on
   PATH and no session configuration.

**Reproduced, not inferred.** Run by hand with no session config present,
`dbus-daemon` fails exactly the way these guests do:

```text
$ dbus-daemon --session --nofork --address=unix:path=/tmp/x
Failed to start message bus: Failed to open ".../session.conf": No such file or directory
exit 1
```

That matches every observation: the binary exists, it exits 1, and it does so
before any socket work.

**A machine id is NOT the cause**, although it is the folklore answer and an
earlier revision of this file said so. Falsified by experiment: on a host with
neither `/etc/machine-id` nor `/var/lib/dbus/machine-id`, `dbus-daemon` given a
config file starts and keeps running. So `dbus-uuidgen` is not the fix, and
baking a machine id into the image would be actively wrong -- every cloned
guest would claim one identity, and systemd mints a per-instance id at boot
anyway.

The fix is in the recipe, not in this repository: vm-harness
`guest-recipes/linux-x64-runner/build-runner-image.sh` now installs `dbus` in
the CI baseline instead of only inside the docker bake, and asserts
`session.conf` so a future slimming of that package list fails the build. Still
unconfirmed end to end -- that needs a built image and a guest, and an ephemeral
guest does not outlive the job that created it.

## Resolution: the daemon now gets the config that ships beside it

`503fcf384`, landed on `agents` in the merge `92b080140` (#635), makes
`start_private_dbus` pass `--config-file=<prefix>/share/dbus-1/session.conf`,
resolved from the canonical path of the `dbus-daemon` on PATH, and keep
`--session` only when no such file exists. The daemon the tests use is the
Nix-built one from the dev shell, which opens `/etc/dbus-1/session.conf` under
`--session`; Debian/Ubuntu guests do not have that file, so this removes the
dependency on the image's session config independently of the vm-harness recipe
change above. Verified locally with `/etc/dbus-1` hidden in a mount namespace
(fails without the change, passes with it). Close this once a Rust shard on an
ephemeral `garm-*` runner passes
`test_drop_reaps_owned_dbus_and_removes_runtime`.

## Reproduction

Push any branch, let the `x86_64-linux` Rust shard schedule, and read the
runner name in the job log. `garm-*` fails, `gpu-server-*` passes. The D-Bus
log path the error names is on the runner and does not survive an ephemeral
guest, so diagnosing further needs the image, not the run.
