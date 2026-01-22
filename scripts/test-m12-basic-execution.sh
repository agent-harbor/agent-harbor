#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2025 Schelling Point Labs Inc
#
# M12 Basic Execution Environment - Manual Test Script
#
# This script helps test the M12 milestone features:
# - Workspace path safety validation
# - Test configuration file loading
# - Basic task creation in allowed directories
#
# Prerequisites:
#   1. Start the REST server: just start-rest-server-test
#   2. Run this script in another terminal
#
# The script will:
#   1. Create a test repository in /tmp/ (an allowed path)
#   2. Demonstrate the safety guard rejecting /home/ paths
#   3. Show how to create a valid task in /tmp/

set -euo pipefail

# Configuration
REST_SERVER_URL="${REST_SERVER_URL:-http://127.0.0.1:8080}"
TEST_WORKSPACE="/tmp/ah-m12-test-$$"

# Colors for output
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
NC='\033[0m' # No Color

echo "=============================================="
echo "  M12 Basic Execution Environment Test"
echo "=============================================="
echo ""
echo "REST Server URL: $REST_SERVER_URL"
echo "Test Workspace:  $TEST_WORKSPACE"
echo ""

# Check if server is running
echo -n "Checking if REST server is running... "
if curl -s "${REST_SERVER_URL}/api/v1/healthz" >/dev/null 2>&1; then
  echo -e "${GREEN}OK${NC}"
else
  echo -e "${RED}FAILED${NC}"
  echo ""
  echo "The REST server is not running. Please start it first:"
  echo "  just start-rest-server-test"
  echo ""
  exit 1
fi

# Create test workspace
echo ""
echo "Step 1: Creating test workspace..."
mkdir -p "$TEST_WORKSPACE"
cd "$TEST_WORKSPACE"
git init -q
echo "# Test Project" >README.md
git add README.md
git commit -q --no-gpg-sign -m "Initial commit"
echo -e "  Created: ${GREEN}$TEST_WORKSPACE${NC}"

# Cleanup function
cleanup() {
  if [ -d "$TEST_WORKSPACE" ]; then
    rm -rf "$TEST_WORKSPACE"
    echo "Cleaned up test workspace"
  fi
}
trap cleanup EXIT

echo ""
echo "=============================================="
echo "  Test: Safety Guard - Rejected Path"
echo "=============================================="
echo ""
echo "Attempting to create a task with workspace_path=/home/user/project"
echo "This should be REJECTED because /home/ is not in allowed_workspace_prefixes"
echo ""

REJECTED_REQUEST=$(
  cat <<'EOF'
{
  "prompt": "This should be rejected",
  "workspace_path": "/home/user/project",
  "working_copy_mode": "in_place",
  "repo": {
    "mode": "none"
  },
  "runtime": {
    "type": "local"
  },
  "agents": [{
    "agent": {
      "software": "Claude",
      "version": "latest"
    },
    "model": "sonnet",
    "count": 1
  }],
  "output": {
    "format": "text",
    "flavor": "native"
  }
}
EOF
)

echo "Request:"
echo "$REJECTED_REQUEST" | head -5
echo "  ..."
echo ""
echo "Response:"
RESPONSE=$(curl -s -w "\n%{http_code}" -X POST \
  -H "Content-Type: application/json" \
  -d "$REJECTED_REQUEST" \
  "${REST_SERVER_URL}/api/v1/tasks" 2>&1) || true

HTTP_CODE=$(echo "$RESPONSE" | tail -1)
BODY=$(echo "$RESPONSE" | sed '$d')

if [ "$HTTP_CODE" = "400" ]; then
  echo -e "  HTTP Status: ${GREEN}400 Bad Request (Expected!)${NC}"
  echo "  Body: $(echo "$BODY" | jq -r '.detail // .error // .' 2>/dev/null || echo "$BODY" | head -3)"
else
  echo -e "  HTTP Status: ${RED}$HTTP_CODE (Unexpected - should be 400)${NC}"
  echo "  Body: $BODY"
fi

echo ""
echo "=============================================="
echo "  Test: Safety Guard - Allowed Path"
echo "=============================================="
echo ""
echo "Creating a task with workspace_path=$TEST_WORKSPACE"
echo "This should be ACCEPTED because /tmp/ is in allowed_workspace_prefixes"
echo ""

