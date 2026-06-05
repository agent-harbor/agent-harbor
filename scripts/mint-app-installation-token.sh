#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Mint a short-lived GitHub App installation access token from a PEM.
#
# Only used by the operator-side escape hatch (the
# `just mint-app-installation-token` / `just publish-base-image`
# Justfile targets). CI workflows use
# `actions/create-github-app-token@v2` instead, which is the canonical
# GitHub-Actions-side primitive for the same flow.
#
# Flow: PEM -> RS256-signed JWT -> exchange via
# /app/installations/<id>/access_tokens -> installation token (1-hour
# lifetime, scoped to the App's installed permissions).
#
# Defaults match the agent-harbor-ci-token-provider App
# (app-id 3938438, installation-id 137406826 in the agent-harbor org).
# Pass --app-id / --installation-id to override for other Apps.
#
# Output: bare token to stdout (suitable for piping into tart login,
# docker login, oras, etc.). Errors and progress to stderr.
#
# Usage:
#   mint-app-installation-token.sh <pem-file> [--app-id N] [--installation-id N]
#
# Example:
#   TOKEN=$(scripts/mint-app-installation-token.sh /tmp/ah-app-key.pem)
#   echo "$TOKEN" | tart login ghcr.io --username x-access-token --password-stdin

set -euo pipefail

# Defaults pinned to the agent-harbor-ci-token-provider App. These IDs
# are PUBLIC (visible in the App settings UI) — they're not secrets.
app_id="3938438"
installation_id="137406826"
pem_file=""

while [[ $# -gt 0 ]]; do
  case "$1" in
    --app-id)
      app_id="$2"
      shift 2
      ;;
    --installation-id)
      installation_id="$2"
      shift 2
      ;;
    -h|--help)
      sed -n '4,28p' "$0" >&2
      exit 0
      ;;
    *)
      if [[ -z "$pem_file" ]]; then
        pem_file="$1"
        shift
      else
        echo "error: unexpected argument '$1'" >&2
        exit 2
      fi
      ;;
  esac
done

if [[ -z "$pem_file" ]]; then
  echo "error: PEM file argument is required" >&2
  echo "usage: $(basename "$0") <pem-file> [--app-id N] [--installation-id N]" >&2
  exit 2
fi
if [[ ! -f "$pem_file" ]]; then
  echo "error: PEM file '$pem_file' not readable" >&2
  exit 1
fi

for tool in openssl curl jq; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "error: $tool not on PATH" >&2
    exit 1
  fi
done

base64url() { openssl base64 -e -A | tr '+/' '-_' | tr -d '='; }

# Step 1: RS256-signed JWT (10-min validity).
now="$(date +%s)"
iat=$(( now - 60 ))   # backdate to absorb clock skew
exp=$(( now + 600 ))  # 10 min (GitHub's max)
header="$(printf '{"alg":"RS256","typ":"JWT"}' | base64url)"
payload="$(printf '{"iat":%d,"exp":%d,"iss":"%s"}' "$iat" "$exp" "$app_id" | base64url)"
signing_input="${header}.${payload}"
signature="$(printf '%s' "$signing_input" | openssl dgst -sha256 -sign "$pem_file" | base64url)"
jwt="${signing_input}.${signature}"

# Step 2: Exchange JWT for installation access token.
response="$(curl -sS -f -X POST \
  "https://api.github.com/app/installations/${installation_id}/access_tokens" \
  -H "Authorization: Bearer ${jwt}" \
  -H "Accept: application/vnd.github+json" \
  -H "X-GitHub-Api-Version: 2022-11-28")"

token="$(printf '%s' "$response" | jq -r '.token')"
if [[ -z "$token" || "$token" == "null" ]]; then
  echo "error: GitHub returned no token" >&2
  echo "response: $response" >&2
  exit 1
fi

printf '%s' "$token"
