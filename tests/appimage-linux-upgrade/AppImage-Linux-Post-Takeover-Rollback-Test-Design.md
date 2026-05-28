# AppImage Linux Post-Takeover Rollback Test Design

## Purpose

This proof covers the AppImage external-immutable activation path when N+1
successfully takes over the daemon socket and activation then fails before the
`current` metadata is published. The required behavior is rollback to generation
N by starting a new N daemon process, keeping live N runners alive, and leaving
user-owned AppImage roots untouched by cleanup.

The test is intentionally Docker-backed and AppImage-backed. It uses the real
daemon, stable AppImage launcher, public `ah daemon activate-installed-version`
command, AppImage wrapper roots, activation store, live references, runner
manifests, and cleanup command. The LLM server is not part of this proof; runner
sessions are direct `ah agent record -- /bin/bash -lc ...` shell sessions.

## Host Setup

`run-appimage-post-takeover-rollback-upgrade-test.sh` writes evidence under:

`target/test-logs/appimage-linux-post-takeover-rollback-upgrade/<run-id>/`

By default the host builds a real AppImage with the repo-pinned Nix bundler:

`nix bundle --bundler .#toAppImageNS .#agent-harbor`

For evidence-gate reuse, `AH_APPIMAGE_PATH` may point at an existing executable
AppImage. The host then assembles two read-only AppImage roots, N and N+1. Each
root contains a `bin/ah` wrapper that executes the shared AppImage artifact.

## Guest Flow

The guest performs these steps inside a privileged Ubuntu container:

1. Install runtime prerequisites for AppImage execution and JSON/process checks.
2. Install `packaging/appimage/ah-launcher` as the stable `ah` on `PATH`.
3. Activate N directly from its root and verify `current.json` names N.
4. Start a real daemon from N and a long-running `ah agent record` runner from N.
5. Activate N+1 through the stable launcher with
   `AH_DAEMON_ACTIVATION_FAULT=after-successor-before-publication`.
6. Verify activation fails after successor takeover and logs both successor
   takeover and daemon rollback success.
7. Verify `current.json` still names N.
8. Verify the old runner survived and remains rooted at N.
9. Verify the daemon is restored to N from a new live process, not the original
   pre-fault PID.
10. Start a post-failure runner and verify it roots at N.
11. Repair by activating N+1 without the fault and verify daemon handoff to N+1.
12. Verify old and post-failure runners remain pinned to N, while a new runner
    uses N+1.
13. Verify cleanup refuses N while old runners are live.
14. Stop old N runners and verify external-immutable cleanup reports the root as
    not managed without deleting either user-owned AppImage root.

## Required Evidence

The evidence directory contains host logs, AppImage build or override metadata,
root assembly trees, Docker guest logs, launcher contract evidence, activation
stdout/stderr/status files, current metadata snapshots, daemon PID snapshots,
runner manifests, AHR files, live-reference snapshots, process environment
captures, cleanup logs, and `assertions.json`.

`assertions.json` must include explicit booleans for:

- fault string `after-successor-before-publication`
- fault after successor takeover
- daemon rollback success log
- restored daemon has a new PID on N
- current metadata stayed on N
- old runner survived the fault
- post-failure runner rooted at N
- repair to N+1
- cleanup refusal while old runners are live
- external-immutable not-managed cleanup without deleting user-owned roots

## Non-Goals

This proof does not claim AppImage auto-update, non-Docker portable platform
coverage, native package-manager behavior, Incus or VM restore behavior, macOS,
Windows, real third-party adapter sessions, or full release-gate coverage.
