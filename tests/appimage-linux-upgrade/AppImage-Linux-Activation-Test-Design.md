# AppImage Linux Activation Test Design

## Scope

This test proves the Linux AppImage activation model for uninterrupted
upgrades. AppImage files are immutable external artifacts: the supported
hot-upgrade path is a side-by-side versioned AppImage root with a stable
launcher and activation-store current pointer. Each root exposes `bin/ah`,
which invokes the real AppImage artifact while preserving the activation
environment.

The launcher resolves the activation-store current pointer and exports:

- `AH_ACTIVATION_STORE`
- `AH_RUNTIME_ROOT`
- `AH_RUNTIME_ROOT_CHANNEL=appimage`, unless already set
- `AH_RUNTIME_VERSION`
- `AH_DAEMON_PAYLOAD_VERSION`
- `AH_RUNNER_VERSION`

Direct overwrite of a live AppImage path, or mutation of an extracted AppImage
root in place, is outside the uninterrupted-upgrade guarantee. The proof does
not depend on host Nix store paths inside the guest; Docker receives the built
AppImage as an immutable mounted artifact.

## Host Harness

`tests/appimage-linux-upgrade/run-appimage-upgrade-test.sh` runs on the
developer host. By default it builds a real AppImage with the repo-pinned Nix
bundler:

```bash
nix bundle --bundler .#toAppImageNS .#agent-harbor
```

For local diagnosis only, `AH_APPIMAGE_PATH` may point at an existing AppImage.
The default path remains the real build. The harness assembles two distinct
external immutable roots, N and N+1, under the evidence directory. To avoid
duplicating the multi-gigabyte artifact, each root contains a symlink to the
same read-only AppImage mount and a small `bin/ah` wrapper. The evidence records
that layout.

Host-side build logs, root layout, Docker logs, and assertions are stored under
`target/test-logs/appimage-linux-upgrade/<run-id>/`.

## Guest Driver

The guest runs in an Ubuntu Docker container with `--privileged`, FUSE
libraries, and normal process-inspection tools. It:

1. Installs the stable AppImage launcher as `ah` in a stable PATH directory.
2. Verifies the stable launcher fails clearly before any current pointer exists.
3. Bootstraps N by invoking the N root's `bin/ah` directly with
   `ah daemon activate-installed-version --storage-mode external-immutable
--runtime-channel appimage`.
4. Starts a real daemon and a long-running real `ah agent record` runner through
   the stable launcher.
5. Activates N+1 through the same generic activation command.
6. Verifies daemon handoff and current metadata.
7. Verifies the old N runner stays live and has a runner live reference rooted
   at N.
8. Starts a new runner and verifies it uses N+1.
9. Verifies external immutable cleanup refuses while the old N runner is live.
10. Lets the old runner exit, then verifies cleanup reports `not-managed` and
    does not delete either user-owned AppImage root.

AppImage process images may appear under AppImage mount or extraction internals
in `/proc/<pid>/exe`. The proof therefore records `/proc/<pid>/exe` as
evidence, but asserts root identity through runner manifests, live references,
daemon PID version metadata, and `AH_RUNTIME_ROOT`/`AH_RUNTIME_ROOT_CHANNEL`
from process environments.

## Evidence

The test keeps console output compact and stores full logs as files. Evidence
includes:

- AppImage build or override metadata
- side-by-side AppImage root layout and symlink targets
- Docker stdout/stderr
- activation-store `current.json` and current symlink snapshots
- daemon PID files before and after activation
- runner manifests and `.ahr` outputs
- `/proc/<pid>/exe` captures for daemon and runners
- process environment captures proving `AH_RUNTIME_ROOT`
- live-reference snapshots
- cleanup refusal and not-managed cleanup logs
- final `assertions.json`

## Non-Goals

- Electron AppImage auto-update or desktop integration behavior.
- Direct overwrite of a live AppImage file or extracted AppImage root.
- AppImage rollback fault injection.
- Incus, VM, macOS, or Windows package-upgrade execution.
- Real third-party adapter sessions through package-manager flows.
- Broader package-manager/container/VM rollback coverage.
- Full M6/M7 release gates.
