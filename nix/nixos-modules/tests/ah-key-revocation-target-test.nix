# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# KBR-M2 and KBR-M9: a target's sshd follows two authorities' revocation lists
# (`specs/Sandboxing/Key-Broker.md` § "Blocking a computer").
#
# One VM: sshd trusting two user CAs (for alice, only once each one's list
# is in), the fetcher from
# `../ah-key-revocation-target.nix`, and a static server for the lists. The
# CAs, list keys and certificates are made inside the VM by the test script.
#
# The script records one line per check in $out/results.tsv
# (`<test>\t<check>\tPASS|FAIL\t<detail>`) and fails only when the VM itself
# cannot run; crates/ah-key-revocation/tests/vm_e2e.rs reads them.
#
#   nix-build nix/nixos-modules/tests/ah-key-revocation-target-test.nix \
#     --arg fetchBinary <path> \
#     --arg runtimeLibraryPath '[ <store paths the binary links against> ]'
{
  repo ? ../../..,
  system ? builtins.currentSystem,
  pkgs ? (builtins.getFlake "git+file://${toString repo}").inputs.nixpkgs.legacyPackages.${system},
  fetchBinary,
  runtimeLibraryPath ? [ ],
}:

let
  lib = pkgs.lib;
  makeTest = (import (pkgs.path + "/nixos/lib/testing-python.nix") { inherit pkgs system; }).makeTest;

  fetch = builtins.path {
    path = fetchBinary;
    name = "ah-key-revocation-fetch";
  };
  # The binary was linked in the development shell against these store
  # paths; naming them puts them, with their closures, in the VM.
  runtimeLibraries = map (path: builtins.storePath (toString path)) runtimeLibraryPath;
  testPackage = pkgs.runCommand "ah-key-revocation-test-package" { } ''
    mkdir -p "$out/bin" "$out/share"
    cp ${fetch} "$out/bin/ah-key-revocation-fetch"
    chmod 0555 "$out/bin/"*
    printf '%s\n' ${lib.concatStringsSep " " runtimeLibraries} > "$out/share/runtime-library-path"
  '';
  keys = "/var/lib/ah-test/keys";
in
makeTest {
  name = "ah-key-revocation-target";

  nodes.machine =
    { config, ... }:
    {
      imports = [ ../ah-key-revocation-target.nix ];

      virtualisation.memorySize = 1024;

      users.users.alice = {
        isNormalUser = true;
        uid = 1000;
      };
      users.users.bob = {
        isNormalUser = true;
        uid = 1001;
      };
      # The forged-line test's client reaches sshd through socat.
      environment.systemPackages = [ pkgs.socat ];

      services.openssh = {
        enable = true;
        settings = {
          PasswordAuthentication = false;
          KbdInteractiveAuthentication = false;
          PermitRootLogin = "no";
        };
        extraConfig = ''
          TrustedUserCAKeys /var/lib/ah-test/user-cas.pub
        '';
      };

      services.agent-harbor.key-revocation-target = {
        enable = true;
        package = testPackage;
        # The test fetches by hand; the timer only adds rounds.
        interval = "1h";
        # The lists govern alice's logins only, and her CAs come from the
        # fetcher's CA file; bob's from the file above.
        account = "alice";
        trustedUserCAKeys = true;
        authorities.a = {
          url = "http://127.0.0.1:8080/a.txt";
          caKey = "${keys}/ca-a.pub";
          listKeyFile = "${keys}/list-a.pub";
        };
        authorities.b = {
          url = "http://127.0.0.1:8080/b.txt";
          caKey = "${keys}/ca-b.pub";
          listKeyFile = "${keys}/list-b.pub";
        };
      };

      # The same server twice more: logging to stderr, whose lines reach the
      # journal through the listener's stream; and started by its socket for
      # each connection (sshd -i), whose process pid 1 starts.
      systemd.services.ah-test-sshd-stderr = {
        after = [ "sshd.service" ];
        serviceConfig.ExecStart = "${config.services.openssh.package}/bin/sshd -D -e -p 2222 -o PidFile=none -f /etc/ssh/sshd_config";
      };
      systemd.sockets.ah-test-sshd-inetd = {
        wantedBy = [ "sockets.target" ];
        listenStreams = [ "2223" ];
        socketConfig.Accept = true;
      };
      systemd.services."ah-test-sshd-inetd@" = {
        after = [ "sshd.service" ];
        serviceConfig = {
          ExecStart = "-${config.services.openssh.package}/bin/sshd -i -f /etc/ssh/sshd_config";
          StandardInput = "socket";
          StandardError = "journal";
        };
      };

      # Any static server will do: the lists are signed.
      systemd.services.ah-test-lists = {
        serviceConfig.ExecStart = "${pkgs.python3}/bin/python3 -m http.server 8080 --bind 127.0.0.1 --directory /srv/lists";
      };
      systemd.tmpfiles.rules = [
        "d /srv/lists 0755 root root -"
        "d ${keys} 0700 root root -"
      ];
    };

  testScript = builtins.readFile ./ah-key-revocation-target-test.py;
}
