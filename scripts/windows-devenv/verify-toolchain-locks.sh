#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "$script_dir/../.." && pwd)"

toolchain_env="$script_dir/toolchain-versions.env"
node_tools_pkg="$script_dir/node-tools/package.json"
node_tools_lock="$script_dir/node-tools/package-lock.json"
python_tools_lock="$script_dir/python-tools/requirements.lock"

require_cmd() {
  if ! command -v "$1" >/dev/null 2>&1; then
    echo "Missing required command: $1" >&2
    exit 1
  fi
}

get_env_value() {
  local key="$1"
  local line
  line="$(rg -n "^${key}=" "$toolchain_env" | head -n1 || true)"
  if [[ -z "$line" ]]; then
    echo "Missing ${key} in $toolchain_env" >&2
    exit 1
  fi
  printf "%s" "${line#*=}"
}

require_cmd rg
require_cmd jq

if [[ ! -f "$toolchain_env" ]]; then
  echo "Missing toolchain env at $toolchain_env" >&2
  exit 1
fi
if [[ ! -f "$node_tools_pkg" ]]; then
  echo "Missing node tools package.json at $node_tools_pkg" >&2
  exit 1
fi
if [[ ! -f "$node_tools_lock" ]]; then
  echo "Missing node tools package-lock.json at $node_tools_lock" >&2
  exit 1
fi
if [[ ! -f "$python_tools_lock" ]]; then
  echo "Missing Python tools lockfile at $python_tools_lock" >&2
  exit 1
fi

cspell_version="$(get_env_value DIY_CSPELL_VERSION)"
markdownlint_version="$(get_env_value DIY_MARKDOWNLINT_CLI2_VERSION)"
prettier_version="$(get_env_value DIY_PRETTIER_VERSION)"
python_runtime_x64="$(get_env_value WINDOWS_PYTHON_RUNTIME_X64)"
python_runtime_arm64="$(get_env_value WINDOWS_PYTHON_RUNTIME_ARM64)"

pkg_cspell="$(jq -r '.dependencies.cspell // empty' "$node_tools_pkg")"
pkg_markdownlint="$(jq -r '.dependencies["markdownlint-cli2"] // empty' "$node_tools_pkg")"
pkg_prettier="$(jq -r '.dependencies.prettier // empty' "$node_tools_pkg")"

if [[ -z "$pkg_cspell" || "$pkg_cspell" != "$cspell_version" ]]; then
  echo "Node tools cspell version mismatch: toolchain=$cspell_version package.json=$pkg_cspell" >&2
  exit 1
fi
if [[ -z "$pkg_markdownlint" || "$pkg_markdownlint" != "$markdownlint_version" ]]; then
  echo "Node tools markdownlint-cli2 version mismatch: toolchain=$markdownlint_version package.json=$pkg_markdownlint" >&2
  exit 1
fi
if [[ -z "$pkg_prettier" || "$pkg_prettier" != "$prettier_version" ]]; then
  echo "Node tools prettier version mismatch: toolchain=$prettier_version package.json=$pkg_prettier" >&2
  exit 1
fi

if [[ -z "$python_runtime_x64" ]]; then
  echo "Missing WINDOWS_PYTHON_RUNTIME_X64 in $toolchain_env" >&2
  exit 1
fi
if [[ -z "$python_runtime_arm64" ]]; then
  echo "Missing WINDOWS_PYTHON_RUNTIME_ARM64 in $toolchain_env" >&2
  exit 1
fi

while IFS= read -r line; do
  [[ -z "$line" ]] && continue
  [[ "$line" =~ ^# ]] && continue
  if [[ "$line" != *"--hash="* ]]; then
    echo "Python tools lockfile entry missing --hash=: $line" >&2
    exit 1
  fi
done <"$python_tools_lock"

# PostgreSQL must be the same MAJOR version on both provisioning paths, so the
# migration tests in `crates/ah-local-db/tests/tenant_to_org_migration.rs`
# exercise the same server whether they run in the Nix dev shell (Linux/macOS)
# or the Windows DIY toolchain. The Windows pin is EnterpriseDB's asset id
# ("<postgres-version>-<edb-build>", e.g. 16.14-1); Nix pins the nixpkgs
# attribute `pkgs.postgresql_<major>`.
devshell_nix="$repo_root/nix/devshell.nix"
if [[ ! -f "$devshell_nix" ]]; then
  echo "Missing Nix devshell at $devshell_nix" >&2
  exit 1
fi

postgresql_version="$(get_env_value DIY_POSTGRESQL_VERSION)"
postgresql_sha="$(get_env_value POSTGRESQL_SHA256_WINDOWS_X64)"
if [[ ! "$postgresql_version" =~ ^([0-9]+)\.[0-9]+-[0-9]+$ ]]; then
  echo "DIY_POSTGRESQL_VERSION must look like <major>.<minor>-<edb-build>, got: $postgresql_version" >&2
  exit 1
fi
postgresql_major="${BASH_REMATCH[1]}"
if [[ ! "$postgresql_sha" =~ ^[0-9a-f]{64}$ ]]; then
  echo "POSTGRESQL_SHA256_WINDOWS_X64 must be a lowercase 64-char SHA256, got: $postgresql_sha" >&2
  exit 1
fi

nix_postgresql_major="$(rg -o -N 'pkgs\.postgresql_([0-9]+)' -r '$1' "$devshell_nix" | head -n1 || true)"
if [[ -z "$nix_postgresql_major" ]]; then
  echo "Could not find pkgs.postgresql_<major> in $devshell_nix" >&2
  exit 1
fi
if [[ "$postgresql_major" != "$nix_postgresql_major" ]]; then
  echo "PostgreSQL major version mismatch: windows-diy=$postgresql_major (DIY_POSTGRESQL_VERSION=$postgresql_version) nix=$nix_postgresql_major" >&2
  exit 1
fi
