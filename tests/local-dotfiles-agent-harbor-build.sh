#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/.." && pwd)

DOTFILES_REPO=${AH_LOCAL_DOTFILES_REPO:-/home/zahary/dotfiles}
AGENT_HARBOR_REPO=${AH_LOCAL_AGENT_HARBOR_REPO:-"$REPO_ROOT"}
NIXPKGS_REPO=${AH_LOCAL_NIXPKGS_REPO:-/home/zahary/blocksense/agent-harbor/nixpkgs}
DOTFILES_HOST=${AH_LOCAL_DOTFILES_HOST:-$(hostname -s)}

NIX=(nix --extra-experimental-features "nix-command flakes")

run_id="$(date -u +%Y%m%dT%H%M%SZ)-$$"
evidence_dir="$REPO_ROOT/target/test-logs/local-dotfiles-agent-harbor-build/$run_id"
log="$evidence_dir/validation.log"
mkdir -p "$evidence_dir"

die() {
  local message=$1
  local size=0
  if [ -f "$log" ]; then
    size=$(wc -c <"$log" 2>/dev/null || printf 0)
  fi
  printf 'local_dotfiles_agent_harbor_build_uses_tier2_installed_version_contract failed\n' >&2
  printf 'error: %s\n' "$message" >&2
  printf 'log: %s (%s bytes)\n' "$log" "$size" >&2
  exit 1
}

need() {
  command -v "$1" >/dev/null 2>&1 || die "missing required command '$1'"
}

log_step() {
  printf '\n==> %s\n' "$*" >>"$log"
}

capture() {
  local var_name=$1
  local name=$2
  shift 2

  local out_file="$evidence_dir/$name.out"
  log_step "$name"
  printf 'command:' >>"$log"
  printf ' %q' "$@" >>"$log"
  printf '\n' >>"$log"

  if "$@" >"$out_file" 2>>"$log"; then
    printf 'stdout: %s\n' "$out_file" >>"$log"
    printf -v "$var_name" '%s' "$(<"$out_file")"
  else
    local status=$?
    printf 'command failed with status %s\n' "$status" >>"$log"
    die "command '$name' failed"
  fi
}

git_head() {
  local repo=$1
  git -C "$repo" rev-parse HEAD
}

git_file_ref() {
  local repo=$1
  local rev=$2
  local abs
  abs=$(cd "$repo" && pwd -P)
  case "$abs" in
  *[[:space:]]*) die "git+file path contains whitespace and is not supported by this validation script: $abs" ;;
  esac
  printf 'git+file://%s?rev=%s' "$abs" "$rev"
}

record_git_state() {
  local label=$1
  local repo=$2
  local head=$3
  local status_file="$evidence_dir/${label}-git-status.txt"

  log_step "$label git state"
  {
    printf 'repo=%s\n' "$repo"
    printf 'head=%s\n' "$head"
    printf 'branch=%s\n' "$(git -C "$repo" branch --show-current || true)"
    printf 'status --short:\n'
    git -C "$repo" status --short || true
  } >"$status_file"
  cat "$status_file" >>"$log"
}

assert_flake_revision() {
  local label=$1
  local metadata_file=$2
  local expected=$3

  python3 - "$metadata_file" "$expected" "$label" <<'PY' >>"$log"
import json
import sys

metadata_file, expected, label = sys.argv[1:]
with open(metadata_file, "r", encoding="utf-8") as handle:
    metadata = json.load(handle)

actual = metadata.get("revision") or metadata.get("locked", {}).get("rev")
if actual != expected:
    print(f"{label}: expected revision {expected}, got {actual!r}", file=sys.stderr)
    sys.exit(1)

print(f"{label}: revision={actual}")
PY
}

check_git_flake_ref() {
  local label=$1
  local repo=$2
  local ref=$3
  local expected_rev=$4
  local metadata_file="$evidence_dir/${label}-flake-metadata.json"

  log_step "$label flake metadata"
  printf 'command:' >>"$log"
  printf ' %q' "${NIX[@]}" flake metadata --json "$ref" >>"$log"
  printf '\n' >>"$log"

  if ! "${NIX[@]}" flake metadata --json "$ref" >"$metadata_file" 2>>"$log"; then
    cat >>"$log" <<EOF

The validation uses git+file URLs pinned with ?rev=... so Nix sees only committed
Git objects. If this failed for a sparse or partial local nixpkgs checkout,
hydrate the checkout before rerunning:

  git -C "$repo" sparse-checkout disable

EOF
    die "Nix could not materialize $label from $ref"
  fi

  assert_flake_revision "$label" "$metadata_file" "$expected_rev" ||
    die "$label flake metadata did not resolve to expected committed revision"
}

assert_contains() {
  local file=$1
  local needle=$2
  local description=$3
  if ! grep -Fq -- "$needle" "$file"; then
    die "$description is missing '$needle'"
  fi
  printf 'assertion passed: %s\n' "$description" >>"$log"
}

assert_not_contains() {
  local file=$1
  local needle=$2
  local description=$3
  if grep -Fq -- "$needle" "$file"; then
    die "$description unexpectedly contains '$needle'"
  fi
  printf 'assertion passed: %s\n' "$description" >>"$log"
}

need git
need hostname
need nix
need python3

test -d "$DOTFILES_REPO/.git" || die "dotfiles repo not found at $DOTFILES_REPO"
test -d "$AGENT_HARBOR_REPO/.git" || die "Agent Harbor repo not found at $AGENT_HARBOR_REPO"
test -d "$NIXPKGS_REPO/.git" || die "nixpkgs fork repo not found at $NIXPKGS_REPO"