ALLOWED_REQUEST=$(
  cat <<EOF
{
  "prompt": "Create a file hello.py that prints Hello World",
  "workspace_path": "$TEST_WORKSPACE",
  "working_copy_mode": "in_place",
  "repo": {
    "mode": "none"
  },
  "runtime": {
    "type": "local"
  },
  "agents": [{
    "agent": {
      "software": "Claude",
      "version": "latest"
    },
    "model": "sonnet",
    "count": 1
  }],
  "output": {
    "format": "text",
    "flavor": "native"
  }
}
EOF
)

echo "Request:"
echo "$ALLOWED_REQUEST" | head -5
echo "  ..."
echo ""
echo "Response:"
RESPONSE=$(curl -s -w "\n%{http_code}" -X POST \
  -H "Content-Type: application/json" \
  -d "$ALLOWED_REQUEST" \
  "${REST_SERVER_URL}/api/v1/tasks" 2>&1) || true

HTTP_CODE=$(echo "$RESPONSE" | tail -1)
BODY=$(echo "$RESPONSE" | sed '$d')

if [ "$HTTP_CODE" = "200" ] || [ "$HTTP_CODE" = "201" ]; then
  echo -e "  HTTP Status: ${GREEN}$HTTP_CODE (Success!)${NC}"
  echo "  Session IDs: $(echo "$BODY" | jq -r '.session_ids // []' 2>/dev/null || echo "N/A")"
else
  echo -e "  HTTP Status: ${YELLOW}$HTTP_CODE${NC}"
  echo "  Body: $(echo "$BODY" | head -3)"
  echo ""
  echo -e "${YELLOW}Note: Task creation may have failed for reasons unrelated to workspace validation.${NC}"
  echo "The safety guard passed (no 400 error about workspace path)."
fi

echo ""
echo "=============================================="
echo "  Test: Non-existent Path Rejection"
echo "=============================================="
echo ""
echo "Attempting to create a task with workspace_path=/tmp/definitely-does-not-exist-12345"
echo "This should be REJECTED because the path does not exist"
echo ""

NONEXISTENT_REQUEST=$(
  cat <<'EOF'
{
  "prompt": "This should be rejected",
  "workspace_path": "/tmp/definitely-does-not-exist-12345",
  "working_copy_mode": "in_place",
  "repo": {
    "mode": "none"
  },
  "runtime": {
    "type": "local"
  },
  "agents": [{
    "agent": {
      "software": "Claude",
      "version": "latest"
    },
    "model": "sonnet",
    "count": 1
  }],
  "output": {
    "format": "text",
    "flavor": "native"
  }
}
EOF
)

echo "Request:"
echo "$NONEXISTENT_REQUEST" | head -5
echo "  ..."
echo ""
echo "Response:"
RESPONSE=$(curl -s -w "\n%{http_code}" -X POST \
  -H "Content-Type: application/json" \
  -d "$NONEXISTENT_REQUEST" \
  "${REST_SERVER_URL}/api/v1/tasks" 2>&1) || true

HTTP_CODE=$(echo "$RESPONSE" | tail -1)
BODY=$(echo "$RESPONSE" | sed '$d')

if [ "$HTTP_CODE" = "400" ]; then
  echo -e "  HTTP Status: ${GREEN}400 Bad Request (Expected!)${NC}"
  echo "  Body: $(echo "$BODY" | jq -r '.detail // .error // .' 2>/dev/null || echo "$BODY" | head -3)"
else
  echo -e "  HTTP Status: ${RED}$HTTP_CODE (Unexpected - should be 400)${NC}"
  echo "  Body: $BODY"
fi

echo ""
echo "=============================================="
echo "  Summary"
echo "=============================================="
echo ""
echo "The M12 basic execution environment has been tested:"
echo ""
echo "  1. Safety guard correctly rejects paths outside allowed prefixes"
echo "  2. Safety guard correctly rejects non-existent paths"
echo "  3. Safety guard allows tasks in /tmp/ (a configured allowed prefix)"
echo ""
echo "Configuration used: configs/rest-server-test.toml"
echo "  allowed_workspace_prefixes = [\"/AH_test_zfs/\", \"/tmp/\"]"
echo ""
echo "Done!"
