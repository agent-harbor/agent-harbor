#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# SPIFFE identity provider enrollment example
# Requires a running SPIRE server and agent with appropriate registration entries

set -euo pipefail

TRUST_DOMAIN="${TRUST_DOMAIN:-example.org}"
SPIFFE_SOCKET="${SPIFFE_SOCKET:-/run/spire/agent.sock}"
ACCESS_POINT_ADDR="${ACCESS_POINT_ADDR:-127.0.0.1:4433}"
DATA_DIR="${DATA_DIR:-/tmp/ah-spiffe-enrollment}"

echo "=== Agent Harbor SPIFFE Provider Enrollment ==="
echo "Trust domain: $TRUST_DOMAIN"
echo "SPIFFE socket: $SPIFFE_SOCKET"
echo "Data directory: $DATA_DIR"

# Check prerequisites
if [[ ! -S "$SPIFFE_SOCKET" ]]; then
  echo "ERROR: SPIFFE Workload API socket not found at $SPIFFE_SOCKET"
  echo ""
  echo "Please ensure SPIRE agent is running. On NixOS:"
  echo "  systemctl status spire-agent"
  echo ""
  echo "Or set SPIFFE_SOCKET to the correct path."
  exit 1
fi

# Verify we can get an SVID
echo ""
echo "--- Checking Workload API ---"
if command -v spire-agent &> /dev/null; then
  spire-agent api fetch x509 -socketPath "$SPIFFE_SOCKET" -write /tmp/svid-check 2>/dev/null || {
    echo "ERROR: Failed to fetch SVID from Workload API"
    echo ""
    echo "Ensure registration entries exist for this workload:"
    echo "  spire-server entry show -socketPath /run/spire/server.sock"
    exit 1
  }
  echo "SVID available:"
  openssl x509 -in /tmp/svid-check.0.pem -noout -subject
  rm -f /tmp/svid-check.*
else
  echo "spire-agent CLI not found, skipping SVID check"
fi

mkdir -p "$DATA_DIR"

echo ""
echo "--- Required Registration Entries ---"
echo ""
echo "Ensure the following entries exist on your SPIRE server:"
echo ""
echo "# Access point entry"
echo "spire-server entry create \\"
echo "  -socketPath /run/spire/server.sock \\"
echo "  -parentID \"spiffe://${TRUST_DOMAIN}/spire/agent/join_token/your-agent\" \\"
echo "  -spiffeID \"spiffe://${TRUST_DOMAIN}/ah/serve\" \\"
echo "  -selector \"unix:user:\$(whoami)\""
echo ""
echo "# Executor entry"
echo "spire-server entry create \\"
echo "  -socketPath /run/spire/server.sock \\"
echo "  -parentID \"spiffe://${TRUST_DOMAIN}/spire/agent/join_token/your-agent\" \\"
echo "  -spiffeID \"spiffe://${TRUST_DOMAIN}/ah/agent/executor-1\" \\"
echo "  -selector \"unix:user:\$(whoami)\""
echo ""

read -p "Press Enter to continue once entries are created, or Ctrl+C to abort..."

echo ""
echo "--- Starting Access Point ---"
ah agent access-point \
  --fleet-listen "$ACCESS_POINT_ADDR" \
  --server-identity spiffe \
  --spiffe-socket "$SPIFFE_SOCKET" \
  --executor-san-uri-prefix "spiffe://${TRUST_DOMAIN}/ah/agent/" \
  --data-dir "$DATA_DIR/access-point" \
  &
AP_PID=$!
echo "Access point started (PID: $AP_PID)"

sleep 2

echo ""
echo "--- Enrolling Executor ---"
ah agent enroll \
  --remote-server "https://${ACCESS_POINT_ADDR}" \
  --identity spiffe \
  --spiffe-socket "$SPIFFE_SOCKET" \
  --expected-server-id "spiffe://${TRUST_DOMAIN}/ah/serve" \
  --name executor-1 \
  --data-dir "$DATA_DIR/executor-1"

echo ""
echo "=== Enrollment Complete ==="
echo "Access point PID: $AP_PID"
echo ""
echo "SVID rotation is automatic - SPIRE will renew certificates"
echo "before expiry without any manual intervention."
echo ""
echo "To stop: kill $AP_PID"