agent_harbor_head=$(git_head "$AGENT_HARBOR_REPO")
nixpkgs_head=$(git_head "$NIXPKGS_REPO")
dotfiles_head=$(git_head "$DOTFILES_REPO")

record_git_state agent-harbor "$AGENT_HARBOR_REPO" "$agent_harbor_head"
record_git_state nixpkgs "$NIXPKGS_REPO" "$nixpkgs_head"
record_git_state dotfiles "$DOTFILES_REPO" "$dotfiles_head"

agent_harbor_ref=$(git_file_ref "$AGENT_HARBOR_REPO" "$agent_harbor_head")
nixpkgs_ref=$(git_file_ref "$NIXPKGS_REPO" "$nixpkgs_head")
dotfiles_flake="$DOTFILES_REPO"
dotfiles_config="nixosConfigurations.${DOTFILES_HOST}.config"

cat >>"$log" <<EOF

This validation is build/eval only. It does not run system-switch, home-switch,
deploy-local-ah-build, nixos-rebuild switch, darwin-rebuild switch, or any live
activation command.

Agent Harbor package ref: $agent_harbor_ref
nixpkgs override ref: $nixpkgs_ref
dotfiles flake: $dotfiles_flake
dotfiles host attr: $dotfiles_config
EOF

check_git_flake_ref agent-harbor "$AGENT_HARBOR_REPO" "$agent_harbor_ref" "$agent_harbor_head"
check_git_flake_ref nixpkgs "$NIXPKGS_REPO" "$nixpkgs_ref" "$nixpkgs_head"

capture ah_build_output ah-build \
  "${NIX[@]}" build "$agent_harbor_ref#agent-harbor" --no-link --print-out-paths

ah_store_path=$(printf '%s\n' "$ah_build_output" | sed -n '1p')
if [ -z "$ah_store_path" ] || [ "$(printf '%s\n' "$ah_build_output" | sed -n '2p')" != "" ]; then
  die "Agent Harbor build should produce exactly one output path; got: $ah_build_output"
fi

case "$ah_store_path" in
/nix/store/*) ;;
*) die "Agent Harbor build did not return a Nix store path: $ah_store_path" ;;
esac
test -x "$ah_store_path/bin/ah" || die "built Agent Harbor package is missing executable bin/ah: $ah_store_path"
printf '%s\n' "$ah_store_path" >"$evidence_dir/agent-harbor-store-path.txt"

capture package_out_path dotfiles-agent-harbor-package-out-path \
  env AH_DEV_STORE_PATH="$ah_store_path" \
  "${NIX[@]}" eval "$dotfiles_flake#$dotfiles_config.services.agent-harbor.package" \
  --apply builtins.toString --raw --impure --override-input nixpkgs "$nixpkgs_ref"

if [ "$package_out_path" != "$ah_store_path" ]; then
  die "dotfiles services.agent-harbor.package resolved to $package_out_path, expected $ah_store_path"
fi
printf 'assertion passed: dotfiles package resolved to %s\n' "$package_out_path" >>"$log"

capture system_drv_path dotfiles-system-toplevel-drv-path \
  env AH_DEV_STORE_PATH="$ah_store_path" \
  "${NIX[@]}" eval "$dotfiles_flake#$dotfiles_config.system.build.toplevel.drvPath" \
  --raw --impure --override-input nixpkgs "$nixpkgs_ref"

case "$system_drv_path" in
/nix/store/*.drv) ;;
*) die "dotfiles system toplevel did not evaluate to a derivation path: $system_drv_path" ;;
esac
printf '%s\n' "$system_drv_path" >"$evidence_dir/dotfiles-system-toplevel.drv-path"

capture activation_script dotfiles-agent-harbor-activation-script \
  env AH_DEV_STORE_PATH="$ah_store_path" \
  "${NIX[@]}" eval "$dotfiles_flake#$dotfiles_config.system.activationScripts.agentHarborActivateInstalledVersion.text" \
  --raw --impure --override-input nixpkgs "$nixpkgs_ref"
activation_file="$evidence_dir/agent-harbor-activation-script.sh"
printf '%s\n' "$activation_script" >"$activation_file"

assert_contains "$activation_file" "daemon activate-installed-version" "activation script uses installed-version command"
assert_contains "$activation_file" "--storage-mode external-immutable" "activation script uses external immutable storage mode"
assert_contains "$activation_file" "--add-root" "activation script creates a daemon GC root"
assert_contains "$activation_file" "AH_RUNTIME_GC_ROOT" "activation script exports daemon runtime GC root"
assert_contains "$activation_file" "AH_NIX_GC_ROOTS_DIR" "activation script exports daemon GC roots directory"
assert_contains "$activation_file" "$ah_store_path" "activation script references the built local Agent Harbor store path"
assert_not_contains "$activation_file" "activate-root" "activation script has no public activate-root invocation"

capture restart_if_changed dotfiles-snapshot-daemon-restart-if-changed \
  env AH_DEV_STORE_PATH="$ah_store_path" \
  "${NIX[@]}" eval "$dotfiles_flake#$dotfiles_config.systemd.services.ah-fs-snapshots-daemon.restartIfChanged" \
  --json --impure --override-input nixpkgs "$nixpkgs_ref"

if [ "$restart_if_changed" != "false" ]; then
  die "snapshot daemon restartIfChanged resolved to $restart_if_changed, expected false"
fi
printf 'assertion passed: snapshot daemon restartIfChanged=false\n' >>"$log"

printf 'local_dotfiles_agent_harbor_build_uses_tier2_installed_version_contract passed\n'
printf 'evidence: %s\n' "$evidence_dir"
printf 'built Agent Harbor store path: %s\n' "$ah_store_path"
printf 'dotfiles system derivation: %s\n' "$system_drv_path"
