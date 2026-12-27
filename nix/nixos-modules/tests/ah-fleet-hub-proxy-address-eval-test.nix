# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Evaluation test of the address the fleet hub's own nginx connects from
# (`services.agent-harbor.fleet-hub.tls.proxyAddress`). It evaluates the hub
# module in every configuration that puts nginx in front of the hub and checks,
# without booting a VM or building anything:
#
#   1. the address nginx binds (`proxy_bind`) is the one address the hub's
#      managed configuration lists in `webui.trusted-proxies`, it is not the
#      address every local process uses, and the list is pinned, so a
#      `trusted-proxies` in the hub's own `config.toml` cannot replace it;
#   2. the managed configuration sets nothing else, so an operator's other
#      `[webui]` keys keep their values;
#   3. the hub is bound to and ordered after the unit that restricts the
#      address, nginx is ordered after it, and that unit is started again when
#      its process dies and then starts the hub;
#   4. without `tls.enable` none of this exists;
#   5. the refusals: a backend nginx cannot reach from an IPv4 loopback address
#      (`::1`, `localhost`), an unusable `tls.proxyAddress`, an environment that
#      points the hub away from the managed configuration, and a kernel without
#      nftables table owners.
#
# What it cannot show, and `ah-fleet-hub-proxy-address-test` (a VM) does: that
# the hub and the kernel act on it.
#
# Stub justification: `package` is a shell script named `ah`; nothing is built
# or run. What is under test is the modules' rendering.
#
# Run this test with:
#   nix build .#checks.x86_64-linux.ah-fleet-hub-proxy-address-eval-test
# or, without a Linux builder, evaluate its findings (an empty string passes):
#   nix eval --raw .#checks.x86_64-linux.ah-fleet-hub-proxy-address-eval-test.EVAL_PROBLEMS

{
  pkgs ? import <nixpkgs> { },
  system ? pkgs.stdenv.hostPlatform.system,
}:

