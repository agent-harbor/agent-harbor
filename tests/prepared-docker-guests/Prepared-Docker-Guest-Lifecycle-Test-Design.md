<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only

cspell:words dpkg dnf pacman procps bsdtar
-->

# Prepared Docker Guest Lifecycle Test Design

## Scope

This is the Docker-only prepared guest lifecycle proof for the M6 prepared
environment work. It connects two already implemented pieces:

- the prepared Docker base-image recipe in
  `tests/native-linux-package-upgrade/prepare-linux-native-package-base-images.sh`;
- the process-safe lease helper in
  `tests/prepared-guest-leases/with-prepared-guest-lease.sh`.

The proof does not run the full package-upgrade matrix. It proves that a
prepared Docker guest run can lease a maintained base artifact, start a fresh
disposable container from it, validate the guest prerequisites, destroy the
container, and release the lease only after cleanup.

## Base Artifact Contract

The test prepares and validates the Docker base images before creating its
pool. It consumes the generated `images.json` and `env.sh` evidence rather than
guessing image names. Each image record supplies:

- package family: `deb`, `rpm`, `apk`, or `pacman`;
- run-specific Docker image tag;
- prepared image ID (the content-addressed `sha256:` ID Docker reports for the
  built image);
- recipe fingerprint;
- source image and source image ID;
- Docker inspect evidence and prerequisite package list.

The pool records use the run-specific image tag as the Docker runtime resource
and include a base artifact id derived from the tag and recipe fingerprint. The
labels carry the selector fields used by the lease helper plus Docker-specific
metadata needed by the lifecycle worker, including the prepared image ID.

The tag is how the image is found; the image ID is what is run. The worker
creates its container from the prepared image ID, not from the tag, so a tag
moved to another image between preparation and launch cannot change what the
worker runs.

## Lease Pool

The generated pool has one prepared guest record per package family:

```json
{
  "guests": [
    {
      "guest_id": "docker-deb-20260527T120000Z-1234",
      "base_artifact_id": "docker-image:agent-harbor/native-linux-package-base:deb-...",
      "resource_id": "agent-harbor/native-linux-package-base:deb-...",
      "labels": {
        "backend": "docker",
        "os": "linux",
        "package": "deb",
        "image_tag": "agent-harbor/native-linux-package-base:deb-...",
        "fingerprint": "..."
      }
    }
  ]
}
```

`with-prepared-guest-lease.sh` is invoked with exact label requirements for
`backend=docker` and the package family. The wrapped worker receives the
selected guest through the helper's environment variables.

## Lifecycle Worker

For each leased package family, the worker:

1. Parses the selected labels and verifies the lease points at the expected
   run-specific image tag and fingerprint.
2. Creates and starts a uniquely named Docker container from the leased image.
3. Captures host-side Docker inspect evidence after creation and after start.
4. Runs common guest prerequisite checks: `bash`, `coreutils`, `procps`, `tmux`,
   and the family package manager.
5. Runs package-family health checks:
   - DEB: `dpkg-query` for the prepared packages.
   - RPM: `rpm -q` for the prepared packages.
   - APK: `apk info -e` for the prepared packages.
   - Pacman: `pacman -Q` plus `bsdtar`/`libarchive` validation.
6. Destroys the disposable container on success or failure.
7. Writes host-side evidence that the container no longer exists before the
   wrapped command exits and the lease helper archives the lease.

The worker exits non-zero when the container still exists after step 6, as
well as when a check fails, so the lease helper archives a failed cleanup as
`failed`, never as `released`. The leased guest is an immutable image and every
container is disposable and uniquely named, so a failed cleanup leaves a stray
container but no dirty guest; the lease therefore does not use
`--quarantine-on-failure` (see the lease design's "Release and Quarantine").

## Assertions And Evidence

Evidence is written under:

```text
target/test-logs/prepared-docker-guest-lifecycle/<run-id>/
```

The directory contains the prepared-image env file, generated pool, lease
state, per-family Docker inspect output, package-manager logs, cleanup logs,
and `assertions.json`.

The final assertions verify:

- each package family acquired and released a Docker prepared guest lease;
- each container was created from the prepared image ID recorded at
  preparation (`docker container inspect` `.Image` equals it);
- the image labels contain the expected package family and fingerprint;
- package-manager and common prerequisite checks passed;
- each disposable container was removed before lease release completed;
- each lease was archived and no active lease remains.

## Non-Goals And Outstanding Work

This Docker lifecycle proof is not the full M6 host harness. The following
remain outstanding:

- Incus clone, restore, or snapshot validation recipes.
- VM base-snapshot restore recipes.
- macOS or Windows disposable host lifecycle proofs.
- Integration with the package-manager upgrade matrix driver.
- Real third-party adapter sessions against a mocked LLM server.
- AppImage activation coverage.
- Rollback or successor-daemon fault injection.
- Full release gates across every package family and platform.
