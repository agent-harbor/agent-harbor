#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# The Home Manager module's activation step hands the user's daemon over on
# macOS as on Linux (specs/Live-Upgrades.md § Fleet Procedure; on 2026-11-05 a
# pin rollout handed over on every Linux host and on no Mac, whose old
# primaries kept running: the step was Linux-only).
#
# For each platform the module is evaluated (eval.nix), and the generated
# activation script is run with stubs for `ah` and `nix-store`, which record
# how they were called. The script must call
# `ah server activate-installed-version` for the package, with the activation
# store and the runtime pin, and register the pin's GC root first. No systemd
# user unit may be declared off Linux.
#
# Stubs, not a real `ah`: what is under test is the module's script, and the
# hand-over it starts is covered by the daemon's own tests
# (crates/ah-cli/tests/daemon_live_upgrade_m2.rs). Runs on any host with nix.

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)
WORK=$(mktemp -d)
LOG="$WORK/test.log"
trap 'rm -rf "$WORK"' EXIT

fail() {
  echo "FAIL: $*" >&2
  echo "log: $LOG ($(wc -c <"$LOG" 2>/dev/null || echo 0) bytes)" >&2
  trap - EXIT
  exit 1
}

# Stubs: each appends its arguments to calls.log.
mkdir -p "$WORK/pkg/bin" "$WORK/nix/bin"
cat >"$WORK/pkg/bin/ah" <<EOF
#!/usr/bin/env bash
printf 'ah %s\n' "\$*" >>"$WORK/calls.log"
printf 'ah-path %s\n' "\$PATH" >>"$WORK/calls.log"
EOF
cat >"$WORK/nix/bin/nix-store" <<EOF
#!/usr/bin/env bash
printf 'nix-store %s\n' "\$*" >>"$WORK/calls.log"
EOF
chmod +x "$WORK/pkg/bin/ah" "$WORK/nix/bin/nix-store"

for platform in darwin linux; do
  is_linux=false
  [ "$platform" = linux ] && is_linux=true
  : >"$WORK/calls.log"
  export HM_EVAL_REPO="$REPO_ROOT" HM_EVAL_PKG="$WORK/pkg" HM_EVAL_NIX_STORE="$WORK/nix/bin/nix-store" HM_EVAL_HOME="$WORK/home-$platform"
  if ! nix eval --impure --json --expr "
    import (builtins.getEnv \"HM_EVAL_REPO\" + \"/tests/nix-home-manager-module/eval.nix\") {
      lib = (builtins.getFlake \"nixpkgs\").lib;
      formats = (builtins.getFlake \"nixpkgs\").legacyPackages.\${builtins.currentSystem}.formats;
      isLinux = $is_linux;
      package = builtins.getEnv \"HM_EVAL_PKG\";
      nixStoreBin = builtins.getEnv \"HM_EVAL_NIX_STORE\";
      home = builtins.getEnv \"HM_EVAL_HOME\";
    }" >"$WORK/eval-$platform.json" 2>>"$LOG"; then
    fail "$platform: the module did not evaluate"
  fi
  {
    echo "== $platform"
    cat "$WORK/eval-$platform.json"
  } >>"$LOG"
  activation=$(nix eval --impure --raw --expr \
    "(builtins.fromJSON (builtins.readFile \"$WORK/eval-$platform.json\")).activation" 2>>"$LOG")
  units=$(nix eval --impure --raw --expr \
    "builtins.concatStringsSep \",\" (builtins.fromJSON (builtins.readFile \"$WORK/eval-$platform.json\")).systemdUnits" 2>>"$LOG")
  failed=$(nix eval --impure --raw --expr \
    "builtins.concatStringsSep \";\" (builtins.fromJSON (builtins.readFile \"$WORK/eval-$platform.json\")).failedAssertions" 2>>"$LOG")
  [ -z "$failed" ] || fail "$platform: failed assertions: $failed"
  if [ "$platform" = darwin ] && [ -n "$units" ]; then
    fail "darwin: a systemd user unit is declared: $units"
  fi

  # Run the generated step as Home Manager would, with its own HOME and USER,
  # then report the PATH a later step would see: Home Manager joins every
  # step into one script, so the step must not change it.
  before_path="$PATH"
  after_path=$(HOME="$WORK/home-$platform" USER=hm-test bash -euo pipefail -c "$activation"'
    printf "%s" "$PATH"' 2>>"$LOG") ||
    fail "$platform: the activation step failed"
  [ "$after_path" = "$before_path" ] ||
    fail "$platform: the activation step changed the PATH of the steps after it"
  echo "-- calls:" >>"$LOG"
  cat "$WORK/calls.log" >>"$LOG"

  grep -q "^nix-store --add-root .* --indirect --realise $WORK/pkg\$" "$WORK/calls.log" ||
    fail "$platform: the runtime pin's GC root was not registered"
  grep -q "^ah server activate-installed-version --installed-version-dir $WORK/pkg .*--activation-store .*--runtime-pin " "$WORK/calls.log" ||
    fail "$platform: the activation step did not hand the daemon over"
  # On macOS the successor (and its sessions) take the step's PATH: it must
  # be the user's ordinary one, not Home Manager's minimal activation PATH.
  if [ "$platform" = darwin ]; then
    grep -q "^ah-path .*:/usr/bin:/bin:.*:/opt/homebrew/bin:" "$WORK/calls.log" ||
      fail "darwin: the hand-over runs without the user's ordinary PATH"
  fi
done

echo "ok: the activation step hands the daemon over on darwin and linux"
