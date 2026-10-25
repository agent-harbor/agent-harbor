# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# NixOS module for the breakage ingestion service (`ah-breakage-ingest`,
# platform/crates/ah-breakage-ingest; specs/Breakage-Ingestion-API.md
# § Running the service, § Storage, § IP addresses, § Retention and deletion;
# milestone BI7).
#
# It deploys, on one host:
#
# - `serve-ingest` (unit agent-harbor-breakage-ingest): the public ingest
#   routes, as the `breakage_ingest` login, behind the front proxy. Its
#   environment never holds the platform JWT secret or the triage login (the
#   binary refuses to start if it does);
# - `serve-triage` (unit agent-harbor-breakage-triage): the operator triage
#   routes and `/metrics`, as the `breakage_triage` login, with the platform
#   JWT secret, on an internal listener only;
# - `retention` (unit + timer agent-harbor-breakage-retention): one run of the
#   retention job every hour, as the maintenance login (a member of
#   `breakage_owner`);
# - `migrate` (unit agent-harbor-breakage-migrate): the append-only
#   migrations, as the migration login, ordered before the three above;
# - optionally the database on the host's PostgreSQL (`database.createLocally`)
#   with the four distinct logins, authenticated by peer credentials over the
#   UNIX socket, so no database password exists at all;
# - optionally the front proxy (nginx): the public ingest origin, whose access
#   log has no client address, no query string and no header, and which
#   routes only the three ingest routes; and the internal operator origin,
#   bound to internal addresses, limited to the operator networks, which never
#   routes `/metrics` (the local scraper reads it from the loopback listener).
#
# Every process runs as its own system user, so a defect in the public ingest
# path can neither read the triage process's environment nor log in as
# another role.
#
# The hosted ingest origin's name is Open Question 1 of the spec; nothing here
# names one. Secrets (the platform JWT secret, and the database URLs of an
# external PostgreSQL) are read by systemd from EnvironmentFiles outside the
# Nix store and never reach a command line or a derivation.
#
# The package: there is no `pkgs.ah-breakage-ingest` derivation yet, for the
# reason recorded at `ah-admin-api-binary` in nix/packages.nix (the crate's
# registry dependencies are in platform/Cargo.lock, not the product lock, and
# `inputs.platform` follows the platform's `dev`, which does not carry the
# crate yet). A deployment passes the binary it built from the platform
# workspace as `package`.

