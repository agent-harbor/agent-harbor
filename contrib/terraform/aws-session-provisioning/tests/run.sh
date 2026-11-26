#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# AWP4: the reference AWS module's local checks
# (milestones/2026-11-25-AWS-Provisioning-Contract.milestones.org, AWP4).
#
#   unit      the reaper's decisions (reaper/tests/test_decisions.py)
#   reaper    aws_reaper_deletes_exactly_the_expired_managed_resources
#   policies  aws_module_policies_pass_the_policy_simulator_checks
#   plans     aws_module_validates_and_plans_clean
#   mint      the minting recipe keeps the secret out of files and arguments
#   all       every one of them (the default)
#
# Builds the tools first (tools.nix; the first build downloads and compiles
# Terraform and its providers into the Nix store). Every check then runs in
# a private network namespace (`unshare -rn`) with only loopback up, where
# the local AWS emulator listens: nothing can reach a real AWS endpoint, so
# nothing here can touch or spend on a real account. The environment holds
# fake credentials only, with no AWS profile, config or credentials file.
#
# Usage: contrib/terraform/aws-session-provisioning/tests/run.sh [unit|reaper|policies|plans|mint|all]...

set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
MODULE="$(dirname "$HERE")"

tools="$(nix-build "$HERE/tools.nix" --no-out-link)"
python="$tools/bin/python"

selected=("$@")
[[ ${#selected[@]} -gt 0 ]] || selected=(all)
if [[ " ${selected[*]} " == *" all "* ]]; then
  selected=(unit reaper policies plans mint)
fi

scratch="$(mktemp -d)"
mkdir -p "$scratch/home"
trap 'rm -rf "${scratch:?}"' EXIT

# Runs "$@" inside a new user and network namespace with loopback up.
in_netns() {
  env -i \
    PATH="$tools/bin:$(dirname "$(command -v unshare)")" \
    HOME="$scratch/home" TMPDIR=/tmp LANG=C.UTF-8 \
    AWS_MODULE_TEST_TOOLS="$tools" \
    AWS_ACCESS_KEY_ID=FAKELOCALPLANKEYID00 AWS_SECRET_ACCESS_KEY=fake-secret-for-local-tests \
    AWS_DEFAULT_REGION=us-east-1 AWS_REGION=us-east-1 \
    AWS_CONFIG_FILE=/dev/null AWS_SHARED_CREDENTIALS_FILE=/dev/null AWS_EC2_METADATA_DISABLED=true \
    CHECKPOINT_DISABLE=1 \
    unshare -rn "$tools/bin/python" -I -c '
import errno, os, socket, subprocess, sys
subprocess.run([os.environ["AWS_MODULE_TEST_TOOLS"] + "/bin/ip", "link", "set", "lo", "up"], check=True)
# Guard: an address outside loopback (one of AWS us-east-1) must be unreachable.
try:
    socket.create_connection(("52.94.0.1", 443), timeout=3).close()
    sys.exit("run.sh: the network namespace reaches the internet; refusing to run")
except OSError as exc:
    if exc.errno not in (errno.ENETUNREACH, errno.EHOSTUNREACH):
        sys.exit(f"run.sh: unexpected result probing the network namespace: {exc!r}")
os.execv(sys.argv[1], sys.argv[1:])
' "$@"
}

status=0
for check in "${selected[@]}"; do
  case "$check" in
  unit) cmd=("$python" -I "$MODULE/reaper/tests/test_decisions.py") ;;
  reaper) cmd=("$python" -I "$MODULE/reaper/tests/test_reaper_against_moto.py") ;;
  policies) cmd=("$python" -I "$HERE/test_module_policies.py" "$tools") ;;
  plans) cmd=("$python" -I "$HERE/test_module_plans.py" "$tools") ;;
  mint) cmd=("$python" -I "$HERE/test_mint_credential.py" "$tools") ;;
  *)
    echo "unknown check: $check (unit, reaper, policies, plans, mint, all)" >&2
    exit 2
    ;;
  esac
  set +e
  in_netns "${cmd[@]}"
  rc=$?
  set -e
  echo "[$check] exit $rc"
  [[ $rc -eq 0 ]] || status=1
done
exit "$status"
