#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Build and run the TPWI local lane: the three third-party ingresses M30 D2
# declared, on the three `.test` origins D4's retarget produces, behind the
# workspace's shared development TLS edge.
#
#   just start-tpwi-local-lane                      # foreground, Ctrl-C to stop
#   scripts/tpwi-local-lane-serve.sh [extra args...]
#
# `scripts/tpwi-local-lane-smoke.sh` launches this same script rather than
# duplicating the launch, so there is one way to start the lane and the smoke
# check cannot pass against a differently-configured process. That is the shape
# `scripts/hosted-local-serve.sh` established for M29 A1's bring-up, and this
# file is deliberately its sibling rather than a second pattern.
#
# ---------------------------------------------------------------------------
# WHAT IS IN THIS REPOSITORY AND WHAT IS IN `infra`
# ---------------------------------------------------------------------------
#
# This script starts three PLAIN-HTTP listeners on loopback. It does not
# terminate TLS, hold a certificate, or own a hostname. The workspace's one
# development TLS edge does all three: `infra/repro.nim`'s `edge` activity
# declares a route member per hostname, `infra/lib/dev-certificates.nix` issues
# the `agent-harbor.test` leaf (apex AND `*.agent-harbor.test`), and
# `infra/tests/integration-real/dev-edge-routes-what-it-declares.sh` is what
# proves a request to `https://embed.agent-harbor.test:8443/…` reaches THIS
# repository's relay port rather than some other backend.
#
# Bring the edge up from the infra checkout:
#
#   (cd ../../infra && REPRO_ENVIRONMENT=development repro up --activity edge)
#
# Without it the three origins are unreachable by name and only the loopback
# ports answer — which is exactly what this script's smoke check measures, and
# all it claims.
#
# ---------------------------------------------------------------------------
# WHY THE RETARGET FEATURE IS NOT OPTIONAL HERE
# ---------------------------------------------------------------------------
#
# The three `serve_*` entry points classify the origin they are given against
# `PLATFORM_ORIGINS`, and a DEFAULT build of the platform compiles the
# PRODUCTION origin constants — so `bind_*` would accept `agent-harbor.com` and
# a developer's loopback would be serving it. D4's `dev-origin-retarget` cargo
# feature is what makes those constants `.test` names (M30 Decision 2 option A,
# ruled by Zahary Karadjov 2026-11-14). The lane binary refuses to serve
# without it, before opening any socket, and this script passes it so the
# refusal is never reached in normal use. The feature NAME is declared once, in
# `scripts/tpwi-local-lane-env.sh`, so the build command and the refusal cannot
# be about two different features.

set -euo pipefail

repo_root="$(git rev-parse --show-toplevel)"
cd "$repo_root"

# shellcheck source=scripts/tpwi-local-lane-env.sh
source scripts/tpwi-local-lane-env.sh

platform_manifest="$repo_root/platform/Cargo.toml"
if [ ! -f "$platform_manifest" ]; then
  echo "tpwi-local-lane-serve: platform/ is not checked out ($platform_manifest)." >&2
  echo "  The lane lives in platform/crates/ah-platform-dev-serve." >&2
  echo "  run: git submodule update --init platform" >&2
  exit 1
fi

# Build, then `exec` the BINARY -- deliberately not `cargo run`, for the reason
# `scripts/hosted-local-serve.sh` records: `cargo run` leaves `cargo` as the
# parent, and `cargo` is not a reliable signal relay, so a SIGTERM to it can
# leave the lane still holding three bind addresses. The smoke check starts this
# script in the background and stops it by the pid it was given; an orphan
# surviving one run would make the NEXT run's "the lane answers" check pass
# against the previous process, which is a vacuous pass that would also survive
# the lane failing to start at all. With `exec`, the pid the caller holds IS the
# lane.
#
# The target directory is read from `cargo metadata` rather than assumed to be
# `platform/target`: `scripts/nix-env.sh` may hand the build a shared
# `CARGO_TARGET_DIR`, and a hardcoded path would silently exec a stale binary
# from a previous layout -- or none at all.
echo "tpwi-local-lane-serve: building tpwi-local-lane (--features $AH_TPWI_LANE_FEATURE)"
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0
cargo build \
  --manifest-path "$platform_manifest" \
  -p ah-platform-dev-serve \
  --bin tpwi-local-lane \
  --features "ah-platform-dev-serve/$AH_TPWI_LANE_FEATURE"

target_dir="$(cargo metadata --manifest-path "$platform_manifest" --no-deps \
  --format-version 1 | jq -r '.target_directory')"
lane_bin="$target_dir/debug/tpwi-local-lane"
if [ ! -x "$lane_bin" ]; then
  echo "tpwi-local-lane-serve: $lane_bin is missing after a successful build;" >&2
  echo "  cargo metadata reported target_directory=$target_dir" >&2
  exit 1
fi

# Report the origins this BUILD would serve before binding anything. It is the
# binary's own answer, read from the constants it compiled, so a build that
# somehow lost the retarget says so here rather than after three listeners are
# up on the wrong names.
echo "tpwi-local-lane-serve: this build serves"
"$lane_bin" --print-origins | sed 's/^/  /'

echo "tpwi-local-lane-serve: canonical=127.0.0.1:$AH_TPWI_LANE_CANONICAL_PORT" \
  "relay=127.0.0.1:$AH_TPWI_LANE_RELAY_PORT" \
  "callback=127.0.0.1:$AH_TPWI_LANE_CALLBACK_PORT"
echo "tpwi-local-lane-serve: exec $lane_bin"

# The three addresses are passed as argv rather than read from the environment
# by the binary, so the process's own command line states the addresses a reader
# is about to probe -- and so the binary has no port default to drift from the
# one declaration.
exec "$lane_bin" \
  --canonical "127.0.0.1:$AH_TPWI_LANE_CANONICAL_PORT" \
  --relay "127.0.0.1:$AH_TPWI_LANE_RELAY_PORT" \
  --callback "127.0.0.1:$AH_TPWI_LANE_CALLBACK_PORT" \
  "$@"
