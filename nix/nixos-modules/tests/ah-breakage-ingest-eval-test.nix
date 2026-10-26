# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Evaluation test of the breakage ingestion service module
# (services.agent-harbor.breakage-ingest; specs/Breakage-Ingestion-API.md
# § Running the service, § Database and roles, § IP addresses, § Retention
# and deletion; milestone BI7).
#
# It evaluates the module in a set of NixOS configurations and checks,
# without booting a VM or building anything:
#
#   1. the four units run the four subcommands as four distinct system users,
#      the migrations ordered before the rest, the retention job on an hourly
#      timer;
#   2. the process separation of spec § Running the service: the ingest unit's
#      environment holds no JWT secret, no triage login and no secrets file
#      shared with another unit; only the triage unit reads the JWT secret;
#   3. the database logins: each unit's URL names its own role over the UNIX
#      socket with no password (local mode), each system user is mapped to
#      exactly that role and pg_hba.conf admits the four roles by peer only;
#      with an external database each unit reads its own EnvironmentFile and
#      no URL is rendered;
#   4. the front proxy: the ingest origin's access log format names no client
#      address, no forwarded-for header and no query string; the origin
#      routes exactly the three ingest routes (no /metrics, no operator
#      route) and replaces X-Forwarded-For with the peer address, which the
#      service trusts from loopback only; the operator origin listens on
#      internal addresses only, denies all but the operator networks and
#      never routes /metrics;
#   5. the evaluation-time refusals: a triage process without its secrets
#      file or issuer, a secret in the Nix store, an ingest secrets file
#      shared with the triage unit, an unspecified triage listener, an ingest
#      listener off loopback behind the proxy, a proxy without a domain or
#      without its loopback trusted proxy, an operator origin on 0.0.0.0, on
#      the public domain or without networks, an external database without
#      URLs.
#
# Stub justification: `package` is a shell script named `ah-breakage-ingest`;
# nothing is built or run. The properties under test are the module's
# rendering; the binary's own handling of these variables is covered by the
# crate's tests (tests/processes.rs runs the real binary's subcommands with
# these environments) and the end-to-end test client_e2e_pg.rs.
#
# Run this test with:
#   nix build .#checks.x86_64-linux.ah-breakage-ingest-eval-test
# or, without a Linux builder, evaluate its findings (an empty string passes):
#   nix eval --raw .#checks.x86_64-linux.ah-breakage-ingest-eval-test.EVAL_PROBLEMS

{
  pkgs ? import <nixpkgs> { },
  system ? pkgs.stdenv.hostPlatform.system,
}:

