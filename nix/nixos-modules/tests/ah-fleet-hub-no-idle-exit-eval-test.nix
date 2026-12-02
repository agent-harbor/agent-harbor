# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Evaluation test: a fleet hub never exits on its own, and systemd restarts it
# if it does.
#
# `ah server start --no-access-point-loop` shuts itself down, with exit status
# 0, once `daemon.idle-timeout-secs` (86400 by default, specs/Configuration.md)
# passes with no client, executor or session. A hub that has no executor
# enrolled is exactly that, so home-pc's hub exited cleanly 24 hours to the
# second after it started and stayed down: the unit's `Restart=on-failure`
# does not restart a clean exit. A hub serves its clients for as long as it
# runs, so the module passes `--idle-timeout 0` (idle shutdown off) and
# restarts the unit whatever the exit status.
#
# The `Restart=` value is read from the evaluated unit. The flag is checked in
# the start script the unit executes, the one place the module composes the
# server's argument vector, by building that script (a stub `ah` is the only
# thing it references).
#
# Stub justification: `package` is a shell script named `ah`; nothing is run.
# Only what the module generates is under test, so a VM boot would add
# nothing but minutes.
#
#   nix build .#checks.x86_64-linux.ah-fleet-hub-no-idle-exit-eval-test

{
  pkgs ? import <nixpkgs> { },
  system ? pkgs.stdenv.hostPlatform.system,
}:

let
  inherit (pkgs) lib;

  stub = pkgs.writeShellScriptBin "ah" "exit 0";

  config =
    (import (pkgs.path + "/nixos/lib/eval-config.nix") {
      inherit system pkgs;
      modules = [
        ../ah-fleet-hub.nix
        {
          boot.loader.grub.enable = false;
          fileSystems."/" = {
            device = "none";
            fsType = "tmpfs";
          };
          system.stateVersion = "25.05";
          services.agent-harbor.fleet-hub = {
            enable = true;
            package = stub;
            gatewayUrl = "https://hub.example.com:9443";
            fleet.listen = "0.0.0.0:9443";
          };
        }
      ];
    }).config;

  unit = config.systemd.services.ah-fleet-hub.serviceConfig;

  evalProblems = lib.optional (
    unit.Restart != "always"
  ) ''the unit restarts on "${unit.Restart}", not "always": a clean exit leaves the hub down'';
in
pkgs.runCommand "ah-fleet-hub-no-idle-exit-eval-test"
  {
    EVAL_PROBLEMS = lib.concatStringsSep "\n" evalProblems;
    START_SCRIPT = unit.ExecStart;
  }
  ''
    problems="$EVAL_PROBLEMS"
    # The two arguments are adjacent: `--idle-timeout 0` (the module escapes
    # each argument, and `0` needs no quoting).
    if ! grep -q -e ' --idle-timeout 0 ' "$START_SCRIPT"; then
      problems="''${problems:+$problems
    }the start script does not pass --idle-timeout 0: the hub exits cleanly after daemon.idle-timeout-secs with no client"
    fi
    if [ -n "$problems" ]; then
      printf '%s\n' "$problems" >&2
      exit 1
    fi
    touch "$out"
  ''
