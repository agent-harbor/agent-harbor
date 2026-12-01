<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only

cspell:words bsdtar dpkg dnf procps pacman natively
-->

# Docker Base Images Test Design

## Scope

This design is the Docker-only prepared-base-artifact slice for the native
Linux package-upgrade matrix. It keeps base image maintenance separate from
package-upgrade execution:

- `prepare-linux-native-package-base-images.sh` builds maintained Agent Harbor
  Docker images for the Linux package proof guests.
- `validate-linux-native-package-base-images.sh` validates the built image
  labels and guest prerequisites without running package upgrades.
- `run-linux-native-package-prepared-matrix.sh` prepares and validates the base
  images, exports the generated image map, then invokes the existing native
  Linux package-upgrade matrix.

The package-upgrade tests continue to build real nFPM packages and install or
upgrade them with native package managers. The base images only remove repeated
guest provisioning from the upgrade run and give that provisioning its own
evidence and validation contract.

## Supported Images

The prepared-image recipe builds four Docker image families:

| Family | Source Image       | Package Manager | Matrix Variables                                                |
| ------ | ------------------ | --------------- | --------------------------------------------------------------- |
| DEB    | `ubuntu:24.04`     | `apt`/`dpkg`    | `AH_DEB_UPGRADE_DISTRO`, `AH_DEB_AI_TOOLS_UPGRADE_DISTRO`       |
| RPM    | `fedora:40`        | `dnf`/`rpm`     | `AH_RPM_UPGRADE_DISTRO`, `AH_RPM_AI_TOOLS_UPGRADE_DISTRO`       |
| APK    | `alpine:3.20`      | `apk`           | `AH_APK_UPGRADE_DISTRO`, `AH_APK_AI_TOOLS_UPGRADE_DISTRO`       |
| Pacman | `archlinux:latest` | `pacman`        | `AH_PACMAN_UPGRADE_DISTRO`, `AH_PACMAN_AI_TOOLS_UPGRADE_DISTRO` |

The recipe installs and validates the common guest prerequisites used by the
existing package proof drivers: `bash`, `jq`, process tools, certificates,
`fuse3`, and `tmux`. The Pacman image also validates `libarchive`/`bsdtar`
because the Arch proof inspects nFPM package install hooks before installing.

## Labels And Fingerprints

Each image is labeled with:

- image kind: DEB, RPM, APK, or Pacman guest family;
- source image name and source image ID;
- UTC generation time;
- recipe fingerprint;
- package/prerequisite set.

The recipe fingerprint is derived from the guest family, source image ID,
package list, and preparation script contents. The run-specific image tag also
includes the fingerprint and run id, so a matrix evidence bundle can prove which
prepared base artifacts it used even when the stable convenience tags are later
rebuilt.

Preparation evidence is written under:

```text
target/test-logs/native-linux-package-base-images/<run-id>/
```

The evidence contains Dockerfiles, build logs, inspect output, an `images.json`
file, and an `env.sh` file that maps all eight matrix image variables to the
image IDs (`sha256:` digests) of the prepared run-specific images. A tag names
an image only until something retags it; the ID names the bytes that step 2
validated, so the matrix runs exactly those images.

## Prepared Matrix Execution

The prepared matrix wrapper performs three steps:

1. Build the Docker base images and capture preparation evidence.
2. Validate the generated env file by inspecting labels and running prerequisite
   checks in the prepared containers.
3. Source the env file and run `run-linux-native-package-matrix.sh`.

The existing matrix runner records the effective image variables in its
`environment.json`. The prepared wrapper verifies that the nested matrix summary
has eight passing entries and that every effective image variable matches the
generated prepared-image env file.

The wrapper-level fixture seam is intentionally gated. The command override
environment variables for prepare, validate, and nested matrix producers are
honored only when the matching explicit self-test flag is set
(`AH_NATIVE_PACKAGE_PREPARED_MATRIX_SELF_TEST=1` or
`AH_NATIVE_PACKAGE_PREPARED_ROLLBACK_MATRIX_SELF_TEST=1`). Normal wrapper runs
ignore leaked override variables and select the real prepare, validate, and
matrix scripts. `--print-command-plan` is a side-effect-free introspection mode
used by the fixture-backed self-test to prove that selection without starting
Docker or package workloads.

## Out Of Scope

This is only the Linux/Docker prepared-image slice of M6. The following work
remains outstanding:

- Incus base images or snapshots.
- Prepared VM lease pools, exclusive queueing, restore-to-base-snapshot
  behavior, heartbeat, stale-lease handling, and quarantine.
- macOS and Windows package-upgrade VMs or disposable hosts.
- Mocked-LLM multi-session tests using real third-party ACP adapters.
- AppImage and portable tarball activation coverage.
- Rollback and successor-daemon fault injection.
- Full release gates that require every supported package family to pass in its
  production-grade container, VM, or disposable-host environment.
