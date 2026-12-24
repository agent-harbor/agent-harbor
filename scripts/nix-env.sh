#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

# Make every recipe (and the scripts it invokes) point the `platform` flake
# input at the exact checked-out Git revision/NAR for nix build/bundle/eval/
# derivation show. Release calls evaluate an unchanged reference lock that
# names that same authenticated local source, preserving the committed-source
# release guard without a remote fetch. M0d's
# ah-rest-server -> ah-platform-api path dep lives in the platform submodule,
# which the flake source excludes; see scripts/nix-override-shim.sh. BASH_ENV is
# sourced by every non-interactive bash, so the `nix` wrapper applies to recipes
# and the scripts they call without per-site edits.
_nix_env_script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
_nix_env_repo_root="$(cd "${_nix_env_script_dir}/.." && pwd -P)"

# NixOS puts non-setuid copies of sudo/mount/fusermount3 on PATH alongside the
# real setuid wrappers; make sure the wrappers win for every recipe. See the
# helper for the full story.
source "${_nix_env_script_dir}/lib/suid-wrappers-path.sh"

# A shared CARGO_TARGET_DIR is valid for dependency artifacts, but Cargo can
# otherwise consider a workspace test binary fresh after moving to another
# checkout. Such binaries retain compile-time absolute data including
# CARGO_MANIFEST_DIR and include_* fixture paths. On Unix, Cargo hashes the
# absolute RUSTC_WORKSPACE_WRAPPER path for workspace members only, so this
# checkout-local no-op wrapper isolates that unsafe boundary without
# discarding shared dependency compilation. This intentionally replaces an
# inherited workspace wrapper; user compiler caches belong in RUSTC_WRAPPER,
# which Cargo nests outside this repository-safety wrapper.
#
# Native Windows recipes enter through the Reprobuild dev env (`repro exec`)
# instead of this script and use
# Cargo's checkout-local target/ by default. Do not give native Cargo a Bash
# compiler wrapper when this script is invoked from MSYS manually.
case "$(uname -s 2>/dev/null || echo unknown)" in
MINGW* | MSYS* | CYGWIN* | Windows_NT) ;;
*)
  _nix_env_workspace_wrapper="${_nix_env_script_dir}/rustc-workspace-wrapper.sh"
  if [[ ! -x "${_nix_env_workspace_wrapper}" ]]; then
    echo "ERROR: missing executable workspace compiler wrapper: ${_nix_env_workspace_wrapper}" >&2
    exit 1
  fi
  export RUSTC_WORKSPACE_WRAPPER="${_nix_env_workspace_wrapper}"
  ;;
esac

if [ -d "${_nix_env_repo_root}/platform/crates" ]; then
  export AH_PLATFORM_DIR="${_nix_env_repo_root}/platform"
  export BASH_ENV="${_nix_env_script_dir}/nix-override-shim.sh"
fi

# If direnv or an existing dev-shell already exported the marker, skip re-entering.
# AH_DEV_MODE is not exported here: it selects the checkout's test snapshots
# daemon, and a recipe that is not a test must reach the production daemon. The
# test entry points select it themselves (see the note in nix/devshell.nix).
# Flags you want to keep in one place
flags=()
# A git hook entering the shell (AH_GIT_HOOK_IN_DEV_SHELL, set by Agent Harbor's
# facet, scripts/install-git-hooks.sh) passes no --accept-flake-config, so a
# commit or push does not opt in to the flake's own nixConfig settings
# (specs/Repository-Git-Hooks.md, "Agent Harbor's facet"). nix then skips the
# settings the user does not trust, with a warning.
if [[ "${AH_GIT_HOOK_IN_DEV_SHELL:-}" != 1 ]]; then
  flags+=(--accept-flake-config)
fi

[[ "${NIX_IMPURE:-}" == 1 ]] && flags+=(--impure)

if [[ -z "${SSL_CERT_FILE:-}" ]]; then
  if [[ -n "${NIX_SSL_CERT_FILE:-}" ]]; then
    export SSL_CERT_FILE="${NIX_SSL_CERT_FILE}"
  elif [[ -f "/etc/ssl/certs/ca-certificates.crt" ]]; then
    export SSL_CERT_FILE="/etc/ssl/certs/ca-certificates.crt"
  elif [[ -f "/etc/ssl/certs/ca-bundle.crt" ]]; then
    export SSL_CERT_FILE="/etc/ssl/certs/ca-bundle.crt"
  fi
fi

if [[ -n "${IN_NIX_SHELL:-}" ]] || [[ -n "${CI:-}" ]]; then
  if [[ -z "${CI:-}" ]] &&
    [[ "${AH_NIX_ENV_REENTERED:-}" != 1 ]] &&
    [[ "$(uname -s)" == "Linux" ]] &&
    ! pkg-config --exists fontconfig freetype2 2>/dev/null; then
    exec env AH_NIX_ENV_REENTERED=1 IN_NIX_SHELL= \
      nix --extra-experimental-features 'nix-command flakes' develop . ${flags[@]+"${flags[@]}"} \
      --command bash -euo pipefail "$@"
  fi
  exec bash -euo pipefail "$@"
fi

# Jump into the flake’s dev-shell, then run the script handed over by `just`
exec nix --extra-experimental-features 'nix-command flakes' develop . ${flags[@]+"${flags[@]}"} --command bash -euo pipefail "$@"