let
  inherit (pkgs) lib;

  stub = pkgs.writeShellScriptBin "ah" "exit 0";
  ruleUnit = "ah-hub-proxy-address.service";

  evaluate =
    hubAttrs: extra:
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
            dataVolume.enable = true;
          };
        }
        { services.agent-harbor.fleet-hub = hubAttrs; }
        extra
      ];
    }).config;

  check = name: ok: lib.optional (!ok) name;

  acmeTls = {
    enable = true;
    publicDomain = "ah.example.com";
    acmeEmail = "ops@example.com";
  };

  # Every way the module puts nginx in front of the hub.
  configurations = {
    internal-ca = evaluate { tls.enable = true; } { };
    acme = evaluate { tls = acmeTls; } { };
    acme-without-volume = evaluate {
      dataVolume.enable = lib.mkForce false;
      tls = acmeTls;
    } { };
    custom = evaluate {
      tls = {
        enable = true;
        custom = {
          certificateFile = "/run/secrets/hub.crt";
          keyFile = "/run/secrets/hub.key";
        };
      };
    } { };
    runtime-selection = evaluate {
      runtimeSelection.enable = true;
      tls.enable = true;
    } { };
    postgresql = evaluate {
      database.backend = "postgresql";
      tls.enable = true;
    } { };
    own-account = evaluate {
      user = "operator";
      group = "users";
      tls.enable = true;
    } { };
    nftables-firewall = evaluate { tls.enable = true; } {
      networking.nftables = {
        enable = true;
        flushRuleset = true;
      };
    };
  };

  # The addresses in nginx's `proxy_bind` statements for the hub.
  sourceAddresses =
    config:
    let
      hosts = lib.attrValues config.services.nginx.virtualHosts;
      toHub = lib.filter (location: location.proxyPass == "http://agent_harbor_backend") (
        lib.concatMap (host: lib.attrValues host.locations) hosts
      );
      bound =
        location:
        let
          match = builtins.match ".*proxy_bind ([^;]*);.*" (
            lib.replaceStrings [ "\n" ] [ " " ] location.extraConfig
          );
        in
        if match == null then null else lib.head match;
    in
    map bound toHub;

  managedFile = config: "agent-harbor/users/${config.services.agent-harbor.fleet-hub.user}.toml";
  managed =
    config:
    let
      file = config.environment.etc.${managedFile config} or null;
    in
    if file == null then { } else builtins.fromTOML file.text;

  configurationProblems = lib.concatLists (
    lib.mapAttrsToList (
      name: config:
      let
        p = message: "${name}: ${message}";
        settings = managed config;
        trusted = settings.webui.trusted-proxies or [ ];
        sources = sourceAddresses config;
        hub = config.systemd.services.ah-fleet-hub;
        rule = config.systemd.services.ah-hub-proxy-address or { };
      in
      check (p "nginx has no location that proxies to the hub (the check is vacuous)") (sources != [ ])
      ++ check (p "the trusted addresses are not nginx's source address") (
        trusted != [ ] && lib.all (source: trusted == [ source ]) sources
      )
      ++ check (p "the hub trusts the address every local process uses") (!(lib.elem "127.0.0.1" trusted))
      ++ check (p "the trusted address is not pinned") (
        (settings.enforced or [ ]) == [ "webui.trusted-proxies" ]
      )
      ++ check (p "the managed configuration sets more than the trusted address") (
        removeAttrs settings [ "enforced" ] == {
          webui.trusted-proxies = trusted;
        }
      )
      ++ check (p "a change of the address does not restart the hub") (hub.restartTriggers != [ ])
      ++ check (p "the unit that restricts the address does not exist") (
        config.systemd.services ? ah-hub-proxy-address
      )
      ++ check (p "the hub is not bound to and ordered after that unit") (
        lib.elem ruleUnit hub.bindsTo && lib.elem ruleUnit hub.after
      )
      ++ check (p "that unit does not come back, and the hub with it, when its process dies") (
        (rule.serviceConfig.Restart or "") == "always"
        && lib.elem "ah-fleet-hub.service" (rule.wants or [ ])
      )
      ++ check (p "that unit starts a hub the operator has stopped") (
        !(lib.elem "ah-fleet-hub.service" (rule.upholds or [ ]))
      )
      ++ check (p "nginx is not ordered after that unit") (
        lib.elem ruleUnit config.systemd.services.nginx.after
      )
      ++ map (a: p "assertion failed: ${a.message}") (lib.filter (a: !a.assertion) config.assertions)
    ) configurations
  );

  # `tls.proxyAddress` moves both sides. Read through `or` so that a module
  # without the option is a finding and not an evaluation error.
  hasOption = configurations.internal-ca.services.agent-harbor.fleet-hub.tls ? proxyAddress;
  moved = evaluate {
    tls = {
      enable = true;
      proxyAddress = "127.9.8.7";
    };
  } { };
  optionProblems =
    if !hasOption then
      [ "option: tls.proxyAddress does not exist" ]
    else
      check "option: tls.proxyAddress does not move nginx's address" (
        sourceAddresses moved == [ "127.9.8.7" ]
      )
      ++ check "option: tls.proxyAddress does not move the trusted address" (
        (managed moved).webui.trusted-proxies == [ "127.9.8.7" ]
      );

  tlsless = evaluate { } { };
  tlslessProblems =
    check "without tls: the hub is told to trust an address" (managed tlsless == { })
    ++ check "without tls: the unit that restricts the address exists" (
      !(tlsless.systemd.services ? ah-hub-proxy-address)
    )
    ++ check "without tls: the hub is bound to that unit" (
      !(lib.elem ruleUnit tlsless.systemd.services.ah-fleet-hub.bindsTo)
    );

  refused =
    name: config: needle:
    check "refusal: ${name} was accepted" (
      lib.any (a: !a.assertion && lib.hasInfix needle a.message) config.assertions
    );
  withTls = attrs: evaluate (lib.recursiveUpdate { tls.enable = true; } attrs) { };

  # A kernel of which only the version is read; nothing is built. NixOS passes
  # its patches with `kernel.override`, which has to keep the version.
  onKernel =
    version: hubAttrs: extra:
    evaluate hubAttrs {
      imports = [ extra ];
      boot.kernelPackages = lib.mkForce (
        pkgs.linuxPackages.extend (
          _: previous:
          let
            kernel = previous.kernel // {
              inherit version;
              override = _: kernel;
            };
          in
          {
            inherit kernel;
          }
        )
      );
    };
  kernelNeedle = "needs Linux 5.12 or newer";
  accepted =
    name: config:
    check "kernel: ${name} was refused" (
      !(lib.any (a: !a.assertion && lib.hasInfix kernelNeedle a.message) config.assertions)
    );
  kernelProblems =
    refused "Linux 5.11.22" (onKernel "5.11.22" { tls.enable = true; } { }) kernelNeedle
    ++ accepted "Linux 5.12" (onKernel "5.12" { tls.enable = true; } { })
    ++ accepted "Linux 5.11.22 without tls" (onKernel "5.11.22" { } { })
    ++ accepted "Linux 5.11.22 in a container" (
      onKernel "5.11.22" { tls.enable = true; } { boot.isContainer = true; }
    );

  refusalProblems =
    refused "a backend on ::1" (withTls { rest.host = "::1"; }) "set rest.host to 127.0.0.1"
    ++ refused "a backend on localhost" (withTls {
      rest.host = "localhost";
    }) "set rest.host to 127.0.0.1"
    ++ refused "a managed configuration elsewhere" (withTls {
      environment.AH_MANAGED_CONFIG = "/etc/other.toml";
    }) "AH_MANAGED_CONFIG"
    ++ lib.optionals hasOption (
      lib.concatMap
        (
          address:
          refused "the proxy address ${address}" (withTls {
            tls.proxyAddress = address;
          }) "tls.proxyAddress must be"
        )
        [
          "127.0.0.1"
          "192.0.2.1"
          "127.0.0.256"
          "127.0.0.0"
          "127.255.255.255"
          "::1"
          "127.0.0.2; deny all"
        ]
    );

  evalProblems =
    configurationProblems ++ optionProblems ++ tlslessProblems ++ refusalProblems ++ kernelProblems;
in
pkgs.runCommand "ah-fleet-hub-proxy-address-eval-test"
  {
    EVAL_PROBLEMS = lib.concatStringsSep "\n" evalProblems;
  }
  ''
    if [ -n "$EVAL_PROBLEMS" ]; then
      printf 'the fleet hub does not trust exactly the address its nginx uses:\n%s\n' "$EVAL_PROBLEMS" >&2
      exit 1
    fi
    touch "$out"
  ''
