#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Verify that a portable Linux tarball carries every file the consumers that
# repackage it rely on, beside the /nix/store check of verify-package-deps.sh.
#
# The agent-harbor/nixpkgs fork's package repackages this tarball, and since
# the installer's Nix route was retired (operator decision 2026-11-19) the
# fork's NixOS module is the only Nix route, so the tarball must carry what the
# native packages carry (packaging/nfpm/agent-harbor.yaml):
#   - bin/ah and the binaries installed beside it, including oq,
#     ah-mcp-connector and llm-api-proxy (the capture proxy), which ah looks
#     for beside its own executable;
#   - share/polkit-1/actions/org.agentharbor.approval.policy, the polkit
#     action through which the daemon confirms the person deciding an approval
#     request (APR-AREQ6 of specs/Interactive-Login-Requests.md). It must be
#     byte-identical to packaging/linux/polkit/org.agentharbor.approval.policy,
#     the one source the nfpm packages and the Nix package install too, and
#     readable by everyone, in directories everyone can list (polkitd lists
#     the actions directory and reads the file as its own unprivileged user).
#
# Usage: verify-portable-linux-tarball-contents.sh <portable-tarball.tar.gz>
#
# Exit codes: 0 all present; 1 something missing or different; 2 bad usage.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
policy_source="${repo_root}/packaging/linux/polkit/org.agentharbor.approval.policy"
policy_path="share/polkit-1/actions/org.agentharbor.approval.policy"

# What the portable tarball must carry, relative to its top-level directory.
# A path ending in "/" must be a directory; any other must be a regular file.
required=(
  bin/ah
  bin/oq
  bin/ah-mcp-connector
  bin/llm-api-proxy
  bin/ah-fs-snapshots-daemon
  bin/agentharborfs-fuse
  bin/agentharborfs-daemon
  lib/libagentharborfs_interpose_shim.so
  share/ah-lib/
  "${policy_path}"
)

if [[ $# -ne 1 ]]; then
  echo "usage: $0 <portable-tarball.tar.gz>" >&2
  exit 2
fi
tarball="$1"
if [[ ! -f "$tarball" ]]; then
  echo "[FAIL] tarball not found: ${tarball}" >&2
  exit 2
fi
if [[ ! -f "$policy_source" ]]; then
  echo "[FAIL] polkit policy source not found: ${policy_source}" >&2
  exit 2
fi

work="$(mktemp -d)"
trap 'rm -rf "${work:?}"' EXIT
# -p keeps the archived modes whatever this shell's umask is, so the mode
# check below sees what a consumer extracting the tarball gets.
tar -xpzf "$tarball" -C "$work"

# The tarball holds exactly one top-level directory
# (agent-harbor-portable-<arch>-linux/, see package-portable-linux-tarballs.sh).
mapfile -t tops < <(find "$work" -mindepth 1 -maxdepth 1)
if [[ ${#tops[@]} -ne 1 || ! -d "${tops[0]}" ]]; then
  echo "[FAIL] $(basename "$tarball") must hold exactly one top-level directory, found ${#tops[@]} entries" >&2
  exit 1
fi
top="${tops[0]}"

failures=0
for entry in "${required[@]}"; do
  if [[ "$entry" == */ ]]; then
    if [[ ! -d "${top}/${entry}" || -L "${top}/${entry%/}" ]]; then
      echo "[FAIL] missing directory: ${entry}" >&2
      failures=$((failures + 1))
    fi
  elif [[ ! -f "${top}/${entry}" || -L "${top}/${entry}" ]]; then
    echo "[FAIL] missing file: ${entry}" >&2
    failures=$((failures + 1))
  fi
done

policy="${top}/${policy_path}"
if [[ -f "$policy" ]]; then
  if ! cmp -s "$policy" "$policy_source"; then
    echo "[FAIL] ${policy_path} differs from packaging/linux/polkit/org.agentharbor.approval.policy" >&2
    failures=$((failures + 1))
  fi
  # stat -c is GNU coreutils, which the dev shell provides.
  mode="$(stat -c '%a' "$policy")"
  if (((8#$mode & 8#444) != 8#444)); then
    echo "[FAIL] ${policy_path} has mode ${mode}; polkitd needs it readable by all" >&2
    failures=$((failures + 1))
  fi
  for dir in share/polkit-1 share/polkit-1/actions; do
    mode="$(stat -c '%a' "${top}/${dir}")"
    if (((8#$mode & 8#555) != 8#555)); then
      echo "[FAIL] ${dir} has mode ${mode}; polkitd needs it listable by all" >&2
      failures=$((failures + 1))
    fi
  done
fi

if [[ $failures -gt 0 ]]; then
  echo "[FAIL] ${failures} problem(s) in $(basename "$tarball")" >&2
  exit 1
fi
echo "[PASS] $(basename "$tarball") carries ${#required[@]} required entries, polkit policy identical to its source"
