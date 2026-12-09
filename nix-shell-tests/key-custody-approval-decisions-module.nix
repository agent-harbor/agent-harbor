# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# APR-AREQ13, APR-AREQ14 and APR-AREQ15 of specs/Interactive-Login-Requests.md:
# evaluate the `services.agent-harbor.key-custody.approvalDecisions` option of
# the key-custody NixOS module and assert its contract.
#
#   1. Off by default: the broker serves no decision keys, sees no TPM
#      (PrivateDevices), joins no `tss` group, and no polkit rule is added.
#   2. On (per host, with the served person named): the broker is started at
#      boot with `--decision-keys`; it reaches `/dev/tpmrm0` and nothing else
#      of /dev through the `tss` group; the person's user is in `tss`
#      (APR-AREQ13); the host's TPM support is on; polkit is on, and the broker's
#      uid alone may ask polkit about another process
#      (`org.freedesktop.policykit.check-authorization`); the rest of the
#      hardening stands (AF_UNIX only: the system bus is a Unix socket).
#   3. On without a served person is an evaluation error.
#
# Run with:
#
#   nix eval -f nix-shell-tests/key-custody-approval-decisions-module.nix
#
# Returns "ok" iff every assertion passes. A pure module evaluation: no VM and
# no root. Switching a host to it (`nixos-rebuild switch`) is the operator's.

let
  pkgsPath =
    if (builtins.tryEval <nixpkgs>).success then
      <nixpkgs>
    else
      builtins.fetchTarball {
        url = "https://github.com/NixOS/nixpkgs/archive/nixos-unstable.tar.gz";
      };

  pkgs = import pkgsPath { system = builtins.currentSystem; };
  lib = pkgs.lib;

  stubAh = pkgs.writeShellScriptBin "ah" ''
    echo "stub ah binary for nix-shell-tests/key-custody-approval-decisions-module.nix"
    exit 0
  '';

  evalWith =
    extra:
    import (pkgsPath + "/nixos/lib/eval-config.nix") {
      system = builtins.currentSystem;
      modules = [
        ../nix/nixos-modules/ah-key-custody.nix
        (
          { ... }:
          {
            system.stateVersion = "24.11";
            users.users.alice = {
              isNormalUser = true;
            };
            services.agent-harbor.key-custody = {
              package = stubAh;
            }
            // extra;
          }
        )
      ];
    };

  off = evalWith { };
  on = evalWith {
    servedUser = "alice";
    approvalDecisions.enable = true;
  };
  onWithoutPerson = evalWith { approvalDecisions.enable = true; };

  offUnit = off.config.systemd.services.ah-key-custody.serviceConfig;
  onUnit = on.config.systemd.services.ah-key-custody.serviceConfig;
  groupsOf = config: user: config.users.users.${user}.extraGroups or [ ];
  # Only this module's assertions: a bare evaluation also fails NixOS's own
  # (no root file system, no boot loader), which say nothing about this one.
  failedAssertions =
    config: builtins.filter (a: !a.assertion && lib.hasInfix "key-custody" a.message) config.assertions;

  check = name: ok: if ok then true else throw "APR-AREQ13..15 assertion failed: ${name}";

  checks = [
    (check "off: no --decision-keys" (!(lib.hasInfix "--decision-keys" offUnit.ExecStart)))
    (check "off: PrivateDevices stays on" (offUnit.PrivateDevices == true))
    (check "off: the broker is not in tss" (
      !(builtins.elem "tss" (groupsOf off.config "ah-key-custody"))
    ))
    (check "off: the person is not put in tss" (!(builtins.elem "tss" (groupsOf off.config "alice"))))
    (check "off: no polkit rule for the broker" (
      !(lib.hasInfix "ah-key-custody" off.config.security.polkit.extraConfig)
    ))

    (check "on: --decision-keys" (lib.hasInfix "--decision-keys" onUnit.ExecStart))
    (check "on: started at boot" (
      builtins.elem "multi-user.target" on.config.systemd.services.ah-key-custody.wantedBy
    ))
    (check "on: the TPM resource manager only" (
      onUnit.PrivateDevices == false
      && onUnit.DevicePolicy == "closed"
      && onUnit.DeviceAllow == [ "/dev/tpmrm0 rw" ]
    ))
    (check "on: the broker reaches the TPM through tss" (
      builtins.elem "tss" onUnit.SupplementaryGroups
      && builtins.elem "tss" (groupsOf on.config "ah-key-custody")
    ))
    (check "on: the person's user is in tss (APR-AREQ13)" (
      builtins.elem "tss" (groupsOf on.config "alice")
    ))
    (check "on: the host's TPM support is on" (on.config.security.tpm2.enable == true))
    (check "on: polkit is on" (on.config.security.polkit.enable == true))
    (check "on: only the broker may ask polkit about another process" (
      lib.hasInfix "org.freedesktop.policykit.check-authorization" on.config.security.polkit.extraConfig
      && lib.hasInfix ''subject.user == "ah-key-custody"'' on.config.security.polkit.extraConfig
    ))
    (check "on: still AF_UNIX only" (onUnit.RestrictAddressFamilies == [ "AF_UNIX" ]))
    (check "on: still no ambient capability" (onUnit.AmbientCapabilities == [ ]))
    (check "on: no failed module assertion" (failedAssertions on.config == [ ]))

    (check "on without a served person: refused" (failedAssertions onWithoutPerson.config != [ ]))
  ];
in
if builtins.all (x: x == true) checks then "ok" else throw "unreachable"
