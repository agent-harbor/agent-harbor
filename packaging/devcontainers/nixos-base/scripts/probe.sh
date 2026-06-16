#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC28 sanity probe for the Family A devcontainer Layer-2 base image.
# Runs as a final RUN-style stage of the recipe-driven build; verifies
# that the flake-produced rootfs actually carries the expected pieces.

set -euo pipefail

echo "==> probe: agent-harbor-nixos-devcontainer-base"

# 1. `ah` binary present and self-reports.
if ! command -v ah >/dev/null 2>&1; then
  echo "FAIL: /bin/ah missing — was the flake's dockerImages output loaded?"
  exit 1
fi
ah --version || {
  echo "FAIL: ah --version failed"
  exit 1
}
echo "    ah: $(command -v ah)"

# 2. agent user exists with the SC27-pinned UID.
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

# 3. ah-enroll user exists with the SC27-pinned UID.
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

# 4. tini entrypoint shim present.
for p in /sbin/tini /usr/bin/tini /usr/local/bin/tini; do
  if [[ -x "$p" ]]; then
    echo "    tini: $p"
    break
  fi
done

# 5. ah-container-entrypoint shim present.
if [[ -x /usr/local/bin/ah-container-entrypoint.sh ]] ||
  [[ -x /usr/local/bin/ah-container-entrypoint ]]; then
  echo "    ah-container-entrypoint: present"
fi

# 6. SC17 MITM CA marker (optional — the recorder falls back gracefully).
if [[ -f /usr/local/share/ah-mitm/ca.pem ]]; then
  echo "    SC17 MITM CA marker: present"
elif [[ -f /usr/local/share/ah-mitm/MISSING ]]; then
  echo "    SC17 MITM CA marker: MISSING (PTY-only recording)"
fi

# 7. SC17 trace shim (optional).
if [[ -f /usr/local/lib/ah-trace-shim.so ]]; then
  echo "    SC17 trace-shim: present"
elif [[ -f /usr/local/share/ah-mitm/SHIM_MISSING ]]; then
  echo "    SC17 trace-shim: MISSING marker (PTY-only)"
fi

echo "==> probe: PASS"
