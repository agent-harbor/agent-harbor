# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# util-linux's flock(1), and nothing else from util-linux.
#
# scripts/install-git-hooks.sh serialises hook installs with flock(1), which
# the kernel releases however its holder dies; without it the script falls back
# to a mkdir lock that a killed holder leaves behind. macOS ships no flock(1),
# so the dev shell carries this on every platform (nixpkgs builds util-linux's
# flock for Darwin too).
#
# Only flock is exposed: the rest of util-linux on PATH would shadow the
# system's tools -- on NixOS its mount and umount would hide the setuid
# wrappers (see AH_TEST_UTIL_LINUX_BIN in nix/devshell.nix), and on macOS its
# renice, logger, getopt or hexdump would replace the BSD ones.
{ pkgs }:
pkgs.runCommand "flock-only-${pkgs.util-linux.version}"
  {
    meta = {
      description = "util-linux's flock(1) alone";
      mainProgram = "flock";
      inherit (pkgs.util-linux.meta) license platforms;
    };
  }
  ''
    mkdir -p $out/bin
    ln -s ${pkgs.util-linux.bin}/bin/flock $out/bin/flock
  ''