let
  inherit (pkgs) lib;

  stub = pkgs.writeShellScriptBin "ah-breakage-ingest" "exit 0";

  base = {
    boot.loader.grub.enable = false;
    fileSystems."/" = {
      device = "none";
      fsType = "tmpfs";
    };
    system.stateVersion = "25.05";
    security.acme = {
      acceptTerms = true;
      defaults.email = "ops@example.com";
    };
    services.agent-harbor.breakage-ingest = {
      enable = true;
      package = stub;
      triage.jwtIssuer = "https://platform.example.com";
      triage.secretsFile = "/run/agent-harbor/breakage-triage.env";
    };
  };

  evaluate =
    module:
    (import (pkgs.path + "/nixos/lib/eval-config.nix") {
      inherit system pkgs;
      modules = [
        ../ah-breakage-ingest.nix
        base
        module
      ];
    }).config;

  failedAssertions = config: map (a: a.message) (lib.filter (a: !a.assertion) config.assertions);

  set = attrs: { services.agent-harbor.breakage-ingest = attrs; };

  withProxies = set {
    frontProxy.ingest = {
      enable = true;
      domain = "breakage-ingest.example.com";
    };
    frontProxy.triage = {
      enable = true;
      domain = "breakage-triage.ops.example.internal";
      listenAddresses = [ "10.0.0.5" ];
      allowedNetworks = [
        "10.0.0.0/8"
        "fd00::/8"
      ];
    };
  };

  external = set {
    database.createLocally = false;
    ingest.secretsFile = "/run/agent-harbor/breakage-ingest.env";
    retention.secretsFile = "/run/agent-harbor/breakage-retention.env";
    migrate.secretsFile = "/run/agent-harbor/breakage-migrate.env";
  };

  # -- Configurations ------------------------------------------------------

  localConfig = evaluate withProxies;
  externalConfig = evaluate external;

  service = config: name: config.systemd.services.${name};
  unitNames = {
    ingest = "agent-harbor-breakage-ingest";
    triage = "agent-harbor-breakage-triage";
    retention = "agent-harbor-breakage-retention";
    migrate = "agent-harbor-breakage-migrate";
  };

  # -- Helpers -------------------------------------------------------------

  check = name: ok: lib.optional (!ok) name;

  expectFailure =
    name: module: needle:
    let
      failed = failedAssertions (evaluate module);
    in
    lib.optional (
      !lib.any (m: lib.hasInfix needle m) failed
    ) "${name}: expected a failed assertion containing '${needle}', got: ${builtins.toJSON failed}";

  expectNoFailure =
    name: config:
    let
      failed = failedAssertions config;
    in
    lib.optional (failed != [ ]) "${name}: unexpected failed assertions: ${builtins.toJSON failed}";

  envOf = config: unit: (service config unitNames.${unit}).environment;
  scOf = config: unit: (service config unitNames.${unit}).serviceConfig;

  # The variables of the operator plane the ingest process must never hold.
  operatorVars = [
    "AH_JWT_SECRET"
    "BREAKAGE_TRIAGE_DATABASE_URL"
  ];

  # -- 1, 2, 3: units, separation and logins (local mode) -------------------

  subcommandProblems = lib.concatLists (
    lib.mapAttrsToList
      (
        unit: command:
        check "${unit}: ExecStart is not '<package>/bin/ah-breakage-ingest ${command}'" (
          (scOf localConfig unit).ExecStart == "${stub}/bin/ah-breakage-ingest ${command}"
        )
      )
      {
        ingest = "serve-ingest";
        triage = "serve-triage";
        retention = "retention";
        migrate = "migrate";
      }
  );

  usersOf = config: map (unit: (scOf config unit).User) (lib.attrNames unitNames);

  localUrls = {
    ingest = {
      var = "BREAKAGE_INGEST_DATABASE_URL";
      url = "postgresql:///breakage?host=/run/postgresql&user=breakage_ingest";
    };
    triage = {
      var = "BREAKAGE_TRIAGE_DATABASE_URL";
      url = "postgresql:///breakage?host=/run/postgresql&user=breakage_triage";
    };
    retention = {
      var = "BREAKAGE_RETENTION_DATABASE_URL";
      url = "postgresql:///breakage?host=/run/postgresql&user=breakage_retention";
    };
    migrate = {
      var = "BREAKAGE_MIGRATE_DATABASE_URL";
      url = "postgresql:///breakage?host=/run/postgresql&user=breakage_migrator";
    };
  };

  # Each unit has its own URL and no other unit's.
  urlProblems = lib.concatLists (
    lib.mapAttrsToList (
      unit: expected:
      let
        env = envOf localConfig unit;
        others = lib.filter (var: var != expected.var) (map (u: u.var) (lib.attrValues localUrls));
      in
      check "${unit}: ${expected.var} is not the peer-authenticated URL of its role" (
        (env.${expected.var} or null) == expected.url
      )
      ++ check "${unit}: holds another unit's database URL" (!lib.any (var: env ? ${var}) others)
    ) localUrls
  );

  ingestEnv = envOf localConfig "ingest";
  ingestSc = scOf localConfig "ingest";
  triageSc = scOf localConfig "triage";
  pg = localConfig.services.postgresql;

  separationProblems =
    check "ingest: holds an operator-plane variable" (!lib.any (var: ingestEnv ? ${var}) operatorVars)
    ++ check "ingest: reads an EnvironmentFile in local mode" (!(ingestSc ? EnvironmentFile))
    ++ check "triage: does not read its secrets file" (
      triageSc.EnvironmentFile == "/run/agent-harbor/breakage-triage.env"
    )
    ++ check "triage: AH_JWT_ISSUER not rendered" (
      (envOf localConfig "triage").AH_JWT_ISSUER == "https://platform.example.com"
    )
    ++ check "triage: listens off loopback by default" (
      (envOf localConfig "triage").BREAKAGE_TRIAGE_LISTEN == "127.0.0.1:8091"
    )
    ++ check "retention, migrate: read an EnvironmentFile in local mode" (
      !((scOf localConfig "retention") ? EnvironmentFile)
      && !((scOf localConfig "migrate") ? EnvironmentFile)
    )
    ++ check "the four units do not run as four distinct users" (
      lib.length (lib.unique (usersOf localConfig)) == 4
    )
    ++ check "no unit may run as root or postgres" (
      !lib.any (
        user:
        lib.elem user [
          "root"
          "postgres"
        ]
      ) (usersOf localConfig)
    )
    ++ check "ingest: does not wait for the migrations" (
      lib.elem "agent-harbor-breakage-migrate.service" (service localConfig unitNames.ingest).requires
    )
    ++ check "triage: does not wait for the migrations" (
      lib.elem "agent-harbor-breakage-migrate.service" (service localConfig unitNames.triage).requires
    )
    ++ check "retention: timer is not hourly" (
      localConfig.systemd.timers.agent-harbor-breakage-retention.timerConfig.OnCalendar == "hourly"
    )
    ++ check "retention: has no timer unit wanted by timers.target" (
      lib.elem "timers.target" localConfig.systemd.timers.agent-harbor-breakage-retention.wantedBy
    )
    ++ check "retention: runs as a long-lived service" (
      (scOf localConfig "retention").Type == "oneshot"
    )
    ++ check "ingest: trusted proxies are not the loopback front proxy" (
      ingestEnv.BREAKAGE_INGEST_TRUSTED_PROXIES == "127.0.0.1,::1"
    )
    ++ check "ingest: listens off loopback" (ingestEnv.BREAKAGE_INGEST_LISTEN == "127.0.0.1:8090")
    ++ check "pg_ident.conf does not map each system user to exactly its role" (
      lib.all (line: lib.hasInfix line pg.identMap) [
        "breakage breakage-ingest breakage_ingest"
        "breakage breakage-triage breakage_triage"
        "breakage breakage-retention breakage_retention"
        "breakage breakage-migrate breakage_migrator"
      ]
    )
    ++ check "pg_hba.conf does not admit the four roles by peer on the breakage database" (
      lib.all (role: lib.hasInfix "local breakage ${role} peer map=breakage" pg.authentication) [
        "breakage_ingest"
        "breakage_triage"
        "breakage_retention"
        "breakage_migrator"
      ]
    )
    ++ check "pg_hba.conf admits a breakage role by password" (
      !lib.hasInfix "breakage_ingest md5" pg.authentication
      && !lib.hasInfix "breakage_ingest scram" pg.authentication
    )
    ++ check "db-roles: the maintenance login is not created in breakage_owner" (
      lib.hasInfix "CREATE ROLE breakage_retention LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE IN ROLE breakage_owner" localConfig.systemd.services.agent-harbor-breakage-db-roles.script
    )
    ++ check "db-init: the migration login is a superuser or the database is open to PUBLIC" (
      let
        script = localConfig.systemd.services.agent-harbor-breakage-db-init.script;
      in
      lib.hasInfix "CREATE ROLE breakage_migrator LOGIN NOSUPERUSER NOCREATEDB CREATEROLE" script
      && lib.hasInfix "REVOKE ALL ON DATABASE breakage FROM PUBLIC" script
    );

  # -- 3: external database --------------------------------------------------

  externalProblems =
    lib.concatLists (
      lib.mapAttrsToList
        (
          unit: file:
          check "external ${unit}: EnvironmentFile is not its own file" (
            (scOf externalConfig unit).EnvironmentFile == file
          )
          ++ check "external ${unit}: renders a database URL" (
            !lib.any (var: (envOf externalConfig unit) ? ${var}) (map (u: u.var) (lib.attrValues localUrls))
          )
        )
        {
          ingest = "/run/agent-harbor/breakage-ingest.env";
          triage = "/run/agent-harbor/breakage-triage.env";
          retention = "/run/agent-harbor/breakage-retention.env";
          migrate = "/run/agent-harbor/breakage-migrate.env";
        }
    )
    ++ check "external: enables PostgreSQL on the host" (!externalConfig.services.postgresql.enable)
    # Without a front proxy the variable is absent, not empty: the binary
    # refuses an empty value ("invalid value ''", clap does not treat it as
    # unset), so an empty one would keep serve-ingest from starting.
    ++ check "external: trusted proxies rendered without a front proxy" (
      !((envOf externalConfig "ingest") ? BREAKAGE_INGEST_TRUSTED_PROXIES)
    );

  # -- 4: the front proxy ------------------------------------------------------

  nginx = localConfig.services.nginx;
  ingestHost = nginx.virtualHosts."breakage-ingest.example.com";
  triageHost = nginx.virtualHosts."breakage-triage.ops.example.internal";

  # The log_format line of the ingest origin.
  formatLine = lib.findFirst (lib.hasInfix "log_format breakage_ingest") "" (
    lib.splitString "\n" nginx.commonHttpConfig
  );

  # Every vhost nginx serves under the ingest origin's name (`serverName`,
  # or the attribute name when it is null, as nixpkgs renders it).
  ingestNameHosts = lib.filter (host: host != null) (
    lib.mapAttrsToList (
      name: host:
      if (if host.serverName != null then host.serverName else name) == "breakage-ingest.example.com" then
        host
      else
        null
    ) nginx.virtualHosts
  );
  plainHost = lib.findFirst (host: !host.onlySSL) null ingestNameHosts;

  ingestLocations = lib.attrNames ingestHost.locations;
  ingestProxied = lib.filter (name: ingestHost.locations.${name}.proxyPass != null) ingestLocations;

  proxyProblems =
    check "ingest origin: no log_format breakage_ingest" (formatLine != "")
    ++
      lib.concatMap
        (
          variable:
          check "ingest origin: the access log format records ${variable}" (!lib.hasInfix variable formatLine)
        )
        [
          "$remote_addr"
          "$binary_remote_addr"
          "$realip_remote_addr"
          "$http_x_forwarded_for"
          "$proxy_add_x_forwarded_for"
          "$http_"
          "$request_uri"
          "$args"
          "$query_string"
          "$request "
          "$request\""
          "$remote_user"
        ]
    ++ check "ingest origin: the access log does not use the address-free format" (
      lib.hasInfix "access_log /var/log/nginx/breakage-ingest.access.log breakage_ingest;" ingestHost.extraConfig
    )
    ++ check "ingest origin: the error log records request-level messages (they carry the client address)" (
      lib.hasInfix "error_log stderr emerg;" ingestHost.extraConfig
    )
    ++ check "ingest origin: the HTTPS vhost is not HTTPS-only" (
      ingestHost.onlySSL && !ingestHost.forceSSL && !ingestHost.addSSL
    )
    # Every server block nginx renders for the origin's name logs without the
    # client address. `forceSSL`/`addSSL` would make nixpkgs render a port-80
    # block (the redirect) without the vhost's extraConfig, logged by the
    # http-level default `combined` format: refused for every vhost of the
    # name, and the plain-HTTP side must be a vhost of its own.
    ++ check "ingest origin: no vhost serves its name over plain HTTP itself" (
      lib.length ingestNameHosts == 2 && lib.all (host: !host.forceSSL && !host.addSSL) ingestNameHosts
    )
    ++ check "ingest origin: a vhost of its name does not use the address-free logging" (
      lib.all (
        host:
        lib.hasInfix "access_log /var/log/nginx/breakage-ingest.access.log breakage_ingest;" host.extraConfig
        && lib.hasInfix "error_log stderr emerg;" host.extraConfig
      ) ingestNameHosts
    )
    ++ check "ingest origin: no plain-HTTP vhost (redirect and ACME challenge)" (
      plainHost != null
      && !plainHost.onlySSL
      && plainHost.locations."/".return == "301 https://breakage-ingest.example.com$request_uri"
      && plainHost.locations ? "^~ /.well-known/acme-challenge/"
      &&
        lib.hasInfix "root /var/lib/acme/acme-challenge;"
          plainHost.locations."^~ /.well-known/acme-challenge/".extraConfig
    )
    ++ check "ingest origin: the plain-HTTP vhost proxies something" (
      plainHost != null
      && lib.all (location: location.proxyPass == null) (lib.attrValues plainHost.locations)
    )
    ++ check "ingest origin: proxies something other than the three ingest routes" (
      lib.sort lib.lessThan ingestProxied == [
        "= /api/v1/breakage-reports"
        "= /api/v1/breakage-reports/installations"
        "= /api/v1/breakage-reports/installations/self"
      ]
    )
    ++ check "ingest origin: '/' is not a 404" (ingestHost.locations."/".return == "404")
    ++ check "ingest origin: names a metrics or operator route" (
      !lib.any (name: lib.hasInfix "metrics" name || lib.hasInfix "operator" name) ingestLocations
    )
    ++ lib.concatMap (
      name:
      let
        location = ingestHost.locations.${name};
      in
      check "${name}: not proxied to the ingest listener" (location.proxyPass == "http://127.0.0.1:8090")
      ++ check "${name}: X-Forwarded-For is not replaced by the peer address" (
        lib.hasInfix "proxy_set_header X-Forwarded-For $remote_addr;" location.extraConfig
      )
      ++ check "${name}: the recommended settings would append a second X-Forwarded-For" (
        !location.recommendedProxySettings
      )
    ) ingestProxied
    ++ check "operator origin: listens on an address other than the internal one" (
      lib.all (listen: listen.addr == "10.0.0.5") triageHost.listen && triageHost.listen != [ ]
    )
    ++ check "operator origin: does not deny all but the operator networks" (
      lib.hasInfix "allow 10.0.0.0/8;\nallow fd00::/8;\ndeny all;" triageHost.extraConfig
    )
    ++ check "operator origin: routes /metrics" (triageHost.locations."= /metrics".return == "404")
    ++ check "operator origin: does not route the triage API to the triage listener" (
      triageHost.locations."/operator/v1/breakage/".proxyPass == "http://127.0.0.1:8091"
    )
    ++ check "operator origin: '/' is not a 404" (triageHost.locations."/".return == "404");

  # -- 5: refusals -------------------------------------------------------------

  refusalProblems =
    expectFailure "triage without secrets file" (set {
      triage.secretsFile = lib.mkForce null;
    }) "triage.secretsFile"
    ++ expectFailure "triage without issuer" (set {
      triage.jwtIssuer = lib.mkForce "";
    }) "triage.jwtIssuer"
    ++ expectFailure "secret in the store" (set {
      triage.secretsFile = lib.mkForce "${builtins.storeDir}/0000-leaked.env";
    }) "outside the Nix store"
    ++ expectFailure "relative secret" (set {
      triage.secretsFile = lib.mkForce "secrets/triage.env";
    }) "outside the Nix store"
    ++ expectFailure "shared ingest and triage file" {
      imports = [ external ];
      services.agent-harbor.breakage-ingest.ingest.secretsFile =
        lib.mkForce "/run/agent-harbor/breakage-triage.env";
    } "the ingest unit's own file"
    ++ expectFailure "external without URLs" (set {
      database.createLocally = false;
    }) "createLocally = false"
    ++ expectFailure "local with an ingest secrets file" (set {
      ingest.secretsFile = "/run/agent-harbor/breakage-ingest.env";
    }) "peer authentication"
    ++ expectFailure "unspecified triage listener" (set {
      triage.listen = "0.0.0.0:8091";
    }) "unspecified address"
    ++ expectFailure "unspecified IPv6 triage listener" (set {
      triage.listen = "[::]:8091";
    }) "unspecified address"
    ++ expectFailure "malformed listener" (set { triage.listen = "8091"; }) "host:port"
    ++ expectFailure "ingest off loopback behind the proxy" {
      imports = [ withProxies ];
      services.agent-harbor.breakage-ingest.ingest.listen = "0.0.0.0:8090";
    } "loopback address"
    ++ expectFailure "proxy without domain" (set {
      frontProxy.ingest.enable = true;
    }) "frontProxy.ingest.domain"
    ++ expectFailure "proxy without loopback trusted proxy" {
      imports = [ withProxies ];
      services.agent-harbor.breakage-ingest.ingest.trustedProxies = [ "192.0.2.1" ];
    } "trustedProxies"
    ++ expectFailure "operator origin on 0.0.0.0" {
      imports = [ withProxies ];
      services.agent-harbor.breakage-ingest.frontProxy.triage.listenAddresses = lib.mkForce [ "0.0.0.0" ];
    } "internal listenAddresses"
    ++ expectFailure "operator origin without networks" {
      imports = [ withProxies ];
      services.agent-harbor.breakage-ingest.frontProxy.triage.allowedNetworks = lib.mkForce [ ];
    } "internal listenAddresses"
    ++ expectFailure "operator origin on the public domain" {
      imports = [ withProxies ];
      services.agent-harbor.breakage-ingest.frontProxy.triage.domain =
        lib.mkForce "breakage-ingest.example.com";
    } "must not be the public ingest origin"
    ++ expectFailure "operator origin without the triage process" {
      imports = [ withProxies ];
      services.agent-harbor.breakage-ingest.triage.enable = false;
    } "internal listenAddresses";

  evalProblems =
    expectNoFailure "local with proxies" localConfig
    ++ expectNoFailure "external" externalConfig
    ++ subcommandProblems
    ++ urlProblems
    ++ separationProblems
    ++ externalProblems
    ++ proxyProblems
    ++ refusalProblems;
in
pkgs.runCommand "ah-breakage-ingest-eval-test"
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
