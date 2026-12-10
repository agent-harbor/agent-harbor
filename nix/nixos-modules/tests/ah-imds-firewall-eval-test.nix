# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Evaluation test of the IMDS-leak guard of the NixOS session images
# (specs/Cloud-VM-Bootstrap-Wire.md § 6; nix/nixos-modules/ah-imds-firewall.nix
# and nix/ah-linux-nixos-base.nix).
#
# It evaluates the four session image configurations that
# nix/sc27-base-images.nix exports (the Incus rootfs and the QEMU disk image,
# x86_64-linux and aarch64-linux), without booting a VM and without building
# anything, and checks that each:
#
#   1. carries `ah-imds-firewall.service`, wanted by sysinit.target, outside
#      the default dependencies, before network-pre.target, the bootstrap
#      oneshot and the enrollment daemon;
#   2. runs it as a oneshot that stays active, running the repository's
#      installer (scripts/install-imds-firewall.sh) with iptables on its PATH;
#   3. exempts exactly the spec's accounts that the image declares: the
#      enrollment daemon's (`ah-enroll`).
#
# It also checks the module's options on the base module: with the SPIRE
# agent the image exempts its account too (`spire` with ./spire-agent.nix,
# `spire-agent` with nixpkgs' own module where nixpkgs has one), and turning
# the guard off removes the unit.
#
# Run by the flake, it reads the configurations the flake exports. Run outside
# it, it evaluates nix/sc27-base-images.nix itself against the given nixpkgs,
# with the flake's `ah` packages replaced by a stub: no option the test reads
# depends on them. What evaluation cannot show (that the chain is installed at
# boot and rejects a non-exempt account) needs a boot of the image; see
# scripts/test_install_imds_firewall.py for the installer itself.
#
# Run this test with:
#   nix build .#checks.x86_64-linux.ah-imds-firewall-eval-test
# or, without building anything, print its findings (an empty string passes):
#   nix eval --raw .#checks.x86_64-linux.ah-imds-firewall-eval-test.EVAL_PROBLEMS
# or, outside the flake, against a nixpkgs on NIX_PATH:
#   nix eval --raw --impure --expr \
#     '(import ./nix/nixos-modules/tests/ah-imds-firewall-eval-test.nix { }).EVAL_PROBLEMS'

{
  pkgs ? import <nixpkgs> { },
  system ? pkgs.stdenv.hostPlatform.system,
  # The flake's `nixosConfigurations`, so that the session images are checked
  # exactly as the flake exports them. Null outside the flake.
  configurations ? null,
}:

let
  inherit (pkgs) lib;

  stub = pkgs.writeShellScriptBin "ah" "exit 0";
  stubPackages = {
    ah = stub;
    agentharborfs-daemon = stub;
    agentharborfs-interpose-shim = stub;
  };

  # nix/sc27-base-images.nix as flake-parts calls it, with `pkgs`'s nixpkgs as
  # the flake's `nixpkgs` input and the stub as the flake's packages.
  standaloneConfigurations =
    (import ../../sc27-base-images.nix {
      inherit lib;
      inputs.nixpkgs.lib.nixosSystem = args: import (pkgs.path + "/nixos/lib/eval-config.nix") args;
      self = { };
      withSystem = _system: perSystem: perSystem { self'.packages = stubPackages; };
    }).flake.nixosConfigurations;

  sessionImages = if configurations == null then standaloneConfigurations else configurations;

  sessionImageNames = [
    "ah-linux-nixos-base-x86_64-linux"
    "ah-linux-nixos-base-aarch64-linux"
    "ah-linux-nixos-base-qemu-x86_64-linux"
    "ah-linux-nixos-base-qemu-aarch64-linux"
  ];

  # The base module on a container substrate, for the option checks.
  evaluate =
    modules:
    (import (pkgs.path + "/nixos/lib/eval-config.nix") {
      inherit system;
      pkgs = pkgs.appendOverlays [ (_final: _prev: stubPackages) ];
      modules = [
        ../../ah-linux-nixos-base.nix
        { boot.isContainer = true; }
      ]
      ++ modules;
    }).config;

  # nixpkgs' own SPIRE agent module, in the releases that have one. It
  # declares the options ./spire-agent.nix declares, so the two cannot be
  # imported together.
  nixpkgsSpireAgent = "services/security/spire/agent.nix";
  hasNixpkgsSpireAgent = builtins.pathExists (pkgs.path + "/nixos/modules/${nixpkgsSpireAgent}");

  check = name: ok: lib.optional (!ok) name;

  perConfiguration =
    {
      name,
      config,
      exempt,
    }:
    let
      p = what: "${name}: ${what}";
      units = config.systemd.services;
      unit = units.ah-imds-firewall;
      users = lib.splitString " " unit.environment.AH_IMDS_ALLOWED_USERS;
    in
    if config == null then
      [ (p "the flake exports no such configuration") ]
    else if !(units ? ah-imds-firewall) then
      [ (p "ah-imds-firewall.service is missing") ]
    else
      check (p "not wanted by sysinit.target") (lib.elem "sysinit.target" unit.wantedBy)
      ++ check (p "keeps the default dependencies") (unit.unitConfig.DefaultDependencies == false)
      ++ lib.concatMap (later: check (p "not ordered before ${later}") (lib.elem later unit.before)) [
        "network-pre.target"
        "ah-bootstrap-from-carrier.service"
        "ah-enrollment-daemon.service"
      ]
      ++ check (p "not a oneshot that stays active") (
        unit.serviceConfig.Type == "oneshot" && unit.serviceConfig.RemainAfterExit
      )
      ++ check (p "does not run scripts/install-imds-firewall.sh") (
        lib.hasSuffix "-install-imds-firewall" (toString unit.serviceConfig.ExecStart)
      )
      ++ check (p "iptables is not on its PATH") (
        lib.any (package: lib.getName package == "iptables") unit.path
      )
      ++ check (p "exempts ${toString users}, not ${toString exempt}") (users == exempt)
      ++ check (p "exempts an account the image does not declare") (
        lib.all (user: config.users.users ? ${user}) users
      );

  configurations' =
    map (name: {
      inherit name;
      config = sessionImages.${name}.config or null;
      exempt = [ "ah-enroll" ];
    }) sessionImageNames
    ++ [
      {
        name = "base module with the SPIRE agent of ./spire-agent.nix";
        config = evaluate [
          ../spire-agent.nix
          {
            # A no-op on a nixpkgs without its own SPIRE agent module.
            disabledModules = [ nixpkgsSpireAgent ];
            services.spire.agent.enable = true;
          }
        ];
        exempt = [
          "ah-enroll"
          "spire"
        ];
      }
    ]
    ++ lib.optional hasNixpkgsSpireAgent {
      name = "base module with nixpkgs' SPIRE agent";
      config = evaluate [ { services.spire.agent.enable = true; } ];
      exempt = [
        "ah-enroll"
        "spire-agent"
      ];
    };

  disabled = evaluate [ { services.agent-harbor.imds-firewall.enable = false; } ];

  evalProblems =
    lib.concatMap perConfiguration configurations'
    ++ check "turning the guard off keeps the unit" (!(disabled.systemd.services ? ah-imds-firewall));
in
pkgs.runCommand "ah-imds-firewall-eval-test"
  {
    EVAL_PROBLEMS = lib.concatStringsSep "\n" evalProblems;
  }
  ''
    if [ -n "$EVAL_PROBLEMS" ]; then
      printf '%s\n' "$EVAL_PROBLEMS" >&2
      exit 1
    fi
    touch "$out"
  ''
