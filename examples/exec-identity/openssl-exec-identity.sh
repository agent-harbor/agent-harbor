#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

# Example exec identity script using OpenSSL.
#
# Outputs PEM blocks in the required order:
# 1) Leaf certificate (and any intermediates)
# 2) Private key
# 3) CA root certificate
#
# Env vars (optional):
# - AH_EXEC_IDENTITY_CN: Subject CN for the leaf cert (default: executor.local)
# - AH_EXEC_IDENTITY_SAN: SubjectAltName list (default: DNS:executor.local)
# - AH_EXEC_IDENTITY_DAYS: Leaf cert validity days (default: 1)

if ! command -v openssl >/dev/null 2>&1; then
  echo "openssl not found in PATH" >&2
  exit 1
fi

cn="${AH_EXEC_IDENTITY_CN:-executor.local}"
san="${AH_EXEC_IDENTITY_SAN:-DNS:executor.local}"
days="${AH_EXEC_IDENTITY_DAYS:-1}"

workdir="$(mktemp -d)"
trap 'rm -rf "${workdir}"' EXIT

cat >"${workdir}/openssl.cnf" <<CONF
[ req ]
default_bits = 2048
prompt = no
default_md = sha256
distinguished_name = dn
req_extensions = req_ext

[ dn ]
CN = ${cn}

[ req_ext ]
subjectAltName = ${san}

[ v3_ext ]
subjectAltName = ${san}
keyUsage = digitalSignature,keyEncipherment
extendedKeyUsage = clientAuth
CONF

# Create a local CA.
openssl genrsa -out "${workdir}/ca.key" 2048 >/dev/null 2>&1
openssl req -x509 -new -nodes -key "${workdir}/ca.key" \
  -sha256 -days 365 -subj "/CN=ah-exec-ca" -out "${workdir}/ca.crt" >/dev/null 2>&1

# Create a leaf key + CSR, then sign with the local CA.
openssl genrsa -out "${workdir}/leaf.key" 2048 >/dev/null 2>&1
openssl req -new -key "${workdir}/leaf.key" -out "${workdir}/leaf.csr" \
  -config "${workdir}/openssl.cnf" >/dev/null 2>&1
openssl x509 -req -in "${workdir}/leaf.csr" -CA "${workdir}/ca.crt" \
  -CAkey "${workdir}/ca.key" -CAcreateserial -out "${workdir}/leaf.crt" \
  -days "${days}" -sha256 -extfile "${workdir}/openssl.cnf" -extensions v3_ext >/dev/null 2>&1

cat "${workdir}/leaf.crt"
cat "${workdir}/leaf.key"
cat "${workdir}/ca.crt"
