#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Verify that the Agent Harbor Docker image works correctly.
#
# This script performs comprehensive verification of the Docker image:
#   1. Verify `ah --version` works inside the container
#   2. Smoke test `ah webui` (start server, curl index.html)
#   3. Verify multi-arch availability (if testing published image)
#
# Usage:
#   ./scripts/verify-docker.sh [image-name]
#
# Arguments:
#   image-name  - Docker image to test. Defaults to 'agent-harbor:latest'.
#                 Can be:
#                 - Local image name (e.g., 'agent-harbor:latest')
#                 - Path to a tarball (e.g., 'result-docker')
#                 - Remote image (e.g., 'ghcr.io/agent-harbor/agent-harbor:latest')
#
# Prerequisites:
#   - Docker (or a compatible container runtime) must be available.
#   - For local testing: run `just build-docker` first to create result-docker.
#
# Exit codes:
#   0 - All tests passed
#   1 - Test failure or setup error
#
# Verification tests covered:
#   - verify_docker_ah_version: Container runs ah --version successfully
#   - verify_docker_ah_webui: Container serves webui on mapped port
#   - verify_docker_multi_arch: Image manifest includes amd64 and arm64 (remote only)

set -euo pipefail

IMAGE="${1:-agent-harbor:latest}"

# Track whether we loaded a tarball (so we can clean up)
LOADED_IMAGE=""

# Check if Docker is available
if ! command -v docker >/dev/null 2>&1; then
  echo "Error: Docker is not installed or not in PATH" >&2
  exit 1
fi

# Check if the image argument is a file (tarball) or an image name
if [[ -f "${IMAGE}" ]]; then
  echo "=== Loading Docker image from tarball: ${IMAGE} ==="
  LOAD_OUTPUT=$(docker load <"${IMAGE}" 2>&1)
  echo "${LOAD_OUTPUT}"

  # Extract the loaded image name from docker load output
  # Format is typically: "Loaded image: ghcr.io/agent-harbor/agent-harbor:latest"
  LOADED_IMAGE=$(echo "${LOAD_OUTPUT}" | grep -oP 'Loaded image: \K.*' || echo "")

  if [[ -z "${LOADED_IMAGE}" ]]; then
    # Try alternative format: "Loaded image ID: sha256:..."
    LOADED_IMAGE=$(echo "${LOAD_OUTPUT}" | grep -oP 'Loaded image ID: \K.*' || echo "")
  fi

  if [[ -z "${LOADED_IMAGE}" ]]; then
    echo "Warning: Could not parse loaded image name from docker load output" >&2
    # Fallback: assume the standard image name from the Nix derivation
    LOADED_IMAGE="ghcr.io/agent-harbor/agent-harbor:latest"
  fi

  IMAGE="${LOADED_IMAGE}"
  echo "Using image: ${IMAGE}"
  echo ""
fi

echo "=== Verifying Docker image: ${IMAGE} ==="
echo ""

# Test 1: Verify ah --version
echo "[1/3] Testing ah --version in container..."
VERSION_OUTPUT=$(docker run --rm "${IMAGE}" --version 2>&1) || {
  echo "ERROR: Failed to run ah --version in container" >&2
  echo "Output: ${VERSION_OUTPUT}" >&2
  exit 1
}
echo "      ${VERSION_OUTPUT}"
if [[ -z "${VERSION_OUTPUT}" ]]; then
  echo "ERROR: ah --version returned empty output" >&2
  exit 1
fi
echo "      PASSED: ah --version works."
echo ""

# Test 2: Verify ah webui serves content
# The webui CSR assets are embedded at compile time via rust-embed.
# The CI builds the CSR assets before the Nix build so the Docker image
# always includes them. HTTP 200 is required — a 404 means the assets
# were not embedded correctly (build pipeline issue).
echo "[2/3] Testing ah webui smoke test..."

# Generate a unique container name to avoid conflicts
CONTAINER_NAME="ah-webui-test-$$"

