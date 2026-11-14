#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# check-darwin-user-activation.sh
#
# Guards the macOS system-level contract for the per-user daemon handoff
# (specs/Packaging.md "Activation Procedure", specs/Daemon-Hot-Upgrades.md
# "Nix", Fleet Procedure): a `darwin-rebuild switch` runs as root and can never
# reach a user's daemon, so the module must not run
# `ah server activate-installed-version` from the root activation. It installs a
# run-once LaunchAgent for the primary user instead; nix-darwin loads a changed
# user agent inside that user's GUI session (`launchctl asuser`), and a pin bump
# changes the agent's plist, so the handoff runs once per bump, as the user.
#
# NO MOCKS of the module system: the module is evaluated by the real nix-darwin
# the flake locks (nixos-modules' `nix-darwin`), for aarch64-darwin, from any
# host (evaluation only; nothing is built). The two package roots are plain
# derivations standing in for two pins; only their store paths are read.
#
# What must hold, for `darwinModules.agent-harbor` and `darwinModules.ah-user-daemon`:
#   1. The root activation does not run activate-installed-version.
#   2. The agent `agent-harbor-activate-installed-version` exists, runs at load,
#      does not restart, abandons its process group (launchd would otherwise kill
#      the successor daemon when the job exits), and raises the open-file limit
#      (macOS's soft default of 256 let a daemon die with "Too many open files").
#   3. Its arguments are the generic activation command for the package root.
#   4. A different package root gives a different agent definition (nix-darwin
#      reloads it, which runs the handoff); the same root gives the same one
#      (a switch that moves nothing hands nothing over).
#   5. nix-darwin installs it as a user agent (environment.userLaunchAgents).
#   6. The daemon's own agent (stable plist, not reloaded on a pin bump) is
#      unchanged by the root.
#
# Usage: scripts/check-darwin-user-activation.sh   (or: just check-darwin-user-activation)

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
LOCK="$REPO_ROOT/flake.lock"
AGENT="agent-harbor-activate-installed-version"

failures=0
fail() {
  echo "FAIL: $*" >&2
  failures=$((failures + 1))
}

node=$(jq -r '.nodes["nixos-modules"].inputs["nix-darwin"] as $n | .nodes[$n].locked | "\(.owner) \(.repo) \(.rev) \(.narHash)"' "$LOCK")
read -r owner repo rev nar_hash <<<"$node"
[ -n "${rev:-}" ] || { echo "no locked nix-darwin in $LOCK" >&2; exit 2; }

evaluate() { # <module attr: agent-harbor|ah-user-daemon>
  nix eval --impure --json --expr '
    let
      nd = builtins.getFlake "github:'"$owner/$repo/$rev"'?narHash='"${nar_hash//+/%2B}"'";
      pkgs = nd.inputs.nixpkgs.legacyPackages.aarch64-darwin;
      root = name: pkgs.runCommand "agent-harbor-${name}" { } "mkdir -p $out/bin";
      moduleFile = if "'"$1"'" == "agent-harbor" then /. + "'"$REPO_ROOT"'/nix/darwin-module.nix"
                   else /. + "'"$REPO_ROOT"'/nix/darwin-modules/ah-user-daemon.nix";
      enable = pkg: if "'"$1"'" == "agent-harbor"
        then { services.agent-harbor = { enable = true; package = pkg; }; }
        else { services.agent-harbor.user-daemon = { enable = true; package = pkg; }; };
      system = pkg: nd.lib.darwinSystem {
        system = "aarch64-darwin";
        modules = [
          moduleFile
          ({ ... }: {
            system.primaryUser = "test";
            system.stateVersion = 6;
            users.users.test.home = "/Users/test";
            nixpkgs.hostPlatform = "aarch64-darwin";
          })
          (enable pkg)
        ];
      };
      view = pkg: let c = (system pkg).config; in {
        root = toString pkg;
        rootScript = c.system.activationScripts.script.text;
        agents = builtins.mapAttrs (_: a: a.serviceConfig) c.launchd.user.agents;
        userLaunchAgents = builtins.attrNames c.environment.userLaunchAgents;
      };
    in { a = view (root "a"); a2 = view (root "a"); b = view (root "b"); }
  '
}

check_module() {
  local module="$1" out
  if ! out=$(evaluate "$module" 2>"$REPO_ROOT/target/darwin-user-activation-$module.err" || true) || [ -z "$out" ]; then
    fail "$module: evaluation failed ($(tail -n 3 "$REPO_ROOT/target/darwin-user-activation-$module.err" 2>/dev/null | tr '\n' ' '))"
    return
  fi
  jq -e '.a.rootScript | contains("server activate-installed-version") | not' <<<"$out" >/dev/null ||
    fail "$module: the root activation runs activate-installed-version (it cannot reach a user's daemon)"
  jq -e --arg n "$AGENT" '.a.agents[$n] | (.Label == "com.agent-harbor.activate-installed-version") and (.RunAtLoad == true) and (.KeepAlive == null) and (.AbandonProcessGroup == true) and ((.SoftResourceLimits.NumberOfFiles // 0) >= 4096)' <<<"$out" >/dev/null ||
    fail "$module: $AGENT must run at load, not keep alive, abandon its process group and set NumberOfFiles >= 4096"
  jq -e --arg n "$AGENT" '.a as $a | $a.agents[$n].ProgramArguments | .[0] == ($a.root + "/bin/ah") and (.[1:5] == ["server","activate-installed-version","--installed-version-dir",$a.root]) and (index("--storage-mode") as $i | .[$i+1] == "external-immutable") and (index("--runtime-channel") as $i | .[$i+1] == "nix") and (index("--activation-store") != null) and (index("--runtime-pin") != null)' <<<"$out" >/dev/null ||
    fail "$module: $AGENT does not run the generic activation command for the package root"
  jq -e --arg n "$AGENT" '.a.agents[$n].ProgramArguments != .b.agents[$n].ProgramArguments' <<<"$out" >/dev/null ||
    fail "$module: a new package root does not change $AGENT's arguments (nix-darwin would not reload it, so no handoff)"
  jq -e --arg n "$AGENT" '.a.agents[$n] == .a2.agents[$n]' <<<"$out" >/dev/null ||
    fail "$module: the same package root changes $AGENT (a switch that moves nothing would hand over)"
  jq -e '.a.userLaunchAgents | index("com.agent-harbor.activate-installed-version.plist") != null' <<<"$out" >/dev/null ||
    fail "$module: $AGENT is not installed as a user agent (environment.userLaunchAgents)"
  jq -e '.a.agents["agent-harbor-daemon"].SoftResourceLimits.NumberOfFiles >= 4096' <<<"$out" >/dev/null ||
    if [ "$module" = "agent-harbor" ]; then fail "$module: the daemon agent has no open-file limit of 4096 (macOS defaults to 256)"; fi
  if [ "$module" = "agent-harbor" ]; then
    jq -e '(.a.agents["agent-harbor-daemon"].ProgramArguments | type == "array") and .a.agents["agent-harbor-daemon"] == .b.agents["agent-harbor-daemon"]' <<<"$out" >/dev/null ||
      fail "$module: the daemon agent changes with the pin (or is missing) (nix-darwin would reload and restart the live daemon)"
  fi
}

mkdir -p "$REPO_ROOT/target"
check_module agent-harbor
check_module ah-user-daemon

if [ "$failures" -ne 0 ]; then
  echo "check-darwin-user-activation: $failures failure(s)" >&2
  exit 1
fi
echo "check-darwin-user-activation: ok"
