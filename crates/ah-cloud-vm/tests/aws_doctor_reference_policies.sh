#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Runs aws_doctor_reference_policies.py (the doctor's simulator requests
# against the reference module's policies) with the AWP4 module tests' tools
# (contrib/terraform/aws-session-provisioning/tests/tools.nix), inside a new
# user and network namespace with only loopback up, with fake credentials, as
# that directory's run.sh runs its checks: nothing here can reach AWS.
#
# AH_DOCTOR_REFERENCE_MODULE=<dir> evaluates a copy of the module instead
# (the falsifying mutation).

set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="$(cd "$HERE/../../.." && pwd)"
tools="$(nix-build "$REPO/contrib/terraform/aws-session-provisioning/tests/tools.nix" --no-out-link)"
scratch="$(mktemp -d)"
mkdir -p "$scratch/home"
trap 'rm -rf "${scratch:?}"' EXIT

exec env -i \
  PATH="$tools/bin:$(dirname "$(command -v unshare)")" \
  HOME="$scratch/home" TMPDIR=/tmp LANG=C.UTF-8 \
  AWS_MODULE_TEST_TOOLS="$tools" \
  AH_DOCTOR_REFERENCE_MODULE="${AH_DOCTOR_REFERENCE_MODULE:-}" \
  AWS_ACCESS_KEY_ID=FAKELOCALPLANKEYID00 AWS_SECRET_ACCESS_KEY=fake-secret-for-local-tests \
  AWS_DEFAULT_REGION=us-east-1 AWS_REGION=us-east-1 \
  AWS_CONFIG_FILE=/dev/null AWS_SHARED_CREDENTIALS_FILE=/dev/null AWS_EC2_METADATA_DISABLED=true \
  CHECKPOINT_DISABLE=1 \
  unshare -rn "$tools/bin/python" -I -c '
import errno, os, socket, subprocess, sys
subprocess.run([os.environ["AWS_MODULE_TEST_TOOLS"] + "/bin/ip", "link", "set", "lo", "up"], check=True)
try:
    socket.create_connection(("52.94.0.1", 443), timeout=3).close()
    sys.exit("the network namespace reaches the internet; refusing to run")
except OSError as exc:
    if exc.errno not in (errno.ENETUNREACH, errno.EHOSTUNREACH):
        sys.exit(f"unexpected result probing the network namespace: {exc!r}")
os.execv(sys.argv[1], sys.argv[1:])
' "$tools/bin/python" -I "$HERE/aws_doctor_reference_policies.py" "$tools"