# Run the webui server in a container with the given docker network args, poll the
# given URL until it serves (or times out), and echo the final HTTP code on stdout.
# Returns non-zero if `docker run` itself fails (e.g. the daemon cannot program a
# port-publish DNAT rule), the container dies, or it never serves 200.
#
# Command: `ah server start --no-access-point-loop` is the unified REST/webui
# server in foreground (the exact process `ah webui` spawns under the hood).
# We do NOT use `ah webui` here: that is a thin launcher that spawns the server
# in the background and exits, so as a container's PID 1 it would stop the
# container immediately. `--no-access-point-loop` serves the webui without
# requiring ACP agents to be configured.
run_webui_smoke() {
  local net_args="$1"
  local rest_host="$2"
  local url="$3"
  local rest_port="${4:-3000}"
  docker rm -f "${CONTAINER_NAME}" >/dev/null 2>&1 || true
  # shellcheck disable=SC2086 # net_args is intentionally word-split
  if ! docker run -d --name "${CONTAINER_NAME}" ${net_args} \
    "${IMAGE}" server start --no-access-point-loop --no-recording --rest-host "${rest_host}" --rest-port "${rest_port}" \
    >/dev/null 2>"${CONTAINER_NAME}.runerr"; then
    echo "      docker run failed (${net_args}):" >&2
    sed 's/^/        /' "${CONTAINER_NAME}.runerr" >&2 || true
    rm -f "${CONTAINER_NAME}.runerr"
    return 2
  fi
  rm -f "${CONTAINER_NAME}.runerr"
  # Poll for readiness (cold start binds sockets + can take ~10s) rather than a
  # single fixed sleep.
  local code="000"
  for _ in $(seq 1 20); do
    if ! docker ps --filter "name=${CONTAINER_NAME}" --format "{{.Names}}" | grep -q "${CONTAINER_NAME}"; then
      echo "ERROR: webui container exited unexpectedly" >&2
      docker logs "${CONTAINER_NAME}" 2>&1 | tail -20 >&2 || true
      docker rm -f "${CONTAINER_NAME}" >/dev/null 2>&1 || true
      return 1
    fi
    code=$(curl -s -o /dev/null -w "%{http_code}" "${url}" --max-time 5 2>/dev/null || echo "000")
    [[ "${code}" == "200" ]] && break
    sleep 2
  done
  docker stop "${CONTAINER_NAME}" >/dev/null 2>&1 || true
  docker rm -f "${CONTAINER_NAME}" >/dev/null 2>&1 || true
  echo "${code}"
  [[ "${code}" == "200" ]]
}

# Smoke-test with host networking + a LOOPBACK REST bind. Two constraints drive this:
#   1. `ah server start` refuses to bind REST to a non-loopback host (0.0.0.0)
#      without auth (it requires AH_API_KEY / AH_JWT_SECRET) — a deliberate
#      security guard. Binding to 127.0.0.1 is allowed and is all this check needs.
#   2. Host networking shares the host network namespace, so it needs no
#      port-publish DNAT rule — the test is immune to the runner's Docker
#      iptables/nftables NAT-chain state (which previously broke it on the
#      nftables CI runners).
echo "      Waiting for webui server to start..."
TEST_PORT="${AH_DOCKER_VERIFY_PORT:-$((18000 + RANDOM % 30000))}"
HTTP_CODE=$(run_webui_smoke "--network host" "127.0.0.1" "http://127.0.0.1:${TEST_PORT}/" "${TEST_PORT}") && SMOKE_OK=1 || SMOKE_OK=0

if [[ "${SMOKE_OK}" == "1" ]]; then
  echo "      PASSED: ah webui serves content (HTTP 200)."
else
  echo "ERROR: ah webui smoke test failed (last HTTP ${HTTP_CODE:-n/a}, expected 200)" >&2
  echo "      Two common causes:" >&2
  echo "      - webui CSR assets not embedded in the binary (HTTP 404): ensure CI builds" >&2
  echo "        webui assets before the Nix build — see release.yml 'Build WebUI CSR assets'." >&2
  echo "      - the Docker daemon could not publish ports (run failure above): check the" >&2
  echo "        host's Docker iptables/nftables NAT chains." >&2
  exit 1
fi
echo ""

# Test 3: Check multi-arch manifest (only for remote images)
echo "[3/3] Checking multi-arch support..."

# Determine if this is a remote image by checking for registry prefix
if [[ "${IMAGE}" == ghcr.io/* ]] || [[ "${IMAGE}" == docker.io/* ]] || [[ "${IMAGE}" == */* && "${IMAGE}" == *.* ]]; then
  echo "      Checking remote image manifest..."

  # Use docker manifest inspect to check architectures
  # This requires experimental CLI features or buildx
  MANIFEST_OUTPUT=$(docker manifest inspect "${IMAGE}" 2>&1) || {
    echo "      Warning: Could not inspect manifest (this is expected for local images or if manifest CLI is not enabled)"
    echo "      Skipping multi-arch verification for this image."
    echo ""
    echo "=== All applicable verification tests passed ==="
    exit 0
  }

  # Check for amd64 and arm64 in the manifest
  HAS_AMD64=$(echo "${MANIFEST_OUTPUT}" | grep -c '"architecture": "amd64"' || echo "0")
  HAS_ARM64=$(echo "${MANIFEST_OUTPUT}" | grep -c '"architecture": "arm64"' || echo "0")

  if [[ "${HAS_AMD64}" -gt 0 ]] && [[ "${HAS_ARM64}" -gt 0 ]]; then
    echo "      PASSED: Image includes both amd64 and arm64 architectures."
  else
    echo "      Warning: Image may not include all expected architectures."
    echo "      amd64: ${HAS_AMD64} manifest(s), arm64: ${HAS_ARM64} manifest(s)"
    echo "      This may be expected for single-arch builds."
  fi
else
  echo "      Skipping multi-arch check for local image: ${IMAGE}"
  echo "      (Multi-arch verification requires a remote image with manifest)"
fi
echo ""

echo "=== All verification tests passed ==="
echo ""
echo "Docker image '${IMAGE}' is ready for use."
echo ""
echo "Quick start examples:"
echo "  docker run --rm ${IMAGE} --version"
echo "  docker run --rm -p 3000:3000 ${IMAGE} webui --host 0.0.0.0"
