#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Helper for the SC15 Family B `k3s-worker` role: bring up the k3s
# agent against K3S_URL + K3S_TOKEN (injected by the harness via
# `incus exec ... -- env K3S_URL=... K3S_TOKEN=... install-k3s-agent.sh`).

set -euo pipefail

: "${K3S_URL:?must set K3S_URL=https://<control-plane>:6443}"
: "${K3S_TOKEN:?must set K3S_TOKEN=<server-token>}"

curl -fsSL https://get.k3s.io |
  K3S_URL="$K3S_URL" K3S_TOKEN="$K3S_TOKEN" sh -
