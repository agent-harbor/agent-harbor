<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only

cspell:words AppImage Homebrew NixOS nixpkgs
-->

# Package Activation Release Gate Test Design

## Scope

This gate is the top-level package activation release policy layer. It does not
produce activation evidence and does not replace the package-family test
harnesses. It consumes machine-readable evidence summaries from those
producers and fails closed unless every standard non-Docker release package
family/channel has fresh passing activation, upgrade, rollback,
post-takeover publication-failure rollback, and cleanup coverage backed by a
container, VM, or disposable host, while Docker has fresh passing
rolling-replacement boundary coverage.

The checker exists so release orchestration can reject incomplete evidence
bundles before any operator-facing claim is made. Local self-tests are
fixture-backed policy tests only. They prove the checker rejects bad summaries
and accepts complete synthetic summaries, but they do not satisfy the full
production release gate and must not be cited as real macOS, Windows, VM, or
package-manager evidence.

## Required Release Families

Release mode requires evidence for every canonical package family/channel:

- Nix Home Manager (`nix-home-manager` / `home-manager`)
- NixOS system package (`nixos-system-package` / `nixos`)
- `agent-harbor/nixpkgs` fork (`agent-harbor-nixpkgs-fork` /
  `nixpkgs-fork`)
- Debian native Linux (`debian-native-linux` / `deb`)
- RPM native Linux (`rpm-native-linux` / `rpm`)
- APK native Linux (`apk-native-linux` / `apk`)
- Pacman native Linux (`pacman-native-linux` / `pacman`)
- Linux portable tarball (`linux-portable-tarball` /
  `portable`)
- Homebrew (`homebrew` / `homebrew`)
- macOS app bundle, DMG, or cask (`macos-app-bundle-dmg-cask` /
  `macos-dmg-cask`)
- Windows NSIS (`windows-nsis` / `windows-nsis`)
- Windows MSI (`windows-msi` / `windows-msi`)
- Docker rolling replacement (`docker-rolling-replacement` / `docker-image`)

The Linux portable family was `linux-portable-tarball-appimage` /
`portable-appimage` (producer `linux-portable-appimage-gate`) until
2026-11-18, when the hot-upgrade Linux AppImage activation channel was retired
(BPP-M2n). It is now `linux-portable-tarball` / `portable` (producer
`linux-portable-gate`); an ID that named AppImage would claim coverage that no
longer exists. Evidence bundles under `target/test-logs/` are local and are
regenerated with the new IDs.

The Docker image family is explicitly outside the in-place hot-upgrade
guarantee. Its evidence must prove the documented rolling-replacement boundary:
new container health, old container drain/removal policy, cleanup behavior, and
that no side-by-side daemon handoff or in-place hot upgrade is being claimed.

## Evidence Summary Contract

Each producer supplies a JSON summary using schema
`agent-harbor.package-activation-evidence.v1`. The release gate accepts
summaries directly with `--evidence-summary FILE` or scans directories supplied
with `--evidence-dir DIR` for `package-activation-evidence.json` files.

For non-Docker families, each summary must include:

- exact `family` and `channel` identity for one required release family;
- the expected package-family `producer`;
- `status: "passed"`;
- `mode: "release"` and `release_coverage: true`;
- fresh `generated_at` timestamp within the configured max age;
- `environment.kind` of `container`, `vm`, or `disposable-host`;
- `coverage.activation`, `coverage.upgrade`, `coverage.rollback`,
  `coverage.post_takeover_rollback`, and `coverage.cleanup` all set to
  `passed`. The `post_takeover_rollback` key is the stable summary key for
  post-takeover publication-failure rollback coverage.

Docker summaries use the same identity, producer, freshness, release, and
backing-environment checks, then validate
`boundary.type: "rolling-replacement"`, `boundary.status: "passed"`,
`boundary.in_place_hot_upgrade: false`, `boundary.documented_boundary: true`,
`boundary.new_container_healthy: true`, `boundary.old_container_drained: true`,
and `coverage.cleanup: "passed"`. Docker rolling-replacement evidence remains
boundary-only and is not required to provide in-place package rollback or
post-takeover package rollback coverage.

## Fail-Closed Rules

Release mode fails for:

- missing package family/channel evidence;
- malformed JSON or missing required fields;
- failing or unavailable evidence status;
- non-release or developer-mode evidence;
- local-simulator-only evidence;
- stale evidence;
- missing or failing standard coverage for activation, upgrade, rollback,
  post-takeover publication-failure rollback, or cleanup;
- summaries whose family/channel identity does not match a required family;
- summaries from the wrong producer;
- duplicate evidence for the same required family/channel;
- Docker evidence that claims in-place hot upgrade rather than the documented
  rolling-replacement boundary.

The checker does not skip macOS, Windows, VM, or disposable-host families when
the current Linux machine cannot run those producers. Release orchestration
must provide their evidence summaries from suitable infrastructure.

## Evidence Written By The Gate

Every invocation writes a unique evidence directory:

```text
target/test-logs/package-activation-release-gate/<run-id>/
```

The directory contains:

- `host.log` with compact orchestration details;
- `gate-summary.json` with schema
  `agent-harbor.package-activation-release-gate.v1`, per-family results,
  accepted input paths, validation failures, and `release_coverage`;
- self-test case logs and fixture summaries when `--self-test` is used.

Failure output prints the evidence path and file sizes. It does not dump full
logs inline. Success output is limited to the pass line, evidence path, and
summary path.

## Self-Test Fixture Coverage

`run-package-activation-release-gate.sh --self-test` creates fixture evidence
under the same evidence directory and invokes the real checker against those
fixtures. It proves:

- complete fresh package-family evidence passes;
- a missing package family fails;
- a Linux-only evidence bundle is insufficient for full release coverage;
- malformed, failing, stale, and non-release evidence fails;
- wrong family or producer evidence cannot satisfy another family;
- missing or failing rollback coverage fails for standard non-Docker families;
- missing or failing post-takeover publication-failure rollback coverage fails
  for standard non-Docker families;
- Docker is accepted only with rolling-replacement boundary proof and rejects
  in-place hot-upgrade claims. Docker summaries do not need the standard
  in-place package rollback coverage keys.

These self-tests are Linux-verifiable and fast because they use fixtures. They
are policy tests for the release-gate checker, not production evidence that any
real package family currently has complete activation coverage.

## Non-Goals

This slice does not implement or claim:

- real missing macOS package activation evidence;
- real missing Windows package activation evidence;
- VM package workload execution for every family;
- disposable-host restore automation;
- green status for `verify_all_package_activation_gates_green`;
- full repository validation with `just test-rust`, `just lint-rust`, or
  `prek run`.
