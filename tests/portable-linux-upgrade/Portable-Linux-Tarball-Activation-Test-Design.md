# Portable Linux Tarball Activation Test Design

## Scope

This test proves the Linux portable tarball activation model for uninterrupted
upgrades. Portable tarballs are user-managed payloads: the user extracts each
version into a side-by-side immutable directory, keeps a tiny stable launcher in
PATH, and runs the generic activation command with
`--storage-mode external-immutable`.

The launcher resolves the activation-store current pointer and exports:

- `AH_ACTIVATION_STORE`
- `AH_RUNTIME_ROOT`
- `AH_RUNTIME_ROOT_CHANNEL=portable-linux`, unless already set
- `AH_RUNTIME_VERSION`
- `AH_DAEMON_PAYLOAD_VERSION`
- `AH_RUNNER_VERSION`

Those variables are required because `ah agent record` only records runner live
references when both `AH_ACTIVATION_STORE` and `AH_RUNTIME_ROOT` are present.
Putting a versioned tarball `bin` directory directly on PATH is therefore not a
valid uninterrupted-upgrade proof.

## Host Harness

`tests/portable-linux-upgrade/run-portable-tarball-upgrade-test.sh` runs on the
developer host. It may use Nix to build real Linux portable outputs:

- `ah-portable`
- `ah-fs-snapshots-daemon-portable`
- `agentharborfs-fuse-portable`
- `llm-api-proxy-portable`

The harness assembles two tarballs, N and N+1, from those outputs and records
host-side build, tarball, Docker, and assertion evidence under
`target/test-logs/portable-linux-tarball-upgrade/<run-id>/`.

## Guest Driver

The guest runs in an Ubuntu Docker container with no Nix installation. It:

1. Installs only normal distro prerequisites such as `jq`, `tar`, and process
   inspection tools.
2. Extracts N and N+1 tarballs into side-by-side user-owned directories.
3. Installs the stable portable launcher as `ah` in a stable PATH directory.
4. Activates N with:
   `ah daemon activate-installed-version --storage-mode external-immutable`.
5. Starts a real daemon and a long-running real `ah agent record` runner through
   the stable launcher.
6. Activates N+1 through the same generic activation command.
7. Verifies current metadata, daemon handoff, and `/proc/<pid>/exe` paths.
8. Verifies the old runner stays live on N and has a runner live reference.
9. Starts a new runner and verifies it uses N+1.
10. Verifies external immutable cleanup refuses while the old runner is live.
11. Lets the old runner exit, then verifies cleanup reports `not-managed` and
    does not delete the user-owned tarball directory.

## Evidence

The test keeps compact success output and stores full logs as files. Evidence
includes:

- host build logs and tarball file list
- Docker stdout/stderr
- extracted payload tree snapshots
- activation-store `current.json` and current symlink snapshots
- daemon PID files before and after activation
- runner manifests and `.ahr` outputs
- `/proc/<pid>/exe` captures for daemon and runners
- live-reference snapshots
- cleanup refusal and not-managed cleanup logs
- final `assertions.json`

## Non-Goals and Outstanding Work

- AppImage activation and AppImage runtime semantics. The hot-upgrade Linux
  AppImage activation channel was retired on 2026-11-18 (BPP-M2n), so this is
  no longer outstanding work.
- Real third-party adapter sessions against a mocked LLM endpoint.
- Incus, VM, macOS, and Windows package-upgrade drivers.
- Rollback fault injection for portable tarballs.
- Full release gates that combine every package family and prepared guest pool.
