#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

# Example exec identity script using step-ca + step CLI.
#
# Outputs PEM blocks in the required order:
# 1) Leaf certificate chain
# 2) Private key
# 3) CA root certificate
#
# Required env vars:
# - STEP_CA_URL: e.g. https://ca.example.com:8443
# - STEP_CA_FINGERPRINT: CA root fingerprint from `step ca fingerprint`
#
# Authentication options:
# - Provide STEP_CA_TOKEN directly, or
# - Provide STEP_CA_PROVISIONER plus STEP_CA_PASSWORD or STEP_CA_PASSWORD_FILE
#
# Optional env vars:
# - AH_EXEC_IDENTITY_CN: Subject CN (default: executor.local)
# - AH_EXEC_IDENTITY_SANS: Comma-separated SANs (default: executor.local)

if ! command -v step >/dev/null 2>&1; then
  echo "step CLI not found in PATH" >&2
  exit 1
fi

ca_url="${STEP_CA_URL:-}"
ca_fingerprint="${STEP_CA_FINGERPRINT:-}"
if [[ -z "${ca_url}" || -z "${ca_fingerprint}" ]]; then
  echo "STEP_CA_URL and STEP_CA_FINGERPRINT are required" >&2
  exit 1
fi

cn="${AH_EXEC_IDENTITY_CN:-executor.local}"
sans_csv="${AH_EXEC_IDENTITY_SANS:-executor.local}"

workdir="$(mktemp -d)"
trap 'rm -rf "${workdir}"' EXIT

password_file=""
if [[ -n "${STEP_CA_PASSWORD_FILE:-}" ]]; then
  password_file="${STEP_CA_PASSWORD_FILE}"
elif [[ -n "${STEP_CA_PASSWORD:-}" ]]; then
  password_file="${workdir}/step-password"
  printf '%s' "${STEP_CA_PASSWORD}" >"${password_file}"
fi

token="${STEP_CA_TOKEN:-}"
if [[ -z "${token}" ]]; then
  if [[ -z "${STEP_CA_PROVISIONER:-}" || -z "${password_file}" ]]; then
    echo "Provide STEP_CA_TOKEN or STEP_CA_PROVISIONER + STEP_CA_PASSWORD(_FILE)" >&2
    exit 1
  fi
  token="$(step ca token "${cn}" --ca-url "${ca_url}" --fingerprint "${ca_fingerprint}" \
    --provisioner "${STEP_CA_PROVISIONER}" --password-file "${password_file}")"
fi

san_args=()
IFS=',' read -r -a san_items <<<"${sans_csv}"
for item in "${san_items[@]}"; do
  trimmed="${item// /}"
  if [[ -n "${trimmed}" ]]; then
    san_args+=("--san" "${trimmed}")
  fi
done

step ca certificate "${cn}" "${workdir}/leaf.crt" "${workdir}/leaf.key" \
  --ca-url "${ca_url}" --fingerprint "${ca_fingerprint}" --token "${token}" \
  "${san_args[@]}" >/dev/null 2>&1

step ca root "${workdir}/ca.crt" --ca-url "${ca_url}" --fingerprint "${ca_fingerprint}" >/dev/null 2>&1

cat "${workdir}/leaf.crt"
cat "${workdir}/leaf.key"
cat "${workdir}/ca.crt"
