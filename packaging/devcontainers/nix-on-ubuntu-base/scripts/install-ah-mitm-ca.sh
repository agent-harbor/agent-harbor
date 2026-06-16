#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC17 — bake an Agent Harbor MITM dev CA into the guest trust store.
#
# Background (see specs/Public/SC8-In-VM-Recording.md §"Failure modes &
# gaps" and specs/Public/LLM-API-Proxy-MITM.status.md):
#
#   Recording an in-VM agent session byte-for-byte equivalent to a local
#   session requires the in-VM `PassthroughRecorder` to redirect every
#   outbound HTTPS LLM API call through a local MITM proxy. The proxy
#   terminates TLS with a process-scoped CA, parses the request/response
#   pair, and emits an `LlmRequest` AHR record that the fusion pipeline
#   correlates with PTY and shim events.
#
#   For the redirect-and-trust dance to work without the agent printing
#   "unknown CA" errors the CA cert that signs the proxy's listener must
#   be trusted by the agent process (curl, Node, Python, Rust reqwest,
#   etc.). The clean way to do that is install the CA cert in the
#   guest's OS trust store at image build time.
#
# Choice (per SC17 design): we bake the CA in two stages.
#
#   1. Generate a single shared dev CA at image build time. Its private
#      key is NOT persisted into the image — only the public certificate.
#      That public certificate goes into:
#        - /usr/local/share/ca-certificates/ah-mitm-dev.crt
#          (Debian/Ubuntu update-ca-certificates source)
#        - /etc/ssl/certs/ca-certificates.crt
#          (system bundle, refreshed by update-ca-certificates)
#        - /usr/local/share/ah-mitm/ca.pem
#          (canonical install-path the in-VM recorder probes at startup
#          to confirm the trust store knows the CA)
#
#   2. The matching CA private key is generated FRESH per-session by the
#      in-VM recorder when it spins up its embedded MITM listener. The
#      session-scoped private key is sealed inside the running daemon's
#      memory and never written to disk. This means a leak of the baked
#      CA cert never lets the holder forge traffic — to forge they would
#      also need to coerce the running recorder process to sign with the
#      private key it generated.
#
# Operator override:
#   If you already have a project-wide dev CA you want the agent to
#   trust, set AH_MITM_CA_PEM_PATH=/path/to/your-ca.pem when invoking
#   `docker build`. The script imports your PEM verbatim instead of
#   generating a fresh placeholder.
#
# Failure mode: when openssl is missing (extremely rare on a Linux base
# image, but documented for completeness), the script logs a warning and
# leaves a marker file at /usr/local/share/ah-mitm/MISSING so the in-VM
# recorder can fall back to PTY-only recording with a clean log line.

set -euo pipefail

AH_MITM_CA_PEM_PATH="${AH_MITM_CA_PEM_PATH:-}"
TARGET_DIR_TRUST="/usr/local/share/ca-certificates"
TARGET_DIR_MARKER="/usr/local/share/ah-mitm"
TARGET_FILE_TRUST="${TARGET_DIR_TRUST}/ah-mitm-dev.crt"
TARGET_FILE_MARKER="${TARGET_DIR_MARKER}/ca.pem"

mkdir -p "${TARGET_DIR_TRUST}" "${TARGET_DIR_MARKER}"

if [[ -n "${AH_MITM_CA_PEM_PATH}" ]]; then
  if [[ ! -f "${AH_MITM_CA_PEM_PATH}" ]]; then
    echo "[SC17 mitm-ca] ERROR: AH_MITM_CA_PEM_PATH=${AH_MITM_CA_PEM_PATH} does not exist" >&2
    exit 1
  fi
  echo "[SC17 mitm-ca] importing operator-provided CA from ${AH_MITM_CA_PEM_PATH}"
  cp "${AH_MITM_CA_PEM_PATH}" "${TARGET_FILE_TRUST}"
elif command -v openssl >/dev/null 2>&1; then
  echo "[SC17 mitm-ca] generating placeholder dev CA via openssl"
  # 4096-bit RSA + a far-future expiry. The private key is written to
  # stdout and discarded (no `> file` redirection): we only want the
  # public PEM in the image.
  tmp_key="$(mktemp)"
  trap 'rm -f "${tmp_key}"' EXIT
  openssl req -x509 -nodes \
    -newkey rsa:4096 \
    -keyout "${tmp_key}" \
    -out "${TARGET_FILE_TRUST}" \
    -days 3650 \
    -subj "/CN=Agent Harbor MITM Dev CA (placeholder; per-session key)" \
    >/dev/null 2>&1
  # Belt-and-braces: shred + rm the private key.
  if command -v shred >/dev/null 2>&1; then
    shred -u "${tmp_key}" 2>/dev/null || rm -f "${tmp_key}"
  else
    rm -f "${tmp_key}"
  fi
else
  echo "[SC17 mitm-ca] WARN: openssl not present in image; writing MISSING marker"
  echo "openssl unavailable at image build time; PTY-only recording will be used" \
    >"${TARGET_DIR_MARKER}/MISSING"
  exit 0
fi

cp "${TARGET_FILE_TRUST}" "${TARGET_FILE_MARKER}"

# Refresh the system bundle so the freshly installed CA is picked up by
# every TLS library that reads /etc/ssl/certs/ca-certificates.crt
# (curl, openssl, libcrypto, Node, Python's certifi when explicitly
# pointed at the system bundle, Rust rustls-native-certs, etc.).
if command -v update-ca-certificates >/dev/null 2>&1; then
  update-ca-certificates >/dev/null
else
  echo "[SC17 mitm-ca] WARN: update-ca-certificates not on PATH;" >&2
  echo "             trust store refresh skipped — runtime will re-attempt" >&2
fi

# Compute + persist the cert fingerprint so the in-VM recorder can
# verify at startup that the trust store really holds this CA. The
# probe at runtime is: read /usr/local/share/ah-mitm/ca.fingerprint, run
# `openssl x509 -in /etc/ssl/certs/ca-certificates.crt -fingerprint`,
# and confirm a match.
if command -v openssl >/dev/null 2>&1; then
  openssl x509 -in "${TARGET_FILE_MARKER}" -noout -fingerprint -sha256 |
    awk -F= '{print $2}' |
    tr -d ':' |
    tr '[:upper:]' '[:lower:]' \
      >"${TARGET_DIR_MARKER}/ca.fingerprint"
fi

echo "[SC17 mitm-ca] installed at ${TARGET_FILE_TRUST} (marker: ${TARGET_FILE_MARKER})"
