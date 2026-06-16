#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC28 sanity probe for the Family B (Ubuntu) devcontainer Layer-2 base.
# Runs as the final stage of the recipe-driven build; verifies that the
# install.sh --native path produced the canonical artifacts.

set -euo pipefail

echo "==> probe: agent-harbor-ubuntu-devcontainer-base"

# 1. `ah` binary present and self-reports.
if ! command -v ah >/dev/null 2>&1; then
  echo "FAIL: /usr/bin/ah missing — was install.sh --native run?"
  exit 1
fi
ah --version || {
  echo "FAIL: ah --version failed"
  exit 1
}
echo "    ah: $(command -v ah)"

# 2. ah is a static-musl binary (no /nix/store references).
if ldd "$(command -v ah)" 2>&1 | grep -q '/nix/store'; then
  echo "FAIL: $(command -v ah) references /nix/store (expected static-musl)"
  exit 1
fi
echo "    ah: static-musl (no /nix/store references)"

# 3. agent user exists with the SC27-pinned UID.
agent_uid="$(id -u agent 2>/dev/null || echo missing)"
case "${agent_uid}" in
605) echo "    agent user: UID 605" ;;
missing)
  echo "FAIL: agent user not present"
  exit 1
  ;;
*)
  echo "FAIL: agent UID is ${agent_uid}, expected 605"
  exit 1
  ;;
esac

# 4. ah-enroll user exists with the SC27-pinned UID.
ah_enroll_uid="$(id -u ah-enroll 2>/dev/null || echo missing)"
case "${ah_enroll_uid}" in
602) echo "    ah-enroll user: UID 602" ;;
missing)
  echo "FAIL: ah-enroll user not present"
  exit 1
  ;;
*)
  echo "FAIL: ah-enroll UID is ${ah_enroll_uid}, expected 602"
  exit 1
  ;;
esac

# 5. tini + entrypoint shim.
if [[ ! -x /usr/bin/tini ]] && [[ ! -x /sbin/tini ]]; then
  echo "FAIL: tini missing"
  exit 1
fi
if [[ ! -x /usr/local/bin/ah-container-entrypoint.sh ]]; then
  echo "FAIL: /usr/local/bin/ah-container-entrypoint.sh missing"
  exit 1
fi
echo "    entrypoint: tini + ah-container-entrypoint.sh"

# 6. SC17 MITM CA + trace shim (markers OK — recorder degrades gracefully).
if [[ -f /usr/local/share/ah-mitm/ca.pem ]]; then
  echo "    SC17 MITM CA: present"
elif [[ -f /usr/local/share/ah-mitm/MISSING ]]; then
  echo "    SC17 MITM CA: MISSING marker (PTY-only recording)"
else
  echo "    SC17 MITM CA: no marker file (unexpected)"
fi

if [[ -f /usr/local/lib/ah-trace-shim.so ]]; then
  echo "    SC17 trace-shim: present"
elif [[ -f /usr/local/share/ah-mitm/SHIM_MISSING ]]; then
  echo "    SC17 trace-shim: MISSING marker (PTY-only recording)"
fi

echo "==> probe: PASS"
