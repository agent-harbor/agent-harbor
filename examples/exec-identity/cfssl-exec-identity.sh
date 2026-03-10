#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

# Example exec identity script using cfssl + cfssljson.
#
# Outputs PEM blocks in the required order:
# 1) Leaf certificate chain
# 2) Private key
# 3) CA root certificate
#
# Required env vars:
# - CFSSL_CA: Path to CA certificate PEM
# - CFSSL_CA_KEY: Path to CA private key PEM
#
# Optional env vars:
# - CFSSL_CONFIG: Path to cfssl config JSON
# - CFSSL_PROFILE: Profile name (default: executor)
# - AH_EXEC_IDENTITY_CN: Subject CN (default: executor.local)
# - AH_EXEC_IDENTITY_SANS: Comma-separated SANs (default: executor.local)

if ! command -v cfssl >/dev/null 2>&1; then
  echo "cfssl not found in PATH" >&2
  exit 1
fi
if ! command -v cfssljson >/dev/null 2>&1; then
  echo "cfssljson not found in PATH" >&2
  exit 1
fi

ca_cert="${CFSSL_CA:-}"
ca_key="${CFSSL_CA_KEY:-}"
if [[ -z "${ca_cert}" || -z "${ca_key}" ]]; then
  echo "CFSSL_CA and CFSSL_CA_KEY are required" >&2
  exit 1
fi

profile="${CFSSL_PROFILE:-executor}"
cn="${AH_EXEC_IDENTITY_CN:-executor.local}"
sans_csv="${AH_EXEC_IDENTITY_SANS:-executor.local}"

workdir="$(mktemp -d)"
trap 'rm -rf "${workdir}"' EXIT

hosts_json=""
IFS=',' read -r -a san_items <<<"${sans_csv}"
for item in "${san_items[@]}"; do
  trimmed="${item// /}"
  if [[ -n "${trimmed}" ]]; then
    if [[ -n "${hosts_json}" ]]; then
      hosts_json+=" , "
    fi
    hosts_json+="\"${trimmed}\""
  fi
done

cat >"${workdir}/csr.json" <<CSR
{
  "CN": "${cn}",
  "hosts": [ ${hosts_json} ],
  "key": {
    "algo": "rsa",
    "size": 2048
  }
}
CSR

cfssl_args=("gencert" "-ca=${ca_cert}" "-ca-key=${ca_key}" "-profile=${profile}")
if [[ -n "${CFSSL_CONFIG:-}" ]]; then
  cfssl_args+=("-config=${CFSSL_CONFIG}")
fi

cfssl "${cfssl_args[@]}" "${workdir}/csr.json" | cfssljson -bare "${workdir}/leaf" >/dev/null 2>&1

cat "${workdir}/leaf.pem"
cat "${workdir}/leaf-key.pem"
cat "${ca_cert}"
