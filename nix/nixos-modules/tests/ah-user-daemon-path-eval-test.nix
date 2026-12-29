# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Evaluation test: the per-user startup service finds the host tools the
# daemon starts by name (specs/Packaging.md, "The per-user startup service").
#
# A NixOS unit that declares no `path` gets systemd's minimal default
# (coreutils, findutils, grep, sed, systemd). The daemon then finds no `git`,
# records an empty baseline for every session, and `ah session files` and
# `ah session diff` are empty. A hand-over keeps the fault, because the
# successor inherits its predecessor's PATH (specs/Live-Upgrades.md, OD-18).
#
# The PATH is read from the evaluated unit, and `git` and `ssh` are looked up
# in its store directories the way the daemon looks them up. The directories
# outside the store (profiles) do not exist in a build, so they are checked by
# name and cannot satisfy the lookup.
#
# Stub justification: `package` is a shell script named `ah`; nothing is run.
# Only what the module generates is under test.
#
#   nix build .#checks.x86_64-linux.ah-user-daemon-path-eval-test

{
  pkgs ? import <nixpkgs> { },
  system ? pkgs.stdenv.hostPlatform.system,
}:

let
  stub = pkgs.writeShellScriptBin "ah" "exit 0";

  config =
    (import (pkgs.path + "/nixos/lib/eval-config.nix") {
      inherit system pkgs;
      modules = [
        ../ah-user-daemon.nix
        {
          boot.loader.grub.enable = false;
          fileSystems."/" = {
            device = "none";
            fsType = "tmpfs";
          };
          system.stateVersion = "25.05";
          services.agent-harbor.user-daemon = {
            enable = true;
            package = stub;
          };
        }
      ];
    }).config;
in
pkgs.runCommand "ah-user-daemon-path-eval-test"
  {
    UNIT_PATH = config.systemd.user.services.agent-harbor-daemon.environment.PATH;
  }
  ''
    fail=0
    # Guard: the evaluated value is a PATH, so a miss below is a real miss.
    case ":$UNIT_PATH:" in
      *-coreutils-*/bin:*) ;;
      *) echo "not the unit's PATH: $UNIT_PATH" >&2; exit 1 ;;
    esac
    for tool in git ssh; do
      if ! (PATH="$UNIT_PATH"; type -P "$tool" >/dev/null); then
        echo "the startup service has no $tool on its PATH: $UNIT_PATH" >&2
        fail=1
      fi
    done
    for dir in %h/.nix-profile/bin /etc/profiles/per-user/%u/bin /run/current-system/sw/bin; do
      case ":$UNIT_PATH:" in
        *":$dir:"*) ;;
        *) echo "the startup service's PATH lacks $dir: $UNIT_PATH" >&2; fail=1 ;;
      esac
    done
    [ "$fail" = 0 ] || exit 1
    touch "$out"
  ''
