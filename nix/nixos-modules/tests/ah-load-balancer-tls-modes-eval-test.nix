# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Evaluation test of the TLS modes of the Agent Harbor load balancer and of
# the fleet hub's first-boot selection among them
# (specs/One-Click-Cloud-Launchers.md § Automatic TLS Provisioning,
# milestone M2): `tls.mode = "acme" | "internal-ca" | "custom"`.
#
# It evaluates the modules in a set of NixOS configurations and checks, without
# booting a VM or building anything:
#
#   1. acme: the virtual host is the domain, obtains its certificate through
#      NixOS's ACME module (HTTP-01), forces HTTPS with 308 and staples OCSP;
#      the nginx unit carries no credentials;
#   2. internal-ca: the virtual host is nginx's catch-all `_` and the default
#      server (a request for a raw IP reaches it), no ACME certificate exists,
#      the certificate and key are the hub's internal CA files handed to nginx
#      as systemd credentials (the files are not readable by the nginx user),
#      nginx starts after and requires the unit that creates them, and OCSP
#      stapling is off;
#   3. custom: the operator's files are the credentials, and nothing else;
#   4. the evaluation-time refusals (acme without a domain or an email, custom
#      without both files, plain HTTP without a domain);
#   5. the fleet hub selects the mode from its first-boot parameters (custom
#      files, else AH_PUBLIC_DOMAIN, else the internal CA), can be forced, wires
#      the load balancer to its loopback REST listener, and in internal-ca mode
#      creates the CA before the bootstrap token and pins the root's
#      fingerprint into it (`--tls-ca-cert-file`);
#   6. the first-boot unit is skipped once the hub is claimed, so a reboot
#      after the claim still starts the hub;
#   7. without `tls.enable` the hub's units and the load balancer are as before.
#
# Runtime mode (`tls.mode = "runtime"`, milestone M6 stage 3: the OSS Hub
# appliance, whose domain and certificate are known only at boot):
#
#   8. the virtual host is the catch-all default server, serves TLS only
#      (`onlySSL`), requests no ACME certificate, takes its certificate and key
#      as credentials from a fixed slot directory that a provisioning unit
#      fills, and nginx requires and follows that unit; port 80 is a second
#      virtual host whose root location includes a generated fragment (the
#      308 target depends on the domain, known at boot), and the mode is
#      refused without the provisioning unit;
#   9. with `tls.runtime.acmeChallengeRoot` (stage 5, the appliance's ACME
#      client) port 80 serves `/.well-known/acme-challenge/` from that webroot
#      and keeps the 308 redirect for every other path; without it no
#      challenge location exists.
#
# What this cannot show, and what covers it:
#   * that nginx accepts the rendered configuration and serves a certificate
#     over TLS: `ah-load-balancer-test` boots nginx with a certificate
#     (acme mode, with a locally minted certificate in place of Let's
#     Encrypt), and the fleet-hub VM test (`ah-fleet-hub-volume-test`, subtest
#     `tls`) boots the internal-ca path with the real `ah`;
#   * that Let's Encrypt issues a certificate: it needs the public internet and
#     a public DNS name, and no test here contacts an ACME server. NixOS's
#     ACME module (lego) is the implementation; its option wiring is what is
#     verified here, by evaluation only. This is a deliberate limit of M2's
#     offline verification.
#
# Stub justification: `package` is a shell script named `ah`; nothing is built
# or run. What is under test is the modules' rendering.
#
# Run this test with:
#   nix build .#checks.x86_64-linux.ah-load-balancer-tls-modes-eval-test
# or, without a Linux builder, evaluate its findings (an empty string passes):
#   nix eval --raw .#checks.x86_64-linux.ah-load-balancer-tls-modes-eval-test.EVAL_PROBLEMS

{
  pkgs ? import <nixpkgs> { },
  system ? pkgs.stdenv.hostPlatform.system,
}:

let
  inherit (pkgs) lib;

  stub = pkgs.writeShellScriptBin "ah" "exit 0";

  baseSystem = {
    boot.loader.grub.enable = false;
    fileSystems."/" = {
      device = "none";
      fsType = "tmpfs";
    };
    system.stateVersion = "25.05";
  };

  evaluateWith =
    modules:
    (import (pkgs.path + "/nixos/lib/eval-config.nix") {
      inherit system pkgs;
      modules = [ baseSystem ] ++ modules;
    }).config;

  failedAssertions = config: map (a: a.message) (lib.filter (a: !a.assertion) config.assertions);

  check = name: ok: lib.optional (!ok) name;

  # -- The load balancer alone ----------------------------------------------

  lb =
    attrs:
    evaluateWith [
      ../ah-load-balancer.nix
      {
        services.agent-harbor.load-balancer = {
          enable = true;
          backends = [
            {
              address = "127.0.0.1";
              port = 3001;
            }
          ];
        }
        // attrs;
      }
    ];

  acme = lb {
    domain = "ah.example.com";
    tls.acmeEmail = "ops@example.com";
  };
  internal = lb {
    tls.mode = "internal-ca";
    tls.internalCa.provisionUnit = "ah-hub-tls-internal.service";
    tls.internalCa.requiresMountsFor = [ "/var/lib/ah" ];
  };
  custom = lb {
    domain = "hub.example.com";
    tls.mode = "custom";
    tls.custom = {
      certificateFile = "/run/secrets/hub.crt";
      keyFile = "/run/secrets/hub.key";
    };
  };

  runtime = lb {
    tls.mode = "runtime";
    tls.runtime.provisionUnit = "ah-hub-tls-slot.service";
    tls.runtime.requiresMountsFor = [ "/var/lib/ah" ];
  };

  # The runtime mode with an ACME client on the host (the OSS Hub appliance in
  # its `acme` choice): port 80 also answers the HTTP-01 challenge.
  runtimeAcme = lb {
    tls.mode = "runtime";
    tls.runtime.provisionUnit = "ah-hub-tls-slot.service";
    tls.runtime.acmeChallengeRoot = "/run/ah-hub/acme-challenge";
  };

  vhost = config: name: config.services.nginx.virtualHosts.${name};
  nginxUnit = config: config.systemd.services.nginx;
  credentials = config: (nginxUnit config).serviceConfig.LoadCredential or [ ];

  acmeProblems =
    check "acme: the default mode is not acme" (
      acme.services.agent-harbor.load-balancer.tls.mode == "acme"
    )
    ++ check "acme: the certificate is not requested from ACME for the domain" (
      (vhost acme "ah.example.com").enableACME && acme.security.acme.certs ? "ah.example.com"
    )
    ++ check "acme: HTTP is not forced to HTTPS" (vhost acme "ah.example.com").forceSSL
    ++ check "acme: the redirect is not 308" ((vhost acme "ah.example.com").redirectCode == 308)
    ++ check "acme: OCSP stapling is not on" (
      lib.hasInfix "ssl_stapling on;" (vhost acme "ah.example.com").extraConfig
    )
    ++ check "acme: nginx carries credentials" (credentials acme == [ ])
    ++ check "acme: the contact address is not the ACME default" (
      acme.security.acme.defaults.email == "ops@example.com"
    )
    ++ check "acme: ports 80 and 443 are not open" (
      lib.elem 80 acme.networking.firewall.allowedTCPPorts
      && lib.elem 443 acme.networking.firewall.allowedTCPPorts
    )
    ++ check "acme: a catch-all host exists" (!(acme.services.nginx.virtualHosts ? "_"));

  internalProblems =
    check "internal-ca: the host is not the catch-all `_`" (internal.services.nginx.virtualHosts ? "_")
    ++ check "internal-ca: the host is not nginx's default server" (vhost internal "_").default
    ++ check "internal-ca: an ACME certificate is requested" (
      internal.security.acme.certs == { } && !(vhost internal "_").enableACME
    )
    ++ check "internal-ca: HTTP is not forced to HTTPS" (vhost internal "_").forceSSL
    ++ check "internal-ca: the certificate is not a credential" (
      (vhost internal "_").sslCertificate == "/run/credentials/nginx.service/tls.crt"
      && (vhost internal "_").sslCertificateKey == "/run/credentials/nginx.service/tls.key"
    )
    ++ check "internal-ca: nginx does not load the chain and key of the internal CA" (
      lib.sort (a: b: a < b) (credentials internal) == [
        "tls.crt:/var/lib/ah/identity/tls-internal/server-chain.crt"
        "tls.key:/var/lib/ah/identity/tls-internal/server.key"
      ]
    )
    ++ check "internal-ca: nginx does not wait for the unit that creates the certificate" (
      lib.elem "ah-hub-tls-internal.service" (nginxUnit internal).after
      && lib.elem "ah-hub-tls-internal.service" (nginxUnit internal).requires
    )
    ++ check "internal-ca: nginx does not wait for the data volume" (
      lib.elem "/var/lib/ah" ((nginxUnit internal).unitConfig.RequiresMountsFor or [ ])
    )
    ++ check "internal-ca: OCSP stapling is not switched off for a private CA" (
      lib.hasInfix "ssl_stapling off;" (vhost internal "_").extraConfig
      && !(lib.hasInfix "ssl_stapling on;" (vhost internal "_").extraConfig)
    )
    ++ check "internal-ca: ports 80 and 443 are not open" (
      lib.elem 80 internal.networking.firewall.allowedTCPPorts
      && lib.elem 443 internal.networking.firewall.allowedTCPPorts
    )
    ++ check "internal-ca: the redirect is not 308" ((vhost internal "_").redirectCode == 308);

  customProblems =
    check "custom: the host is not the domain" (custom.services.nginx.virtualHosts ? "hub.example.com")
    ++ check "custom: an ACME certificate is requested" (custom.security.acme.certs == { })
    ++ check "custom: the operator's files are not the credentials" (
      lib.sort (a: b: a < b) (credentials custom) == [
        "tls.crt:/run/secrets/hub.crt"
        "tls.key:/run/secrets/hub.key"
      ]
    )
    ++ check "custom: nginx is made to wait for the internal CA" (
      !(lib.elem "ah-hub-tls-internal.service" ((nginxUnit custom).requires or [ ]))
    );

  runtimeProblems =
    check "runtime: the host is not the catch-all `_`" (runtime.services.nginx.virtualHosts ? "_")
    ++ check "runtime: the host is not nginx's default server" (vhost runtime "_").default
    ++ check "runtime: the host does not serve TLS only (port 80 is its own host)" (
      (vhost runtime "_").onlySSL && !(vhost runtime "_").forceSSL
    )
    ++ check "runtime: an ACME certificate is requested" (
      runtime.security.acme.certs == { } && !(vhost runtime "_").enableACME
    )
    ++ check "runtime: the certificate is not a credential" (
      (vhost runtime "_").sslCertificate == "/run/credentials/nginx.service/tls.crt"
      && (vhost runtime "_").sslCertificateKey == "/run/credentials/nginx.service/tls.key"
    )
    ++ check "runtime: nginx does not load the slot's chain and key" (
      lib.sort (a: b: a < b) (credentials runtime) == [
        "tls.crt:/run/ah-hub/tls/fullchain.pem"
        "tls.key:/run/ah-hub/tls/key.pem"
      ]
    )
    ++ check "runtime: nginx does not wait for the slot unit" (
      lib.elem "ah-hub-tls-slot.service" (nginxUnit runtime).after
      && lib.elem "ah-hub-tls-slot.service" (nginxUnit runtime).requires
    )
    ++ check "runtime: nginx does not wait for the data volume" (
      lib.elem "/var/lib/ah" ((nginxUnit runtime).unitConfig.RequiresMountsFor or [ ])
    )
    ++ check "runtime: OCSP stapling is not switched off (no OCSP responder is promised)" (
      lib.hasInfix "ssl_stapling off;" (vhost runtime "_").extraConfig
    )
    ++ check "runtime: the HTTP host does not exist" (
      runtime.services.nginx.virtualHosts ? "ah-load-balancer-http"
    )
    ++ check "runtime: port 80 does not answer through the generated fragment" (
      let
        http = vhost runtime "ah-load-balancer-http";
      in
      lib.hasInfix "include /run/ah-hub/tls/redirect.conf;" http.locations."/".extraConfig
      && http.serverName == "_"
      && http.default
      && !http.enableACME
      && http.addSSL == false
      && http.forceSSL == false
    )
    ++ check "runtime: ports 80 and 443 are not open" (
      lib.elem 80 runtime.networking.firewall.allowedTCPPorts
      && lib.elem 443 runtime.networking.firewall.allowedTCPPorts
    )
    # Without an ACME client on the host port 80 serves no challenge path.
    ++ check "runtime: a challenge location exists without acmeChallengeRoot" (
      !((vhost runtime "ah-load-balancer-http").locations ? "^~ /.well-known/acme-challenge/")
    )
    # With one, the challenge path is answered from the webroot (404 for an
    # unknown token, not a redirect) and every other path is still a 308.
    ++ check "runtime: the HTTP-01 challenge is not served from the webroot" (
      let
        http = vhost runtimeAcme "ah-load-balancer-http";
        challenge = http.locations."^~ /.well-known/acme-challenge/".extraConfig or "";
      in
      lib.hasInfix "root /run/ah-hub/acme-challenge;" challenge
      && lib.hasInfix "try_files $uri =404;" challenge
      && !(lib.hasInfix "return" challenge)
    )
    ++ check "runtime: the 308 redirect is lost when the challenge is served" (
      lib.hasInfix "include /run/ah-hub/tls/redirect.conf;" (
        (vhost runtimeAcme "ah-load-balancer-http").locations."/".extraConfig
      )
    )
    ++ check "runtime: the ACME challenge changed the HTTPS host" (
      (vhost runtimeAcme "_").onlySSL && !(vhost runtimeAcme "_").enableACME
    )
    # The other modes still have no second host.
    ++ check "runtime: another mode grew the HTTP host" (
      !(internal.services.nginx.virtualHosts ? "ah-load-balancer-http")
      && !(acme.services.nginx.virtualHosts ? "ah-load-balancer-http")
    );

  expectFailure =
    name: modules: needle:
    let
      failed = failedAssertions (evaluateWith modules);
    in
    check "refusal: ${name} was accepted" (lib.any (m: lib.hasInfix needle m) failed);

  lbModule = attrs: [
    ../ah-load-balancer.nix
    {
      services.agent-harbor.load-balancer = {
        enable = true;
        backends = [
          {
            address = "127.0.0.1";
            port = 3001;
          }
        ];
      }
      // attrs;
    }
  ];

  lbRefusals =
    expectFailure "acme without a domain" (lbModule {
      tls.acmeEmail = "ops@example.com";
    }) "Domain name is required"
    ++ expectFailure "acme without a contact address" (lbModule {
      domain = "ah.example.com";
    }) "tls.acmeEmail"
    ++ expectFailure "custom without its files" (lbModule {
      domain = "ah.example.com";
      tls.mode = "custom";
    }) "tls.custom.certificateFile"
    ++ expectFailure "plain HTTP without a domain" (lbModule { tls.enable = false; }) "plain-HTTP"
    ++ expectFailure "runtime mode without its provisioning unit" (lbModule {
      tls.mode = "runtime";
    }) "tls.runtime.provisionUnit";

  # -- The fleet hub selects the mode ---------------------------------------------

  hub =
    attrs:
    evaluateWith [
      ../ah-fleet-hub.nix
      {
        services.agent-harbor.fleet-hub = {
          enable = true;
          package = stub;
          gatewayUrl = "https://hub.example.com:9443";
          fleet.listen = "0.0.0.0:9443";
          dataVolume.enable = true;
        }
        // attrs;
      }
    ];
  hubModules = attrs: [
    ../ah-fleet-hub.nix
    {
      services.agent-harbor.fleet-hub = {
        enable = true;
        package = stub;
        gatewayUrl = "https://hub.example.com:9443";
        fleet.listen = "0.0.0.0:9443";
        dataVolume.enable = true;
      }
      // attrs;
    }
  ];

  autoInternal = hub { tls.enable = true; };
  autoAcme = hub {
    tls = {
      enable = true;
      publicDomain = "ah.example.com";
      acmeEmail = "ops@example.com";
    };
  };
  autoCustom = hub {
    tls = {
      enable = true;
      custom = {
        certificateFile = "/run/secrets/hub.crt";
        keyFile = "/run/secrets/hub.key";
      };
    };
  };
  forced = hub {
    tls = {
      enable = true;
      publicDomain = "ah.example.com";
      mode = "internal-ca";
    };
  };
  tlsless = hub { };

  lbMode = config: config.services.agent-harbor.load-balancer.tls.mode;
  firstBootExec = config: config.systemd.services.ah-hub-first-boot.serviceConfig.ExecStart;

  hubProblems =
    check "hub: no domain and no files does not select internal-ca" (
      lbMode autoInternal == "internal-ca"
    )
    ++ check "hub: AH_PUBLIC_DOMAIN does not select acme" (lbMode autoAcme == "acme")
    ++ check "hub: operator certificate files do not select custom" (lbMode autoCustom == "custom")
    ++ check "hub: an explicit mode does not override the choice" (lbMode forced == "internal-ca")
    ++ check "hub: the load balancer does not proxy to the loopback REST listener" (
      autoInternal.services.agent-harbor.load-balancer.backends == [
        {
          address = "127.0.0.1";
          port = 3001;
        }
      ]
    )
    ++ check "hub: the acme domain is not the public domain" (
      autoAcme.services.agent-harbor.load-balancer.domain == "ah.example.com"
    )
    ++ check "hub: the internal CA unit is missing" (
      autoInternal.systemd.services ? ah-hub-tls-internal
    )
    ++
      check
        "hub: the internal CA unit does not create the CA for the state directory and discover addresses"
        (
          let
            exec = autoInternal.systemd.services.ah-hub-tls-internal.serviceConfig.ExecStart;
          in
          lib.hasInfix "server tls-internal --state-dir /var/lib/ah --discover-sans" exec
        )
    ++ check "hub: the internal CA unit does not run as the hub's account on the volume" (
      let
        unit = autoInternal.systemd.services.ah-hub-tls-internal;
      in
      unit.serviceConfig.User == "ah"
      && lib.elem "/var/lib/ah" unit.unitConfig.RequiresMountsFor
      && unit.serviceConfig.Type == "oneshot"
    )
    ++ check "hub: the bootstrap token is not pinned to the root CA" (
      lib.hasInfix "--tls-ca-cert-file /var/lib/ah/identity/tls-internal/root-ca.crt" (
        firstBootExec autoInternal
      )
    )
    ++ check "hub: the first boot does not wait for the CA" (
      lib.elem "ah-hub-tls-internal.service" autoInternal.systemd.services.ah-hub-first-boot.after
      && lib.elem "ah-hub-tls-internal.service" autoInternal.systemd.services.ah-hub-first-boot.requires
    )
    ++ check "hub: the CA unit is not ordered before the token and nginx" (
      let
        before = autoInternal.systemd.services.ah-hub-tls-internal.before;
      in
      lib.elem "ah-hub-first-boot.service" before && lib.elem "nginx.service" before
    )
    ++ check "hub: no weekly renewal timer" (
      autoInternal.systemd.timers.ah-hub-tls-internal-renew.timerConfig.OnCalendar == "weekly"
    )
    ++ check "hub: nginx reads the hub's internal CA files" (
      lib.elem "tls.crt:/var/lib/ah/identity/tls-internal/server-chain.crt" (credentials autoInternal)
    )
    ++ check "hub: acme mode creates an internal CA" (
      !(autoAcme.systemd.services ? ah-hub-tls-internal)
    )
    ++ check "hub: acme mode pins the token to a CA" (
      !(lib.hasInfix "--tls-ca-cert-file" (firstBootExec autoAcme))
    )
    ++ check "hub: custom mode creates an internal CA" (
      !(autoCustom.systemd.services ? ah-hub-tls-internal)
    )
    ++ check "hub: the claimed hub's first boot is not skipped" (
      autoInternal.systemd.services.ah-hub-first-boot.unitConfig.ConditionPathExists
      == "!/var/lib/ah/bootstrap/redeemed.marker"
    )
    ++ check "hub: without tls.enable, nginx, the CA or a pin exist" (
      !tlsless.services.nginx.enable
      && !(tlsless.systemd.services ? ah-hub-tls-internal)
      && !(lib.hasInfix "--tls-ca-cert-file" (firstBootExec tlsless))
    )
    ++ check "hub: the load balancer is enabled without tls" (
      tlsless.services.agent-harbor.load-balancer.enable == false
    );

  hubRefusals =
    expectFailure "TLS with a non-loopback REST listener" (hubModules {
      tls.enable = true;
      rest.host = "0.0.0.0";
    }) "must bind a loopback address"
    ++ expectFailure "acme mode without a contact address" (hubModules {
      tls = {
        enable = true;
        publicDomain = "ah.example.com";
      };
    }) "tls.acmeEmail"
    ++ expectFailure "acme mode forced without a domain" (hubModules {
      tls = {
        enable = true;
        mode = "acme";
        acmeEmail = "ops@example.com";
      };
    }) "tls.publicDomain"
    ++ expectFailure "custom mode forced without files" (hubModules {
      tls = {
        enable = true;
        mode = "custom";
      };
    }) "tls.custom.certificateFile"
    ++ expectFailure "the internal CA without the data volume" [
      ../ah-fleet-hub.nix
      {
        services.agent-harbor.fleet-hub = {
          enable = true;
          package = stub;
          gatewayUrl = "https://hub.example.com:9443";
          tls.enable = true;
        };
      }
    ] "enable dataVolume as well";

  evalProblems =
    acmeProblems
    ++ internalProblems
    ++ customProblems
    ++ runtimeProblems
    ++ lbRefusals
    ++ hubProblems
    ++ hubRefusals;
in
pkgs.runCommand "ah-load-balancer-tls-modes-eval-test"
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