{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.services.agent-harbor.breakage-ingest;
  db = cfg.database;
  proxy = cfg.frontProxy;

  binary = "${cfg.package}/bin/ah-breakage-ingest";

  # The four system users. Peer authentication maps each to exactly one
  # database role.
  users = {
    ingest = "breakage-ingest";
    triage = "breakage-triage";
    retention = "breakage-retention";
    migrate = "breakage-migrate";
  };

  # The roles the migrations create (breakage_ingest, breakage_triage) and the
  # two logins the deployment creates (the migrator and the maintenance
  # login), spec § Database and roles.
  roles = {
    ingest = "breakage_ingest";
    triage = "breakage_triage";
    retention = db.retentionLogin;
    migrate = db.migratorLogin;
  };

  # A URL with no secret: the socket directory and the role; peer
  # authentication proves the role. The role goes in the `user` parameter:
  # sqlx 0.8 refuses a user name with an empty host (`postgresql://role@/db`,
  # "empty host"), the form libpq would accept.
  socketUrl = role: "postgresql:///${db.name}?host=${db.socketDirectory}&user=${role}";

  # The URL variable each subcommand reads (`--database-url-env` defaults).
  urlVar = {
    ingest = "BREAKAGE_INGEST_DATABASE_URL";
    triage = "BREAKAGE_TRIAGE_DATABASE_URL";
    retention = "BREAKAGE_RETENTION_DATABASE_URL";
    migrate = "BREAKAGE_MIGRATE_DATABASE_URL";
  };

  # The local URL of `unit` when the database is on this host.
  localUrlEnv =
    unit: lib.optionalAttrs db.createLocally { ${urlVar.${unit}} = socketUrl roles.${unit}; };

  # The host part of a `host:port` listen address, without IPv6 brackets.
  listenHost =
    listen:
    let
      bracketed = builtins.match "[[]([0-9A-Fa-f:.]*)[]]:[0-9]+" listen;
      plain = builtins.match "([^:]*):[0-9]+" listen;
    in
    if bracketed != null then
      builtins.head bracketed
    else if plain != null then
      builtins.head plain
    else
      null;

  isUnspecified =
    host:
    lib.elem host [
      "0.0.0.0"
      "::"
      "0:0:0:0:0:0:0:0"
    ];

  isLoopback = host: host == "::1" || host == "localhost" || lib.hasPrefix "127." (toString host);

  # A secret file must be an absolute runtime path, never a store path (a
  # path literal would copy the secret into the world-readable store).
  validSecretPath =
    path: path == null || (lib.hasPrefix "/" path && !(lib.hasPrefix builtins.storeDir path));

  postgresql = config.services.postgresql.package;
  psql = "${postgresql}/bin/psql";

  # When the repository's own PostgreSQL module is enabled it pins the whole
  # pg_hba.conf at priority 10; the peer lines must then be added at the same
  # priority to survive the merge, before its catch-all `scram-sha-256` line.
  ahPostgresqlEnabled = lib.attrByPath [
    "services"
    "agent-harbor"
    "postgresql"
    "enable"
  ] false config;

  hbaLines = lib.concatMapStrings (
    unit: "local ${db.name} ${roles.${unit}} peer map=${db.identMapName}\n"
  ) (lib.attrNames roles);

  identLines = lib.concatMapStrings (unit: "${db.identMapName} ${users.${unit}} ${roles.${unit}}\n") (
    lib.attrNames roles
  );

  # The front proxy's access log format of the ingest origin: time, method,
  # path WITHOUT the query string ($uri, not $request or $request_uri),
  # status, sizes and duration. No $remote_addr, no $http_x_forwarded_for, no
  # header (spec § IP addresses: the front proxy logs no client address).
  ingestLogFormat = "breakage_ingest";
  ingestLogFormatLine = "log_format ${ingestLogFormat} '$time_iso8601 \"$request_method $uri\" $status $request_length $body_bytes_sent $request_time';";

  # The server-level logging of both ingest-origin vhosts (HTTPS and the
  # plain-HTTP redirect): the address-free access log, and an error log that
  # records only emergencies, because nginx's error log has no format and
  # every request-level message carries "client: <address>".
  ingestServerLogConfig = ''
    access_log ${proxy.ingest.accessLog} ${ingestLogFormat};
    error_log stderr emerg;
  '';

  # The attribute name of the ingest origin's plain-HTTP vhost. Null without
  # a domain, so that (like `virtualHosts.${null}`) no vhost is defined and
  # the domain assertion reports the mistake.
  ingestPlainHost = if proxy.ingest.domain == null then null else "${proxy.ingest.domain}-plain-http";

  # Whether the plain-HTTP vhost serves the ACME HTTP-01 challenge (the
  # condition nixpkgs uses for its own challenge location).
  ingestAcmeChallenge =
    proxy.ingest.enableACME
    && (lib.attrByPath [ proxy.ingest.domain "dnsProvider" ] null config.security.acme.certs) == null
    && config.services.nginx.virtualHosts.${proxy.ingest.domain}.acmeRoot != null;

  # The three public routes, as exact nginx locations. Nothing else on the
  # ingest origin reaches the service: no triage route, no /metrics.
  ingestRoutes = [
    "/api/v1/breakage-reports"
    "/api/v1/breakage-reports/installations"
    "/api/v1/breakage-reports/installations/self"
  ];

  # The request body limit is 8 KiB in the service (enforced while reading);
  # the proxy refuses anything well past it before buffering more.
  ingestLocation = {
    proxyPass = "http://${cfg.ingest.listen}";
    # The recommended settings would add a second X-Forwarded-For line
    # ($proxy_add_x_forwarded_for, which keeps what the client sent).
    recommendedProxySettings = false;
    extraConfig = ''
      proxy_set_header Host $host;
      # The peer address, replacing whatever the client sent: the service
      # trusts this header only from the listed trusted proxies and uses it
      # in memory only, for the per-IP limits (spec § IP addresses).
      proxy_set_header X-Forwarded-For $remote_addr;
      proxy_set_header X-Forwarded-Proto $scheme;
      proxy_redirect off;
      client_max_body_size 16k;
    '';
  };

  triageLocation = {
    proxyPass = "http://${cfg.triage.listen}";
    recommendedProxySettings = false;
    extraConfig = ''
      proxy_set_header Host $host;
      proxy_set_header X-Forwarded-Proto $scheme;
      proxy_redirect off;
      client_max_body_size 64k;
    '';
  };

  hardening = {
    NoNewPrivileges = true;
    PrivateTmp = true;
    PrivateDevices = true;
    ProtectSystem = "strict";
    ProtectHome = true;
    ProtectKernelTunables = true;
    ProtectKernelModules = true;
    ProtectKernelLogs = true;
    ProtectControlGroups = true;
    ProtectClock = true;
    ProtectHostname = true;
    ProtectProc = "invisible";
    ProcSubset = "pid";
    RestrictNamespaces = true;
    RestrictRealtime = true;
    RestrictSUIDSGID = true;
    LockPersonality = true;
    MemoryDenyWriteExecute = true;
    RemoveIPC = true;
    UMask = "0077";
    RestrictAddressFamilies = [
      "AF_INET"
      "AF_INET6"
      "AF_UNIX"
    ];
    SystemCallArchitectures = "native";
    SystemCallFilter = [
      "@system-service"
      "~@privileged"
      "~@resources"
    ];
    SystemCallErrorNumber = "EPERM";
    CapabilityBoundingSet = "";
    AmbientCapabilities = "";
    StandardOutput = "journal";
    StandardError = "journal";
  };

  dbUnits = lib.optionals db.createLocally [ "postgresql.service" ];
  migrateUnit = "agent-harbor-breakage-migrate.service";
  rolesUnit = "agent-harbor-breakage-db-roles.service";
  # What every serving unit waits for.
  readyUnits = [ migrateUnit ] ++ lib.optionals db.createLocally [ rolesUnit ];

  secretOption =
    description:
    lib.mkOption {
      # A string (not `types.path`), so a path literal cannot copy the file
      # into the Nix store.
      type = lib.types.nullOr lib.types.str;
      default = null;
      inherit description;
    };
in
{
  options.services.agent-harbor.breakage-ingest = {
    enable = lib.mkEnableOption "the Agent Harbor breakage ingestion service";

    package = lib.mkOption {
      type = lib.types.package;
      default =
        pkgs.ah-breakage-ingest or (throw ''
          services.agent-harbor.breakage-ingest.package must be set: there is no
          pkgs.ah-breakage-ingest yet (see the header of ah-breakage-ingest.nix).
        '');
      defaultText = lib.literalExpression "pkgs.ah-breakage-ingest";
      description = ''
        The package providing `bin/ah-breakage-ingest`, built from the platform
        workspace WITHOUT the `test-registry` feature (the production registry
        refuses the test-only `breakage-selftest` subsystem).
      '';
    };

    database = {
      createLocally = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = ''
          Create the database on this host's PostgreSQL
          (`services.postgresql`), with the migration login and the
          maintenance login, and authenticate all four logins by peer
          credentials over the UNIX socket, each system user mapped to exactly
          one role. No database password exists in this mode.

          When false, the database and the logins are provisioned elsewhere
          (a managed PostgreSQL) and each unit reads its connection URL from
          its own `secretsFile`.
        '';
      };

      name = lib.mkOption {
        type = lib.types.strMatching "[a-z_][a-z0-9_]*";
        default = "breakage";
        description = "The dedicated database (it holds no tenant data).";
      };

      socketDirectory = lib.mkOption {
        type = lib.types.str;
        default = "/run/postgresql";
        description = "The PostgreSQL UNIX socket directory (local mode).";
      };

      migratorLogin = lib.mkOption {
        type = lib.types.strMatching "[a-z_][a-z0-9_]*";
        default = "breakage_migrator";
        description = ''
          The migration login (local mode): owns the database and holds
          CREATEROLE, so the genesis migration can create `breakage_owner`,
          `breakage_ingest` and `breakage_triage` and grant itself
          `breakage_owner`. Used only by the migrate unit.
        '';
      };

      retentionLogin = lib.mkOption {
        type = lib.types.strMatching "[a-z_][a-z0-9_]*";
        default = "breakage_retention";
        description = ''
          The maintenance login of the retention job (local mode): not a
          superuser, a member of `breakage_owner` (the job runs
          `SET ROLE breakage_owner`). Created after the migrations.
        '';
      };

      identMapName = lib.mkOption {
        type = lib.types.strMatching "[a-z_][a-z0-9_-]*";
        default = "breakage";
        description = "The pg_ident.conf map of the four system users (local mode).";
      };
    };

    ingest = {
      listen = lib.mkOption {
        type = lib.types.str;
        default = "127.0.0.1:8090";
        description = ''
          The `serve-ingest` listener (`BREAKAGE_INGEST_LISTEN`). Behind the
          front proxy it stays on loopback.
        '';
      };

      trustedProxies = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = lib.optionals proxy.ingest.enable [
          "127.0.0.1"
          "::1"
        ];
        defaultText = lib.literalExpression ''[ "127.0.0.1" "::1" ] when frontProxy.ingest.enable, else [ ]'';
        description = ''
          The exact peer addresses whose `X-Forwarded-For` names the client
          for the per-IP limits (`BREAKAGE_INGEST_TRUSTED_PROXIES`). From any
          other peer the header is ignored. With the front proxy on this host
          the peer is loopback.
        '';
      };

      maxConnections = lib.mkOption {
        type = lib.types.ints.positive;
        default = 16;
        description = "The most database connections (`BREAKAGE_INGEST_MAX_CONNECTIONS`).";
      };

      secretsFile = secretOption ''
        External database only: an EnvironmentFile holding
        `BREAKAGE_INGEST_DATABASE_URL` and nothing else. It must not hold
        `AH_JWT_SECRET` or `BREAKAGE_TRIAGE_DATABASE_URL` (the process refuses
        to start).
      '';
    };

    triage = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = "Run `serve-triage` on this host.";
      };

      listen = lib.mkOption {
        type = lib.types.str;
        default = "127.0.0.1:8091";
        description = ''
          The `serve-triage` listener (`BREAKAGE_TRIAGE_LISTEN`). `/metrics`
          on it takes no credential, so it must stay off every public
          network: loopback (the default, read by a local scraper and the
          internal operator origin below) or an internal address. An
          unspecified address (`0.0.0.0`, `[::]`) is refused.
        '';
      };

      maxConnections = lib.mkOption {
        type = lib.types.ints.positive;
        default = 8;
        description = "The most database connections (`BREAKAGE_TRIAGE_MAX_CONNECTIONS`).";
      };

      jwtIssuer = lib.mkOption {
        type = lib.types.str;
        default = "";
        example = "https://platform.example.com";
        description = "The platform token issuer (`AH_JWT_ISSUER`); operator tokens must name it.";
      };

      secretsFile = secretOption ''
        An EnvironmentFile holding `AH_JWT_SECRET` (the platform JWT secret,
        at least 32 bytes) and, with an external database,
        `BREAKAGE_TRIAGE_DATABASE_URL`. Required when the triage process
        runs; never the ingest unit's file.
      '';
    };

    retention = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = "Run the retention job hourly.";
      };

      onCalendar = lib.mkOption {
        type = lib.types.str;
        default = "hourly";
        description = "When the job runs (systemd.time(7)); the spec requires hourly.";
      };

      batchSize = lib.mkOption {
        type = lib.types.ints.positive;
        default = 1000;
        description = "The most rows one statement deletes (`BREAKAGE_RETENTION_BATCH_SIZE`).";
      };

      secretsFile = secretOption ''
        External database only: an EnvironmentFile holding
        `BREAKAGE_RETENTION_DATABASE_URL` (a login that is a member of
        `breakage_owner`).
      '';
    };

    migrate.secretsFile = secretOption ''
      External database only: an EnvironmentFile holding
      `BREAKAGE_MIGRATE_DATABASE_URL` (the migration login).
    '';

    frontProxy = {
      ingest = {
        enable = lib.mkEnableOption "the nginx front proxy of the public ingest origin";

        domain = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          example = "breakage-ingest.example.com";
          description = ''
            The public ingest origin's host name (spec Open Question 1: a
            dedicated name, separate from the platform API origin, so its
            logging policy can differ).
          '';
        };

        enableACME = lib.mkOption {
          type = lib.types.bool;
          default = true;
          description = "Obtain the origin's certificate with ACME (`security.acme` must be configured).";
        };

        accessLog = lib.mkOption {
          type = lib.types.str;
          default = "/var/log/nginx/breakage-ingest.access.log";
          description = "The origin's access log, in a format with no client address.";
        };
      };

      triage = {
        enable = lib.mkEnableOption "the nginx internal operator origin of the triage routes";

        domain = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          example = "breakage-triage.ops.example.internal";
          description = "The internal operator origin's host name (a private DNS record).";
        };

        listenAddresses = lib.mkOption {
          type = lib.types.listOf lib.types.str;
          default = [ ];
          example = [ "10.0.0.5" ];
          description = ''
            The internal addresses nginx listens on for this origin. Required;
            an unspecified address (`0.0.0.0`, `::`) is refused, so the origin
            is never bound to the public interface.
          '';
        };

        allowedNetworks = lib.mkOption {
          type = lib.types.listOf lib.types.str;
          default = [ ];
          example = [ "10.0.0.0/8" ];
          description = "The operator networks (VPN / Zero-Trust) allowed to reach the origin; all else is denied.";
        };

        sslCertificate = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          description = "The internal origin's certificate (internal CA); plain HTTP when null.";
        };

        sslCertificateKey = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          description = "The certificate's key (a runtime path outside the Nix store).";
        };
      };
    };
  };

  config = lib.mkIf cfg.enable (
    lib.mkMerge [
      {
        assertions = [
          {
            assertion = !cfg.triage.enable || cfg.triage.secretsFile != null;
            message = "breakage-ingest: triage.secretsFile (with AH_JWT_SECRET) is required when the triage process runs.";
          }
          {
            assertion = !cfg.triage.enable || cfg.triage.jwtIssuer != "";
            message = "breakage-ingest: triage.jwtIssuer (AH_JWT_ISSUER) is required when the triage process runs.";
          }
          {
            assertion = lib.all validSecretPath [
              cfg.ingest.secretsFile
              cfg.triage.secretsFile
              cfg.retention.secretsFile
              cfg.migrate.secretsFile
              proxy.triage.sslCertificateKey
            ];
            message = "breakage-ingest: every secrets file must be an absolute runtime path outside the Nix store.";
          }
          {
            assertion =
              cfg.ingest.secretsFile == null
              || !(lib.elem cfg.ingest.secretsFile [
                cfg.triage.secretsFile
                cfg.retention.secretsFile
                cfg.migrate.secretsFile
              ]);
            message = "breakage-ingest: ingest.secretsFile must be the ingest unit's own file: the public ingest process must not see the triage, retention or migration credentials.";
          }
          {
            assertion =
              db.createLocally
              || (
                cfg.ingest.secretsFile != null
                && cfg.migrate.secretsFile != null
                && (!cfg.retention.enable || cfg.retention.secretsFile != null)
              );
            message = "breakage-ingest: with database.createLocally = false, ingest.secretsFile, migrate.secretsFile and retention.secretsFile must name the connection URLs.";
          }
          {
            assertion =
              !db.createLocally
              || (
                cfg.ingest.secretsFile == null
                && cfg.retention.secretsFile == null
                && cfg.migrate.secretsFile == null
              );
            message = "breakage-ingest: with database.createLocally the logins use peer authentication; ingest, retention and migrate secretsFile would be ignored.";
          }
          {
            assertion = listenHost cfg.ingest.listen != null && listenHost cfg.triage.listen != null;
            message = "breakage-ingest: ingest.listen and triage.listen must be host:port (IPv6 in brackets).";
          }
          {
            assertion = !(isUnspecified (listenHost cfg.triage.listen));
            message = "breakage-ingest: triage.listen must not be an unspecified address: /metrics on it takes no credential and must stay internal.";
          }
          {
            assertion = !proxy.ingest.enable || isLoopback (listenHost cfg.ingest.listen);
            message = "breakage-ingest: behind the front proxy, ingest.listen must be a loopback address, so no client reaches the service around the proxy.";
          }
          {
            assertion = !proxy.ingest.enable || proxy.ingest.domain != null;
            message = "breakage-ingest: frontProxy.ingest.domain is required (spec Open Question 1 decides the name).";
          }
          {
            assertion =
              !proxy.ingest.enable
              || lib.any (address: lib.elem address cfg.ingest.trustedProxies) [
                "127.0.0.1"
                "::1"
              ];
            message = "breakage-ingest: with the front proxy on this host, ingest.trustedProxies must list its loopback address, or every client is one address to the per-IP limits.";
          }
          {
            assertion =
              !proxy.triage.enable
              || (
                cfg.triage.enable
                && proxy.triage.domain != null
                && proxy.triage.listenAddresses != [ ]
                && proxy.triage.allowedNetworks != [ ]
                && !lib.any isUnspecified proxy.triage.listenAddresses
              );
            message = "breakage-ingest: the internal operator origin needs the triage process, a domain, internal listenAddresses (never 0.0.0.0 or ::) and allowedNetworks.";
          }
          {
            assertion =
              !(proxy.ingest.enable && proxy.triage.enable) || proxy.ingest.domain != proxy.triage.domain;
            message = "breakage-ingest: the operator origin must not be the public ingest origin.";
          }
          {
            assertion = (proxy.triage.sslCertificate == null) == (proxy.triage.sslCertificateKey == null);
            message = "breakage-ingest: frontProxy.triage.sslCertificate and sslCertificateKey go together.";
          }
        ];

        users.groups = lib.mapAttrs' (_: name: lib.nameValuePair name { }) users;
        users.users = lib.mapAttrs' (
          _: name:
          lib.nameValuePair name {
            isSystemUser = true;
            group = name;
            description = "Agent Harbor breakage service (${name})";
          }
        ) users;

        systemd.services.agent-harbor-breakage-migrate = {
          description = "Agent Harbor breakage database migrations";
          after = [
            "network-online.target"
          ]
          ++ dbUnits
          ++ lib.optionals db.createLocally [ "agent-harbor-breakage-db-init.service" ];
          requires = dbUnits ++ lib.optionals db.createLocally [ "agent-harbor-breakage-db-init.service" ];
          wants = [ "network-online.target" ];
          wantedBy = [ "multi-user.target" ];
          environment = localUrlEnv "migrate";
          serviceConfig =
            hardening
            // {
              Type = "oneshot";
              RemainAfterExit = true;
              User = users.migrate;
              Group = users.migrate;
              ExecStart = "${binary} migrate";
              SyslogIdentifier = "agent-harbor-breakage-migrate";
            }
            // lib.optionalAttrs (cfg.migrate.secretsFile != null) {
              EnvironmentFile = cfg.migrate.secretsFile;
            };
        };

        systemd.services.agent-harbor-breakage-ingest = {
          description = "Agent Harbor breakage ingest (public ingest origin)";
          after = [ "network-online.target" ] ++ readyUnits;
          requires = readyUnits;
          wants = [ "network-online.target" ];
          wantedBy = [ "multi-user.target" ];
          environment = {
            BREAKAGE_INGEST_LISTEN = cfg.ingest.listen;
            BREAKAGE_INGEST_MAX_CONNECTIONS = toString cfg.ingest.maxConnections;
          }
          # Only when there is a trusted proxy: clap does not treat an empty
          # variable as absent, and `serve-ingest` refuses
          # `BREAKAGE_INGEST_TRUSTED_PROXIES=` ("invalid value ''").
          // lib.optionalAttrs (cfg.ingest.trustedProxies != [ ]) {
            BREAKAGE_INGEST_TRUSTED_PROXIES = lib.concatStringsSep "," cfg.ingest.trustedProxies;
          }
          // localUrlEnv "ingest";
          serviceConfig =
            hardening
            // {
              Type = "simple";
              User = users.ingest;
              Group = users.ingest;
              ExecStart = "${binary} serve-ingest";
              Restart = "always";
              RestartSec = 5;
              LimitNOFILE = 16384;
              TasksMax = 512;
              SyslogIdentifier = "agent-harbor-breakage-ingest";
            }
            // lib.optionalAttrs (cfg.ingest.secretsFile != null) {
              EnvironmentFile = cfg.ingest.secretsFile;
            };
        };
      }

      (lib.mkIf cfg.triage.enable {
        systemd.services.agent-harbor-breakage-triage = {
          description = "Agent Harbor breakage triage (internal operator origin)";
          after = [ "network-online.target" ] ++ readyUnits;
          requires = readyUnits;
          wants = [ "network-online.target" ];
          wantedBy = [ "multi-user.target" ];
          environment = {
            BREAKAGE_TRIAGE_LISTEN = cfg.triage.listen;
            BREAKAGE_TRIAGE_MAX_CONNECTIONS = toString cfg.triage.maxConnections;
            AH_JWT_ISSUER = cfg.triage.jwtIssuer;
          }
          // localUrlEnv "triage";
          serviceConfig = hardening // {
            Type = "simple";
            User = users.triage;
            Group = users.triage;
            ExecStart = "${binary} serve-triage";
            # The platform JWT secret (and an external database URL).
            EnvironmentFile = cfg.triage.secretsFile;
            Restart = "always";
            RestartSec = 5;
            TasksMax = 256;
            SyslogIdentifier = "agent-harbor-breakage-triage";
          };
        };
      })

      (lib.mkIf cfg.retention.enable {
        systemd.services.agent-harbor-breakage-retention = {
          description = "Agent Harbor breakage retention job (one run)";
          after = readyUnits;
          requires = readyUnits;
          environment = {
            BREAKAGE_RETENTION_BATCH_SIZE = toString cfg.retention.batchSize;
          }
          // localUrlEnv "retention";
          serviceConfig =
            hardening
            // {
              Type = "oneshot";
              User = users.retention;
              Group = users.retention;
              ExecStart = "${binary} retention";
              SyslogIdentifier = "agent-harbor-breakage-retention";
            }
            // lib.optionalAttrs (cfg.retention.secretsFile != null) {
              EnvironmentFile = cfg.retention.secretsFile;
            };
        };

        systemd.timers.agent-harbor-breakage-retention = {
          description = "Run the Agent Harbor breakage retention job hourly";
          wantedBy = [ "timers.target" ];
          timerConfig = {
            OnCalendar = cfg.retention.onCalendar;
            # A run missed while the host was down happens at boot; a second
            # concurrent run would only find the advisory lock held.
            Persistent = true;
            Unit = "agent-harbor-breakage-retention.service";
          };
        };
      })

      (lib.mkIf db.createLocally {
        services.postgresql = {
          enable = true;
          identMap = identLines;
          authentication =
            if ahPostgresqlEnabled then lib.mkOverride 10 (lib.mkBefore hbaLines) else lib.mkBefore hbaLines;
        };

        # Before the migrations: the migration login (CREATEROLE, not a
        # superuser) and the database it owns. Idempotent.
        systemd.services.agent-harbor-breakage-db-init = {
          description = "Create the Agent Harbor breakage database and its migration login";
          after = [ "postgresql.service" ];
          requires = [ "postgresql.service" ];
          serviceConfig = {
            Type = "oneshot";
            RemainAfterExit = true;
            User = config.services.postgresql.superUser or "postgres";
          };
          script = ''
            set -euo pipefail
            ${psql} -v ON_ERROR_STOP=1 --dbname=postgres <<'SQL'
            DO $init$
            BEGIN
              IF NOT EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = '${db.migratorLogin}') THEN
                CREATE ROLE ${db.migratorLogin} LOGIN NOSUPERUSER NOCREATEDB CREATEROLE NOINHERIT;
              END IF;
            END
            $init$;
            SQL
            if [ -z "$(${psql} --dbname=postgres -tAc "SELECT 1 FROM pg_catalog.pg_database WHERE datname = '${db.name}'")" ]; then
              ${psql} -v ON_ERROR_STOP=1 --dbname=postgres -c 'CREATE DATABASE ${db.name} OWNER ${db.migratorLogin}'
            fi
            # Only the four logins may connect.
            ${psql} -v ON_ERROR_STOP=1 --dbname=postgres -c 'REVOKE ALL ON DATABASE ${db.name} FROM PUBLIC'
          '';
        };

        # After the migrations (which create breakage_owner, breakage_ingest
        # and breakage_triage): the maintenance login, and CONNECT for the
        # logins. Idempotent.
        systemd.services.agent-harbor-breakage-db-roles = {
          description = "Create the Agent Harbor breakage maintenance login";
          after = [ migrateUnit ];
          requires = [ migrateUnit ];
          serviceConfig = {
            Type = "oneshot";
            RemainAfterExit = true;
            User = config.services.postgresql.superUser or "postgres";
          };
          script = ''
            set -euo pipefail
            ${psql} -v ON_ERROR_STOP=1 --dbname=postgres <<'SQL'
            DO $roles$
            BEGIN
              IF NOT EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = '${db.retentionLogin}') THEN
                CREATE ROLE ${db.retentionLogin} LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE IN ROLE breakage_owner;
              END IF;
            END
            $roles$;
            GRANT CONNECT ON DATABASE ${db.name} TO ${roles.ingest}, ${roles.triage}, ${db.retentionLogin};
            SQL
          '';
        };
      })

      (lib.mkIf proxy.ingest.enable {
        services.nginx = {
          enable = true;
          commonHttpConfig = ingestLogFormatLine;
          # HTTPS only. Not `forceSSL`: nixpkgs renders its port-80 redirect
          # as a separate `server` block that carries none of this vhost's
          # `extraConfig`, so plain-HTTP requests to the origin would be
          # logged by the http-level default (`combined`, with the client
          # address and the query string). The plain-HTTP side is the vhost
          # below, which logs the same way as this one.
          virtualHosts.${proxy.ingest.domain} = {
            onlySSL = true;
            enableACME = proxy.ingest.enableACME;
            extraConfig = ingestServerLogConfig + ''
              client_max_body_size 16k;
            '';
            locations =
              lib.listToAttrs (map (route: lib.nameValuePair "= ${route}" ingestLocation) ingestRoutes)
              // {
                "/".return = "404";
              };
          };
          # Plain HTTP for the same name (port 80 only, since it has no TLS):
          # the ACME HTTP-01 challenge and a redirect, never a proxied route,
          # with the address-free logging of the HTTPS side.
          virtualHosts.${ingestPlainHost} = {
            serverName = proxy.ingest.domain;
            extraConfig = ingestServerLogConfig;
            locations = {
              "/".return = "301 https://${proxy.ingest.domain}$request_uri";
            }
            // lib.optionalAttrs ingestAcmeChallenge {
              # As nixpkgs' own challenge location (^~, so no regex location
              # can take the path).
              "^~ /.well-known/acme-challenge/".extraConfig = ''
                root ${config.services.nginx.virtualHosts.${proxy.ingest.domain}.acmeRoot};
                auth_basic off;
                auth_request off;
              '';
            };
          };
        };
      })

      (lib.mkIf proxy.triage.enable {
        services.nginx = {
          enable = true;
          virtualHosts.${proxy.triage.domain} = {
            listen = lib.concatMap (
              addr:
              [
                {
                  inherit addr;
                  port = 80;
                }
              ]
              ++ lib.optional (proxy.triage.sslCertificate != null) {
                inherit addr;
                port = 443;
                ssl = true;
              }
            ) proxy.triage.listenAddresses;
            extraConfig =
              lib.concatMapStrings (network: "allow ${network};\n") proxy.triage.allowedNetworks + "deny all;\n";
            locations = {
              "/operator/v1/breakage/" = triageLocation;
              # The scraper reads /metrics from the loopback listener; the
              # operator origin never routes it.
              "= /metrics".return = "404";
              "/".return = "404";
            };
          }
          // lib.optionalAttrs (proxy.triage.sslCertificate != null) {
            addSSL = true;
            inherit (proxy.triage) sslCertificate sslCertificateKey;
          };
        };
      })
    ]
  );
}
