#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Files identity provider enrollment example
# Generates certificates and demonstrates enrollment with file-based PKI

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DATA_DIR="${DATA_DIR:-/tmp/ah-files-enrollment}"
TRUST_DOMAIN="${TRUST_DOMAIN:-agent-harbor.local}"

echo "=== Agent Harbor Files Provider Enrollment ==="
echo "Data directory: $DATA_DIR"
echo "Trust domain: $TRUST_DOMAIN"

mkdir -p "$DATA_DIR/certs"
cd "$DATA_DIR/certs"

# Generate CA
echo ""
echo "--- Generating CA ---"
if [[ ! -f ca-key.pem ]]; then
  openssl genrsa -out ca-key.pem 4096
  openssl req -new -x509 -key ca-key.pem -sha256 \
    -subj "/CN=Agent Harbor Dev CA" -days 365 -out ca.pem
  echo "CA generated: ca.pem, ca-key.pem"
else
  echo "CA already exists, skipping"
fi

# Generate access point certificate
echo ""
echo "--- Generating Access Point Certificate ---"
if [[ ! -f ap-key.pem ]]; then
  openssl genrsa -out ap-key.pem 2048
  openssl req -new -key ap-key.pem \
    -subj "/CN=access-point" -out ap.csr

  cat > ap-ext.cnf << EOF
subjectAltName = DNS:localhost, DNS:access-point, IP:127.0.0.1, URI:spiffe://${TRUST_DOMAIN}/ah/serve
extendedKeyUsage = serverAuth
EOF

  openssl x509 -req -in ap.csr -CA ca.pem -CAkey ca-key.pem \
    -CAcreateserial -days 30 -sha256 \
    -extfile ap-ext.cnf -out ap.pem
  rm ap.csr ap-ext.cnf
  echo "Access point cert generated: ap.pem, ap-key.pem"
else
  echo "Access point cert already exists, skipping"
fi

# Generate executor certificate
echo ""
echo "--- Generating Executor Certificate ---"
EXECUTOR_NAME="${EXECUTOR_NAME:-executor-1}"
if [[ ! -f "${EXECUTOR_NAME}-key.pem" ]]; then
  openssl genrsa -out "${EXECUTOR_NAME}-key.pem" 2048
  openssl req -new -key "${EXECUTOR_NAME}-key.pem" \
    -subj "/CN=${EXECUTOR_NAME}" -out "${EXECUTOR_NAME}.csr"

  cat > "${EXECUTOR_NAME}-ext.cnf" << EOF
subjectAltName = DNS:${EXECUTOR_NAME}, URI:spiffe://${TRUST_DOMAIN}/ah/agent/${EXECUTOR_NAME}
extendedKeyUsage = clientAuth
EOF

  openssl x509 -req -in "${EXECUTOR_NAME}.csr" -CA ca.pem -CAkey ca-key.pem \
    -CAcreateserial -days 30 -sha256 \
    -extfile "${EXECUTOR_NAME}-ext.cnf" -out "${EXECUTOR_NAME}.pem"
  rm "${EXECUTOR_NAME}.csr" "${EXECUTOR_NAME}-ext.cnf"
  echo "Executor cert generated: ${EXECUTOR_NAME}.pem, ${EXECUTOR_NAME}-key.pem"
else
  echo "Executor cert already exists, skipping"
fi

# Set secure permissions
chmod 600 *-key.pem
chmod 644 *.pem

echo ""
echo "--- Certificate Summary ---"
echo "CA:           $DATA_DIR/certs/ca.pem"
echo "Access Point: $DATA_DIR/certs/ap.pem"
echo "Executor:     $DATA_DIR/certs/${EXECUTOR_NAME}.pem"

echo ""
echo "--- Starting Access Point ---"
ah agent access-point \
  --fleet-listen 127.0.0.1:4433 \
  --server-identity files \
  --cert "$DATA_DIR/certs/ap.pem" \
  --key "$DATA_DIR/certs/ap-key.pem" \
  --ca "$DATA_DIR/certs/ca.pem" \
  --executor-san-uri-prefix "spiffe://${TRUST_DOMAIN}/ah/agent/" \
  --data-dir "$DATA_DIR/access-point" \
  &
AP_PID=$!
echo "Access point started (PID: $AP_PID)"

sleep 2

echo ""
echo "--- Enrolling Executor ---"
ah agent enroll \
  --remote-server https://127.0.0.1:4433 \
  --identity files \
  --cert "$DATA_DIR/certs/${EXECUTOR_NAME}.pem" \
  --key "$DATA_DIR/certs/${EXECUTOR_NAME}-key.pem" \
  --ca "$DATA_DIR/certs/ca.pem" \
  --name "${EXECUTOR_NAME}" \
  --data-dir "$DATA_DIR/${EXECUTOR_NAME}"

echo ""
echo "=== Enrollment Complete ==="
echo "Access point PID: $AP_PID"
echo ""
echo "To stop: kill $AP_PID"
echo ""
echo "Certificate expiry:"
openssl x509 -in "$DATA_DIR/certs/${EXECUTOR_NAME}.pem" -noout -enddate
