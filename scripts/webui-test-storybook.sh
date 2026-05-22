#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail
STORYBOOK_PORT=6099
STORYBOOK_URL="http://localhost:${STORYBOOK_PORT}"
STORYBOOK_PID=""
cleanup() {
  if [ -n "${STORYBOOK_PID}" ] && kill -0 "${STORYBOOK_PID}" 2>/dev/null; then
    echo "Stopping Storybook server (PID ${STORYBOOK_PID})..."
    kill "${STORYBOOK_PID}" 2>/dev/null || true
    wait "${STORYBOOK_PID}" 2>/dev/null || true
  fi
}
trap cleanup EXIT INT TERM
# Check if Storybook is already running on the target port
if curl -s --max-time 2 "${STORYBOOK_URL}" >/dev/null 2>&1; then
  echo "Storybook already running at ${STORYBOOK_URL}"
else
  echo "Starting Storybook on port ${STORYBOOK_PORT}..."
  yarn workspace ah-webui-ssr-sidecar run storybook --ci --port "${STORYBOOK_PORT}" &
  STORYBOOK_PID=$!
  # Wait for Storybook to be ready (up to 120 seconds)
  echo "Waiting for Storybook to be ready..."
  for i in $(seq 1 120); do
    if curl -s --max-time 2 "${STORYBOOK_URL}" >/dev/null 2>&1; then
      echo "Storybook is ready after ${i}s"
      break
    fi
    if ! kill -0 "${STORYBOOK_PID}" 2>/dev/null; then
      echo "ERROR: Storybook process exited unexpectedly"
      exit 1
    fi
    sleep 1
  done
  if ! curl -s --max-time 2 "${STORYBOOK_URL}" >/dev/null 2>&1; then
    echo "ERROR: Storybook failed to start within 120 seconds"
    exit 1
  fi
fi
echo "Running Storybook test-runner..."
yarn workspace ah-webui-ssr-sidecar run test-storybook \
  --url "${STORYBOOK_URL}" \
  --testTimeout 30000 \
  "$@"
