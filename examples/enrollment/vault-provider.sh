#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Vault identity provider enrollment example
# Requires a running Vault server with PKI secrets engine configured

set -euo pipefail

VAULT_ADDR="${VAULT_ADDR:-https://127.0.0.1:8200}"
VAULT_PKI_PATH="${VAULT_PKI_PATH:-pki_int/issue/executor}"
ACCESS_POINT_PKI_PATH="${ACCESS_POINT_PKI_PATH:-pki_int/issue/access-point}"
ACCESS_POINT_ADDR="${ACCESS_POINT_ADDR:-127.0.0.1:4433}"
TRUST_DOMAIN="${TRUST_DOMAIN:-example.org}"
DATA_DIR="${DATA_DIR:-/tmp/ah-vault-enrollment}"

echo "=== Agent Harbor Vault Provider Enrollment ==="
echo "Vault address: $VAULT_ADDR"
echo "Executor PKI path: $VAULT_PKI_PATH"
echo "Data directory: $DATA_DIR"

# Check prerequisites
if [[ -z "${VAULT_TOKEN:-}" && -z "${VAULT_ROLE_ID:-}" ]]; then
  echo "ERROR: Neither VAULT_TOKEN nor VAULT_ROLE_ID is set"
  echo ""
  echo "Please set one of:"
  echo "  export VAULT_TOKEN=your-token"
  echo "or"
  echo "  export VAULT_ROLE_ID=your-role-id"
  echo "  export VAULT_SECRET_ID=your-secret-id"
  exit 1
fi

# Check Vault connectivity
echo ""
echo "--- Checking Vault Connectivity ---"
if command -v vault &> /dev/null; then
  vault status &> /dev/null || {
    echo "ERROR: Cannot connect to Vault at $VAULT_ADDR"
    echo ""
    echo "Check that Vault is running and unsealed:"
    echo "  vault status"
    exit 1
  }
  echo "Vault is available and unsealed"
else
  echo "vault CLI not found, skipping connectivity check"
fi

mkdir -p "$DATA_DIR"

echo ""
echo "--- Vault PKI Setup (if not done) ---"
echo ""
echo "Ensure the following Vault setup has been completed:"
echo ""
echo "# Enable PKI secrets engine"
echo "vault secrets enable -path=pki_int pki"
echo ""
echo "# Create PKI role for access point"
echo "vault write pki_int/roles/access-point \\"
echo "  allowed_domains=\"localhost,access-point.example.com\" \\"
echo "  allow_localhost=true \\"
echo "  max_ttl=72h \\"
echo "  key_type=ec \\"
echo "  key_bits=256 \\"
echo "  allowed_uri_sans=\"spiffe://${TRUST_DOMAIN}/ah/serve\""
echo ""
echo "# Create PKI role for executor"
echo "vault write pki_int/roles/executor \\"
echo "  allowed_domains=\"executor.example.com\" \\"
echo "  allow_subdomains=true \\"
echo "  max_ttl=24h \\"
echo "  key_type=ec \\"
echo "  key_bits=256 \\"
echo "  allowed_uri_sans=\"spiffe://${TRUST_DOMAIN}/ah/agent/*\""
echo ""

read -p "Press Enter to continue once PKI is configured, or Ctrl+C to abort..."

echo ""
echo "--- Starting Access Point ---"

# Build access point command
AP_CMD="ah agent access-point \
  --fleet-listen $ACCESS_POINT_ADDR \
  --server-identity vault \
  --vault-addr $VAULT_ADDR \
  --vault-pki-path $ACCESS_POINT_PKI_PATH \
  --vault-cert-cn access-point \
  --vault-cert-ttl 24h \
  --executor-san-uri-prefix \"spiffe://${TRUST_DOMAIN}/ah/agent/\" \
  --data-dir $DATA_DIR/access-point"

if [[ -n "${VAULT_ROLE_ID:-}" ]]; then
  AP_CMD="$AP_CMD --vault-role-id $VAULT_ROLE_ID --vault-secret-id $VAULT_SECRET_ID"
fi

eval "$AP_CMD" &
AP_PID=$!
echo "Access point started (PID: $AP_PID)"

sleep 2

echo ""
echo "--- Enrolling Executor ---"

# Build executor command
EXEC_CMD="ah agent enroll \
  --remote-server https://${ACCESS_POINT_ADDR} \
  --identity vault \
  --vault-addr $VAULT_ADDR \
  --vault-pki-path $VAULT_PKI_PATH \
  --vault-cert-cn executor-1 \
  --vault-cert-san-uri \"spiffe://${TRUST_DOMAIN}/ah/agent/executor-1\" \
  --name executor-1 \
  --data-dir $DATA_DIR/executor-1"

if [[ -n "${VAULT_ROLE_ID:-}" ]]; then
  EXEC_CMD="$EXEC_CMD --vault-role-id $VAULT_ROLE_ID --vault-secret-id $VAULT_SECRET_ID"
fi

eval "$EXEC_CMD"

echo ""
echo "=== Enrollment Complete ==="
echo "Access point PID: $AP_PID"
echo ""
echo "Certificate rotation is automatic - Vault will issue new"
echo "certificates before the current ones expire."
echo ""
echo "To stop: kill $AP_PID"
