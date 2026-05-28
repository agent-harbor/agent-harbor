<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only

cspell:words AppImage appdir prereqs
-->

# AppImage Linux Rollback Upgrade Test Design

## Scope

This proof is the Linux-verifiable AppImage rollback fault-injection slice for
installed-version activation. It exercises the production AppImage activation
contract with a real AppImage artifact, side-by-side external immutable roots
for versions N and N+1, and the stable AppImage launcher installed as `ah`.

Each AppImage root contains a `bin/ah` wrapper that executes the immutable
AppImage artifact mounted read-only in the guest. The stable launcher resolves
the activation-store current pointer and exports the same activation metadata
used by production daemon and runner invocations:

- `AH_ACTIVATION_STORE`
- `AH_RUNTIME_ROOT`
- `AH_RUNTIME_ROOT_CHANNEL=appimage`
- `AH_RUNTIME_VERSION`
- `AH_DAEMON_PAYLOAD_VERSION`
- `AH_RUNNER_VERSION`

The proof does not overwrite a live AppImage file, mutate an extracted
AppImage root in place, or rely on host Nix store paths inside the guest. The
host may reuse an existing AppImage through `AH_APPIMAGE_PATH` for diagnosis,
but the default path builds a real AppImage with the repo-pinned Nix bundler.

## Host Harness

`tests/appimage-linux-upgrade/run-appimage-rollback-upgrade-test.sh` runs on
the developer host. By default it builds the AppImage with:

```bash
nix bundle --bundler .#toAppImageNS .#agent-harbor
```

The harness assembles two distinct external immutable roots under:

```text
target/test-logs/appimage-linux-rollback-upgrade/<run-id>/appimage-roots/
```

Each root exposes `bin/ah`, a `VERSION` marker, and an `AppImage` symlink to
the same read-only `/appimage/agent-harbor.AppImage` guest mount. The host then
runs a privileged Ubuntu Docker guest with the AppImage artifact, the two
roots, the stable launcher, and the guest driver mounted into the container.
Host output remains compact: on failure it prints the evidence directory and
log file paths rather than inline logs.

## Guest Driver

The guest installs FUSE/AppImage prerequisites and the stable AppImage launcher
as `ah`, then runs this sequence:

1. Bootstrap N by invoking the N root's `bin/ah` directly with
   `ah daemon activate-installed-version --storage-mode external-immutable
--runtime-channel appimage`.
2. Start the daemon through stable `ah` and verify the PID file records the N
   AppImage root version.
3. Start a long-running real `ah agent record` runner through stable `ah`,
   verify its runner manifest, process environment, and live reference are
   rooted at N.
4. Attempt N+1 activation through stable `ah` with
   `AH_DAEMON_UPGRADE_FAULT=before-adoption`.
5. Require that activation command to fail before successor takeover and
   verify current metadata, daemon PID/version, and the old runner all remain
   on N.
6. Start a post-failure runner through stable `ah` and verify it still roots
   at N.
7. Retry N+1 activation without the fault and verify current metadata advances
   to N+1 and the daemon handoff occurs.
8. Verify the old and post-failure N runners survive the successful retry and
   remain rooted at N.
9. Start a new runner after repair and verify it roots at N+1.
10. Verify cleanup refuses the old external immutable N root while old N
    runners are live.
11. Stop the old N runners, verify cleanup reports the external immutable root
    as not managed by the activation store, and verify the user-owned N and
    N+1 roots remain present.

Only the LLM server would be mocked for adapter-level tests. This proof does
not use an LLM server because it records deterministic shell commands through
the real daemon and real `ah agent record` path.

## Evidence Layout

Every run writes a unique directory:

```text
target/test-logs/appimage-linux-rollback-upgrade/<run-id>/
```

The evidence includes:

- AppImage build or override metadata
- host-side and guest-side AppImage root layout captures
- launcher contract logs
- Docker stdout/stderr
- activation command stdout/stderr/status for bootstrap, faulted activation,
  and repair activation
- current metadata snapshots after bootstrap, after the failed activation, and
  after repair
- daemon PID snapshots and process environment captures
- runner manifests, `.ahr` files, process environment captures, and
  `/proc/<pid>/exe` captures
- live-reference snapshots
- cleanup refusal and not-managed cleanup logs
- final `assertions.json` with machine-readable rollback facts

## Non-Goals

This proof is intentionally limited to AppImage external immutable activation
inside a Docker Linux guest. It does not claim Electron AppImage auto-update,
desktop integration behavior, direct overwrite of a live AppImage, mutation of
an extracted AppImage root, Incus or VM restore behavior, macOS, Windows,
package-manager rollback, real third-party adapter sessions, or full
release-gate coverage. Post-takeover publication failure injection is covered
by `AppImage-Linux-Post-Takeover-Rollback-Test-Design.md` and the separate
`test-appimage-linux-post-takeover-rollback-upgrade` target.
