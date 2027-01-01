# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# NixOS module for Agent Harbor Access Point service
#
# This module provides a production-ready systemd service for running the
# Agent Harbor REST API server (ah-rest-server) with multi-tenant support.
#
# Features:
# - Multi-tenant or single-user deployment modes
# - PostgreSQL or SQLite database backends
# - TLS/ACME integration for HTTPS endpoints
# - Security hardening with systemd sandboxing
# - Health check integration with systemd watchdog
# - Provider-agnostic runtime EnvironmentFile secret boundaries
# - Agent Client Protocol (ACP) gateway support
# - Inbound email (agent mailboxes): the `[inbound-email]` section and its
#   runtime secrets (settings.inboundEmail, inboundEmailSecrets)
#
# See specs/Multi-Tenant-Access-Point.status.org for design details.

{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.services.agent-harbor.access-point;

  realHosted =
    cfg.settings.platform.enable
    && cfg.settings.deploymentMode == "multi-tenant"
    && !cfg.settings.platform.localIdentityFixturesEnabled;

  tomlFormat = pkgs.formats.toml { };

  # The `[auth]` section feeds ah-rest-server's `TomlAuthConfig`. The Rust
  # loader expects `jwt_issuers`/`jwt_audiences` as `Option<Vec<String>>`, so a
  # single configured issuer/audience is rendered as a one-element array. These
  # validate the `iss`/`aud` claims on multi-tenant JWTs.
  authSection =
    lib.optionalAttrs (cfg.settings.jwtIssuer != null) {
      jwt_issuers = [ cfg.settings.jwtIssuer ];
    }
    // lib.optionalAttrs (cfg.settings.jwtAudience != null) {
      jwt_audiences = [ cfg.settings.jwtAudience ];
    };

  # The `[platform]` section drives the real hosted surface (platform_router +
  # front-door). `enabled = true` + multi-tenant +
  # `local_identity_fixtures_enabled = false` selects the real-hosted boot
  # branch in ah-rest-server; the generated `database_path` remains a non-secret
  # marker and the binary injects the serving DSN. The secrets that gate it (SSO_SECRETS_KEK,
  # AH_JWT_SECRET, and the required request/worker/maintenance DSNs) arrive via
  # the EnvironmentFile, never the config file; AH_ORG_CONTEXT_HMAC_KEY is
  # present in both disjoint one-shot and serving files so migration provisions
  # exactly the verifier serving later proves. Env values override TOML keys.
  platformSection = lib.optionalAttrs cfg.settings.platform.enable (
    {
      enabled = true;
      local_identity_fixtures_enabled = cfg.settings.platform.localIdentityFixturesEnabled;
      canonical_origin = cfg.settings.canonicalOrigin;
      marketing_root = cfg.settings.marketingRoot;
    }
    // lib.optionalAttrs (cfg.settings.platform.billingServiceUrl != null) {
      billing_service_url = cfg.settings.platform.billingServiceUrl;
    }
    // lib.optionalAttrs (!realHosted && cfg.settings.servingDatabaseUrl != null) {
      serving_database_url = cfg.settings.servingDatabaseUrl;
    }
  );

  inboundCfg = cfg.settings.inboundEmail;
  inboundSecrets = cfg.inboundEmailSecrets;

  dropNulls = lib.filterAttrs (_: value: value != null);

  # The `[inbound-email]` section (specs/Configuration.md §`[inbound-email]`,
  # `InboundEmailConfig` in crates/ah-config-types/src/inbound_email.rs). Unlike
  # the module's other sections its keys are kebab-case: the type is declared
  # `rename_all = "kebab-case", deny_unknown_fields`, so a snake_case key would
  # stop the server. Unset optional keys are omitted so the server applies its
  # own defaults. Secrets are never part of this section; see
  # `inboundSecretFiles` below.
  inboundEmailSection = lib.optionalAttrs inboundCfg.enable (
    dropNulls {
      "mail-domain" = inboundCfg.mailDomain;
      "address-template" = inboundCfg.addressTemplate;
      "max-message-bytes" = inboundCfg.maxMessageBytes;
      "signature-window-seconds" = inboundCfg.signatureWindowSeconds;
      "adapter-requests-per-minute" = inboundCfg.adapterRequestsPerMinute;
    }
    // lib.optionalAttrs (inboundCfg.imap != null) {
      imap = dropNulls {
        inherit (inboundCfg.imap)
          host
          username
          port
          tls
          mailbox
          ;
        "recipient-header" = inboundCfg.imap.recipientHeader;
        "poll-interval-seconds" = inboundCfg.imap.pollIntervalSeconds;
      };
    }
  );

  inboundMailboxesConfigured =
    inboundCfg.enable && (inboundCfg.mailDomain != null || inboundCfg.addressTemplate != null);

  # Mirrors the server's backend detection: real-hosted always serves from
  # PostgreSQL (its DSN arrives through servingSecretsFile), otherwise the
  # databaseUrl scheme decides.
  usesPostgres = realHosted || lib.hasPrefix "postgres" cfg.settings.databaseUrl;

  # The runtime-secret environment variables the server reads for inbound email
  # (specs/Configuration.md §`[inbound-email]`, last paragraph), keyed by the
  # name of the `inboundEmailSecrets.*File` option that supplies each one.
  inboundSecretVariables = {
    adapterKeysFile = "AH_INBOUND_EMAIL_KEYS";
    revokedKeyIdsFile = "AH_INBOUND_EMAIL_REVOKED_KEY_IDS";
    loginMailKeyFile = "AH_INBOUND_LOGIN_MAIL_KEY";
    imapPasswordFile = "AH_INBOUND_EMAIL_IMAP_PASSWORD";
    mailgunSigningKeyFile = "AH_INBOUND_EMAIL_MAILGUN_SIGNING_KEY";
    sendgridVerificationKeyFile = "AH_INBOUND_EMAIL_SENDGRID_VERIFICATION_KEY";
    postmarkBasicAuthFile = "AH_INBOUND_EMAIL_POSTMARK_BASIC_AUTH";
  };

  # variable name -> runtime path, for the secret files that are set.
  inboundSecretFiles = lib.listToAttrs (
    lib.concatMap (
      option:
      lib.optional (inboundSecrets.${option} != null) {
        name = inboundSecretVariables.${option};
        value = inboundSecrets.${option};
      }
    ) (lib.attrNames inboundSecretVariables)
  );

  # A secret counts as provided when its file option is set or the operator
  # declares that the serving EnvironmentFile carries it.
  inboundSecretProvided =
    variable: inboundSecretFiles ? ${variable} || lib.elem variable inboundSecrets.fromEnvironmentFile;

  # systemd credential name of a secret variable: AH_INBOUND_LOGIN_MAIL_KEY ->
  # ah-inbound-login-mail-key.
  credentialName = variable: lib.toLower (lib.replaceStrings [ "_" ] [ "-" ] variable);

  isRuntimePath = path: lib.hasPrefix "/" path && !lib.hasPrefix "${builtins.storeDir}/" path;

  # Generate the ah-rest-server TOML configuration from Nix options.
  #
  # Uses `pkgs.formats.toml` (real TOML) rather than `lib.generators.toINI`:
  # the Rust loader parses with the strict `toml` crate, which rejects the
  # unquoted `host:port` values an INI generator would emit. This also lets the
  # `[auth]` issuers/audiences and `[platform]` keys serialize as proper TOML
  # arrays/values.
  configFile = tomlFormat.generate "ah-access-point.toml" (
    {
      server = {
        port = cfg.settings.port;
        # In real-hosted mode the binary replaces this non-secret backend marker
        # with AH_SERVING_DATABASE_URL before constructing dependencies. No DSN
        # is rendered into the Nix store.
        database_path = if realHosted then "hosted-serving-environment" else cfg.settings.databaseUrl;
        cors = cfg.settings.enableCors;
        deployment_mode =
          if cfg.settings.deploymentMode == "multi-tenant" then "multi_tenant" else "single_user";
      }
      // lib.optionalAttrs (cfg.settings.bindAddress != null) {
        bind_addr = cfg.settings.bindAddress;
      };

      execution = {
        sandbox_enabled = cfg.settings.execution.sandboxEnabled;
        fs_snapshots_enabled = cfg.settings.execution.fsSnapshotsEnabled;
      }
      // lib.optionalAttrs (cfg.settings.execution.allowedWorkspacePrefixes != [ ]) {
        allowed_workspace_prefixes = cfg.settings.execution.allowedWorkspacePrefixes;
      }
      // lib.optionalAttrs (cfg.settings.execution.defaultAgent != null) {
        default_agent = cfg.settings.execution.defaultAgent;
      }
      // lib.optionalAttrs (cfg.settings.execution.defaultModel != null) {
        default_model = cfg.settings.execution.defaultModel;
      }
      // lib.optionalAttrs (cfg.settings.execution.defaultWorkingCopyMode != null) {
        default_working_copy_mode = cfg.settings.execution.defaultWorkingCopyMode;
      };

      acp = {
        enabled = cfg.settings.acp.enable;
      }
      // lib.optionalAttrs (cfg.settings.acp.port != null) {
        bind_addr = "127.0.0.1:${toString cfg.settings.acp.port}";
      };

      rate_limit = {
        requests_per_second = cfg.settings.rateLimit.requestsPerSecond;
        burst_size = cfg.settings.rateLimit.burstSize;
      };
    }
    // lib.optionalAttrs (authSection != { }) { auth = authSection; }
    // lib.optionalAttrs (platformSection != { }) { platform = platformSection; }
    // lib.optionalAttrs (inboundEmailSection != { }) { "inbound-email" = inboundEmailSection; }
  );

  serverCommand = ''
    ${cfg.package}/bin/ah-rest-server \
      --config ${configFile} \
      --bind 127.0.0.1:${toString cfg.settings.port}
  '';

  # The server reads its inbound secrets only from its environment, so the
  # secret files are handed to the unit with systemd `LoadCredential=` (readable
  # by the service user only for the lifetime of the unit, see
  # systemd.exec(5) "Credentials") and exported by this wrapper just before it
  # execs the server. The wrapper is in the Nix store but holds credential
  # names only, never a value. `$(< file)` strips trailing newlines, so a file
  # written with `echo` works. Without inbound secret files the unit keeps its
  # plain ExecStart.
  serverLauncher = pkgs.writeShellScript "agent-harbor-access-point-start" ''
    set -euo pipefail
    ${lib.concatStrings (
      lib.mapAttrsToList (variable: _: ''
        ${variable}="$(< "$CREDENTIALS_DIRECTORY/${credentialName variable}")"
        export ${variable}
      '') inboundSecretFiles
    )}
    exec ${serverCommand}
  '';

  servingEnvironmentFile =
    if realHosted then
      cfg.servingSecretsFile
    else if cfg.secretsFile != null then
      cfg.secretsFile
    else
      null;

in
{
  options.services.agent-harbor.access-point = {
    enable = lib.mkEnableOption "Agent Harbor Access Point service";

    package = lib.mkOption {
      type = lib.types.package;
      default = pkgs.ah-rest-server;
      defaultText = lib.literalExpression "pkgs.ah-rest-server";
      description = ''
        The Agent Harbor REST server package to use.

        By default, uses the ah-rest-server package from nixpkgs.
        You can override this to use a custom build or specific version.
      '';
    };

    migratePackage = lib.mkOption {
      type = lib.types.package;
      default = pkgs.ah-migrate;
      defaultText = lib.literalExpression "pkgs.ah-migrate";
      description = ''
        Package providing the one-shot `ah-migrate` executable. Hosted
        production uses this in isolated preflight and migration units; the
        serving unit never receives its credential file.
      '';
    };

    settings = {
      port = lib.mkOption {
        type = lib.types.port;
        default = 3000;
        description = ''
          HTTP port for the REST API server.

          The server will bind to 127.0.0.1:port by default.
          To bind to all interfaces, set bindAddress explicitly.
        '';
      };

      bindAddress = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "0.0.0.0:3000";
        description = ''
          Full bind address for the REST API server.

          If null, the server binds to 127.0.0.1:port (localhost only).
          Set to "0.0.0.0:port" to bind to all interfaces (requires firewall config).
          A single-user server then needs a credential (AH_API_KEY or
          AH_JWT_SECRET in secretsFile); without one it refuses to start.
        '';
      };

      databaseUrl = lib.mkOption {
        type = lib.types.str;
        default = "/var/lib/agent-harbor/db.sqlite";
        example = "postgresql://user:pass@localhost:5432/agent_harbor";
        description = ''
          Database connection URL.

          Supported formats:
          - SQLite: "/path/to/db.sqlite" or "sqlite:/path/to/db.sqlite"
          - PostgreSQL: "postgresql://user:pass@host:port/dbname"

          Note: The database path must be writable by the service user.
          For PostgreSQL, create the database and user beforehand.

          Real-hosted production ignores this value and requires the non-secret
          default: database identities are injected only through disjoint
          migrationSecretsFile and servingSecretsFile runtime paths.
        '';
      };

      enableCors = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = ''
          Enable Cross-Origin Resource Sharing (CORS) headers.

          When false (default): Only allows requests from localhost origins.
          When true: Allows requests from any origin (development only).

          Warning: Only enable CORS for development. In production, use
          a reverse proxy with proper CORS configuration.
        '';
      };

      deploymentMode = lib.mkOption {
        type = lib.types.enum [
          "single-user"
          "multi-tenant"
        ];
        default =
          if lib.hasPrefix "postgres" cfg.settings.databaseUrl then "multi-tenant" else "single-user";
        defaultText = lib.literalExpression ''
          Auto-detected from databaseUrl:
          - PostgreSQL URLs default to "multi-tenant"
          - SQLite URLs default to "single-user"
        '';
        description = ''
          Deployment mode for tenant isolation.

          single-user:
            - No JWT authentication required for the default tenant
            - All requests are automatically scoped to tenant zero
            - Suitable for local development and personal use
            - Unauthenticated access is strictly limited to default tenant

          multi-tenant:
            - Full JWT authentication required for all tenant-scoped endpoints
            - Tenant ID is extracted from JWT claims
            - Requests without valid JWT are rejected with 401 Unauthorized
            - Requires JWT secret configuration through the selected runtime
              EnvironmentFile

          See specs/Multi-Tenant-Access-Point.status.org for details.
        '';
      };

      jwtIssuer = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "https://agent-harbor.com";
        description = ''
          Expected JWT issuer (`iss` claim) for multi-tenant token validation.

          Rendered into the server's `[auth].jwt_issuers` TOML array. When set,
          tokens whose `iss` claim does not match are rejected. Leave null to
          accept any issuer (not recommended for multi-tenant production).
        '';
      };

      jwtAudience = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "agent-harbor-api";
        description = ''
          Expected JWT audience (`aud` claim) for multi-tenant token validation.

          Rendered into the server's `[auth].jwt_audiences` TOML array. When set,
          tokens whose `aud` claim does not match are rejected.
        '';
      };

      servingDatabaseUrl = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "postgresql://ah_request@db.internal:5432/agent_harbor";
        description = ''
          Request-role (`ah_request`) serving PostgreSQL DSN the real hosted
          plane runs traffic through, so forced-RLS binds against a
          non-superuser, non-owner role distinct from the migration role.

          Compatibility option for non-production/self-hosted deployments.
          Real-hosted production requires this to be null and injects
          `AH_SERVING_DATABASE_URL` from `servingSecretsFile`; no DSN may enter
          the generated TOML or Nix store.

          This option is rejected for real-hosted production so credentials
          cannot enter the Nix store.
        '';
      };

      canonicalOrigin = lib.mkOption {
        type = lib.types.str;
        default = "https://agent-harbor.com";
        description = ''
          Canonical authenticated front-door origin the front-door layer
          enforces. Alias hosts 308-redirect here; logged-out navigations carry
          a signed return-target against this origin.

          Rendered to `AH_CANONICAL_ORIGIN` (and the `[platform]` TOML section).
        '';
      };

      marketingRoot = lib.mkOption {
        type = lib.types.str;
        default = "https://get.agent-harbor.com/";
        description = ''
          Marketing/acquisition root a logged-out browser navigation is
          redirected to.

          Rendered to `AH_MARKETING_ROOT` (and the `[platform]` TOML section).
        '';
      };

      platform = {
        enable = lib.mkEnableOption ''
          the commercial/hosted platform surface (real platform_router +
          front-door over forced-RLS PostgreSQL).

          When enabled together with deploymentMode = "multi-tenant", a
          deploymentMode = "multi-tenant" and
          platform.localIdentityFixturesEnabled = false, ah-rest-server boots
          the REAL hosted serving plane. That branch REQUIRES distinct request
          request, tenant-global worker, and maintenance/JIT DSNs plus a valid
          32-byte SSO_SECRETS_KEK in the
          servingSecretsFile and the
          four forced-RLS roles to be provisioned on the database; the server
          fail-closes otherwise (validation lives in the binary).
        '';

        localIdentityFixturesEnabled = lib.mkOption {
          type = lib.types.bool;
          default = false;
          description = ''
            Serve the in-memory signup/signin/SAML/passkey identity fixture
            surface instead of the real hosted plane. Keep false for production;
            enabling it selects the readiness-fixtures boot branch (used by local
            Incus/readiness topologies), NOT the real forced-RLS hosted plane.
            Anyone can sign up on it, so with it the server starts on a loopback
            bindAddress only.
          '';
        };

        billingServiceUrl = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          example = "http://127.0.0.1:4100";
          description = ''
            Base URL of the platform billing service the access-point's billing
            client forwards usage/checkout to. Rendered to
            `[platform].billing_service_url`. Point this at the sibling
            ah-billing systemd service.
          '';
        };
      };

      execution = {
        allowedWorkspacePrefixes = lib.mkOption {
          type = lib.types.listOf lib.types.str;
          default = [ ];
          example = [
            "/tmp/"
            "/var/lib/agent-harbor/workspaces/"
          ];
          description = ''
            Allowed workspace path prefixes for safety validation.

            When set, the REST server will reject any task creation requests
            where the workspace path does not start with one of these prefixes.
            This is a critical safety measure to prevent accidental damage to
            production filesystems during development and testing.

            When empty (default), all workspace paths are allowed.

            Example prefixes:
            - "/tmp/" - Temporary directories
            - "/var/lib/agent-harbor/workspaces/" - Dedicated workspace directory
          '';
        };

        defaultAgent = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          example = "claude-code";
          description = ''
            Default agent to use when not specified in task creation request.

            Available agents depend on your Agent Harbor configuration.
            Common values: "claude-code", "codex", "opencode", "goose"
          '';
        };

        defaultModel = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          example = "claude-sonnet-4-5";
          description = ''
            Default model to use when not specified in task creation request.

            The model must be supported by the selected agent.
            Example values: "claude-sonnet-4-5", "gpt-4", "gpt-4-turbo"
          '';
        };

        defaultWorkingCopyMode = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          example = "snapshot";
          description = ''
            Default working copy mode for task execution.

            Available modes depend on filesystem snapshot backend:
            - "snapshot" - Use filesystem snapshots (ZFS, Btrfs, etc.)
            - "git" - Use git working tree
            - "copy" - Simple directory copy
          '';
        };

        sandboxEnabled = lib.mkOption {
          type = lib.types.bool;
          default = true;
          description = ''
            Enable sandbox execution (the native namespace sandbox on Linux,
            firejail, etc.)

            When true (default): Agent commands run in isolated sandboxes.
            When false: Commands run directly on the host system.

            Warning: Disabling sandbox reduces security. Only disable for
            debugging or in trusted environments.
          '';
        };

        fsSnapshotsEnabled = lib.mkOption {
          type = lib.types.bool;
          default = true;
          description = ''
            Enable filesystem snapshot support (ZFS, Btrfs, etc.)

            When true (default): The server can use filesystem snapshots
            for efficient workspace cloning and rollback.

            When false: Snapshots are disabled, falling back to copy-based
            working copies.
          '';
        };
      };

      acp = {
        enable = lib.mkEnableOption "Agent Client Protocol (ACP) gateway";

        port = lib.mkOption {
          type = lib.types.nullOr lib.types.port;
          default = 8081;
          description = ''
            TCP port for the ACP WebSocket gateway.

            The ACP gateway provides JSON-RPC access to Agent Harbor
            through the Agent Client Protocol specification.

            It listens only with a login: put AH_API_KEY (or AH_JWT_SECRET) in
            secretsFile, or the server refuses to start with acp.enable.

            If null, the gateway uses the default port (3031).
          '';
        };
      };

      rateLimit = {
        requestsPerSecond = lib.mkOption {
          type = lib.types.int;
          default = 1;
          description = ''
            Maximum requests per second per IP address.

            Default: 1 request per second (60 requests per minute).

            This protects the server from abuse and ensures fair resource
            allocation in multi-tenant deployments.
          '';
        };

        burstSize = lib.mkOption {
          type = lib.types.int;
          default = 10;
          description = ''
            Maximum burst size for rate limiting.

            Allows clients to briefly exceed the rate limit by this amount.
            Default: 10 requests.
          '';
        };
      };

      # The `[inbound-email]` section: agent mailboxes
      # (specs/Configuration.md §`[inbound-email]`,
      # docs/operations/inbound-email-self-hosted.md). Numeric ranges are the
      # bounds `ah_config_types::inbound_email` enforces at server start, encoded
      # in the option types so an out-of-range value fails at evaluation.
      inboundEmail = {
        enable = lib.mkEnableOption ''
          agent mailboxes: render the server's `[inbound-email]` section.
          Exactly one of `mailDomain` and `addressTemplate` must then be set.
          The section's secrets are configured with `inboundEmailSecrets`
        '';

        mailDomain = lib.mkOption {
          type = lib.types.nullOr lib.types.nonEmptyStr;
          default = null;
          example = "mail.agent-harbor.com";
          description = ''
            Dedicated inbound mail domain; agent addresses are
            `{slug}.{purpose}@<mailDomain>`. Rendered to
            `inbound-email.mail-domain`. Mutually exclusive with
            `addressTemplate`. Every address on the domain is read as an agent
            mailbox, so it must receive mail only for Agent Harbor.
          '';
        };

        addressTemplate = lib.mkOption {
          type = lib.types.nullOr lib.types.nonEmptyStr;
          default = null;
          example = "agents+{slug}.{purpose}@example.com";
          description = ''
            Full inbound address template using the `{slug}` and `{purpose}`
            placeholders, e.g. `"{slug}.{purpose}@ah.example.com"`, the
            slug-less `"{purpose}@ah.example.com"` or plus-addressing
            `"agents+{slug}.{purpose}@example.com"`. Rendered to
            `inbound-email.address-template`. Mutually exclusive with
            `mailDomain`. The grammar is checked by the server at start
            (specs/Configuration.md §`[inbound-email]`).
          '';
        };

        maxMessageBytes = lib.mkOption {
          type = lib.types.nullOr (lib.types.ints.between 65536 104857600);
          default = null;
          example = 10485760;
          description = ''
            Largest raw message, in bytes, the inbound message API accepts
            (`inbound-email.max-message-bytes`). Null keeps the server default
            (25 MiB).
          '';
        };

        signatureWindowSeconds = lib.mkOption {
          type = lib.types.nullOr (lib.types.ints.between 30 3600);
          default = null;
          example = 120;
          description = ''
            How far an inbound message API signature timestamp may be from the
            server clock (`inbound-email.signature-window-seconds`). Null keeps
            the server default (300).
          '';
        };

        adapterRequestsPerMinute = lib.mkOption {
          type = lib.types.nullOr (lib.types.ints.between 1 1000000);
          default = null;
          example = 6000;
          description = ''
            Front-door rate limit of one adapter key on the inbound message API
            (`inbound-email.adapter-requests-per-minute`). Null keeps the server
            default (3000).
          '';
        };

        imap = lib.mkOption {
          default = null;
          description = ''
            A dedicated catch-all mailbox the server polls over IMAP, rendered
            to the `[inbound-email.imap]` table. Null (the default) omits the
            table. Requires `mailDomain` or `addressTemplate`, and the mailbox
            password through `inboundEmailSecrets.imapPasswordFile` (or the
            serving EnvironmentFile, declared in
            `inboundEmailSecrets.fromEnvironmentFile`).
          '';
          type = lib.types.nullOr (
            lib.types.submodule {
              options = {
                host = lib.mkOption {
                  type = lib.types.nonEmptyStr;
                  example = "imap.gmail.com";
                  description = "IMAP server host name (`inbound-email.imap.host`).";
                };
                username = lib.mkOption {
                  type = lib.types.nonEmptyStr;
                  example = "catchall@mailhost.example.com";
                  description = "Login of the catch-all mailbox (`inbound-email.imap.username`).";
                };
                port = lib.mkOption {
                  type = lib.types.nullOr (lib.types.ints.between 1 65535);
                  default = null;
                  description = ''
                    IMAP port (`inbound-email.imap.port`). Null keeps the server
                    default: 993 with TLS, 143 without.
                  '';
                };
                tls = lib.mkOption {
                  type = lib.types.nullOr lib.types.bool;
                  default = null;
                  description = ''
                    Implicit TLS (`inbound-email.imap.tls`). Null keeps the
                    server default (`true`). `false` only for a server on the
                    same host or a local TLS-terminating proxy.
                  '';
                };
                mailbox = lib.mkOption {
                  type = lib.types.nullOr lib.types.nonEmptyStr;
                  default = null;
                  description = "Folder to poll (`inbound-email.imap.mailbox`). Null keeps `INBOX`.";
                };
                recipientHeader = lib.mkOption {
                  type = lib.types.nullOr (
                    lib.types.enum [
                      "delivered-to"
                      "x-original-to"
                      "envelope-to"
                      "x-forwarded-to"
                    ]
                  );
                  default = null;
                  description = ''
                    Trace header naming the original envelope recipient
                    (`inbound-email.imap.recipient-header`). Null keeps
                    `delivered-to`.
                  '';
                };
                pollIntervalSeconds = lib.mkOption {
                  type = lib.types.nullOr (lib.types.ints.between 5 3600);
                  default = null;
                  description = ''
                    Seconds between polls
                    (`inbound-email.imap.poll-interval-seconds`). Null keeps the
                    server default (30).
                  '';
                };
              };
            }
          );
        };
      };
    };

    secretsFile = lib.mkOption {
      type = lib.types.nullOr lib.types.path;
      default = null;
      example = "/run/credentials/agent-harbor.env";
      description = ''
        Compatibility EnvironmentFile for single-user, fixture, and non-hosted
        deployments. Real-hosted production rejects this combined file.

        The file should be in the format:
          AH_JWT_SECRET=your-secret-key-here
          AH_API_KEY=your-api-key-here

        Available environment variables:
        - AH_JWT_SECRET: JWT signing secret (REQUIRED for multi-tenant mode)
        - AH_API_KEY: API key for basic authentication

        Real-hosted callers instead use migrationSecretsFile (containing only
        AH_MIGRATION_DATABASE_URL + AH_ORG_CONTEXT_HMAC_KEY) and
        servingSecretsFile (including required AH_SERVING_DATABASE_URL +
        AH_WORKER_DATABASE_URL + AH_MAINTENANCE_DATABASE_URL +
        AH_ORG_CONTEXT_HMAC_KEY + AH_SDK_TOKEN_HMAC_KEY +
        AH_EXECUTOR_CREDENTIAL_KEY). The preflight rejects aliases, unknown
        variables, and owner visibility before either unit starts.
      '';
    };

    migrationSecretsFile = lib.mkOption {
      # A string (not `types.path`) prevents callers from accidentally copying a
      # credential file into the Nix store by supplying a path literal.
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = ''
        Migration-only systemd EnvironmentFile. For real-hosted deployments it
        must contain exactly `AH_MIGRATION_DATABASE_URL` and the shared
        `AH_ORG_CONTEXT_HMAC_KEY`, and must be a different file from
        `servingSecretsFile`. Its contents are never copied to the Nix store by
        this module.
      '';
    };

    servingSecretsFile = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = ''
        Serving-only systemd EnvironmentFile for real-hosted deployments. It
        must contain distinct `AH_SERVING_DATABASE_URL`,
        `AH_WORKER_DATABASE_URL` (authenticated directly as the product-owned
        `ah_session_delivery_worker`), and `AH_MAINTENANCE_DATABASE_URL` identities
        plus the exact same `AH_ORG_CONTEXT_HMAC_KEY` used by the one-shot and
        the hosted runtime secrets, and the deployment-shared
        `AH_SDK_TOKEN_HMAC_KEY` and `AH_EXECUTOR_CREDENTIAL_KEY` (each exactly
        32 bytes as hex or base64, the same on every replica; the executor
        gateways hold the same `AH_EXECUTOR_CREDENTIAL_KEY`), and must not
        contain a migration/owner variable. Runtime keys such as
        SSO_SECRETS_KEK, AH_JWT_SECRET, executor identity paths, billing
        channel credentials, and SMTP credentials are accepted by the
        value-free allowlist preflight.
      '';
    };

    # Inbound email runtime secrets. Each `*File` option names a runtime file
    # (outside the Nix store) that holds the raw value of one environment
    # variable — not a `NAME=value` line. Strings rather than `types.path`, like
    # migrationSecretsFile, so a path literal cannot copy a secret into the
    # store.
    inboundEmailSecrets =
      let
        secretFileOption =
          variable: purpose:
          lib.mkOption {
            type = lib.types.nullOr lib.types.str;
            default = null;
            example = "/run/secrets/${credentialName variable}";
            description = ''
              Runtime file holding ${purpose}. Exported to the server as
              `${variable}` (via systemd `LoadCredential=`). Must be an absolute
              path outside the Nix store.
            '';
          };
      in
      {
        adapterKeysFile = secretFileOption "AH_INBOUND_EMAIL_KEYS" "the inbound message API adapter keys, `<keyid>=<secret>[,<keyid>=<secret>...]`";
        revokedKeyIdsFile = secretFileOption "AH_INBOUND_EMAIL_REVOKED_KEY_IDS" "revoked adapter key ids, `<keyid>[,...]`";
        loginMailKeyFile = secretFileOption "AH_INBOUND_LOGIN_MAIL_KEY" "the login mail key (32 bytes as hex or base64, shared by every replica; `openssl rand -hex 32`). Required on PostgreSQL when agent mailboxes are enabled";
        imapPasswordFile = secretFileOption "AH_INBOUND_EMAIL_IMAP_PASSWORD" "the password of the `settings.inboundEmail.imap` catch-all mailbox. Required when that table is set";
        mailgunSigningKeyFile = secretFileOption "AH_INBOUND_EMAIL_MAILGUN_SIGNING_KEY" "the Mailgun HTTP webhook signing key (enables the Mailgun relay route)";
        sendgridVerificationKeyFile = secretFileOption "AH_INBOUND_EMAIL_SENDGRID_VERIFICATION_KEY" "the SendGrid Parse webhook security policy's public key (enables the SendGrid relay route)";
        postmarkBasicAuthFile = secretFileOption "AH_INBOUND_EMAIL_POSTMARK_BASIC_AUTH" "the Postmark inbound webhook Basic credentials, `<user>:<password>` (enables the Postmark relay route)";

        fromEnvironmentFile = lib.mkOption {
          type = lib.types.listOf (lib.types.enum (lib.attrValues inboundSecretVariables));
          default = [ ];
          example = [ "AH_INBOUND_LOGIN_MAIL_KEY" ];
          description = ''
            Inbound secret variables that the serving EnvironmentFile
            (`servingSecretsFile` on a real-hosted deployment, `secretsFile`
            otherwise) already carries, instead of a `*File` option. The module
            cannot read that file, so this declaration is what lets the
            evaluation-time checks (login mail key on PostgreSQL, IMAP password)
            pass; the server still refuses to start if the variable is
            actually missing. A variable may not be both listed here and set
            through its `*File` option.
          '';
        };
      };

    migrationPhase = lib.mkOption {
      type = lib.types.nullOr (lib.types.enum [ "full-current" ]);
      default = null;
      description = ''
        Explicit product migration phase passed to `ah-migrate run --phase`.
        `full-current` is the only phase: it recreates a database migrated by
        the retired pre-genesis migration chain, applies the complete current
        product migration set and runs the platform migration (see
        docs/Database-Migrations.md). There is deliberately no default so a
        real-hosted deployment states its intent explicitly.
      '';
    };

    tls = {
      enable = lib.mkEnableOption ''
        TLS/HTTPS support via ACME (Let's Encrypt).

        When enabled, the access point will be configured for HTTPS
        using automated certificate provisioning.
      '';

      acmeHost = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "api.example.com";
        description = ''
          Domain name for ACME certificate provisioning.

          Must be set when tls.enable is true.
          The domain must resolve to this server's public IP address.

          This uses the NixOS ACME module (security.acme) for automatic
          certificate renewal via Let's Encrypt.

          Note: You must also configure a reverse proxy (nginx, caddy, etc.)
          to terminate TLS and forward requests to the access point.
        '';
      };
    };

    user = lib.mkOption {
      type = lib.types.str;
      default = "agent-harbor";
      description = ''
        System user to run the service as.

        The user will be created automatically if it doesn't exist.
        For security, the service runs as a dedicated unprivileged user
        with minimal permissions.
      '';
    };

    group = lib.mkOption {
      type = lib.types.str;
      default = "agent-harbor";
      description = ''
        System group for the service user.

        The group will be created automatically if it doesn't exist.
      '';
    };

    stateDir = lib.mkOption {
      type = lib.types.str;
      default = "/var/lib/agent-harbor";
      description = ''
        Directory for persistent state (database, logs, etc.)

        This directory is created automatically with proper permissions.
        It must be writable by the service user.
      '';
    };
  };

  config = lib.mkIf cfg.enable {
    # Assertions for configuration validation
    assertions = [
      {
        assertion =
          cfg.settings.deploymentMode == "single-user"
          || (if realHosted then cfg.servingSecretsFile != null else cfg.secretsFile != null);
        message = ''
          Multi-tenant deployment mode requires a serving credential file.
          Real-hosted deployments use servingSecretsFile; compatibility
          deployments use secretsFile.

          Example configuration:
            services.agent-harbor.access-point.secretsFile = "/etc/secrets/agent-harbor";
        '';
      }
      {
        assertion = !realHosted || cfg.migrationSecretsFile != null;
        message = "Real-hosted deployment requires migrationSecretsFile for the isolated ah-migrate unit.";
      }
      {
        assertion = !realHosted || cfg.servingSecretsFile != null;
        message = "Real-hosted deployment requires servingSecretsFile for request/worker/maintenance identities.";
      }
      {
        assertion =
          !realHosted
          || cfg.migrationSecretsFile == null
          || (
            lib.hasPrefix "/" cfg.migrationSecretsFile
            && !lib.hasPrefix "${builtins.storeDir}/" cfg.migrationSecretsFile
          );
        message = "migrationSecretsFile must be an absolute runtime path outside the Nix store.";
      }
      {
        assertion =
          !realHosted
          || cfg.servingSecretsFile == null
          || (
            lib.hasPrefix "/" cfg.servingSecretsFile
            && !lib.hasPrefix "${builtins.storeDir}/" cfg.servingSecretsFile
          );
        message = "servingSecretsFile must be an absolute runtime path outside the Nix store.";
      }
      {
        assertion =
          !realHosted
          || cfg.migrationSecretsFile == null
          || cfg.servingSecretsFile == null
          || toString cfg.migrationSecretsFile != toString cfg.servingSecretsFile;
        message = "migrationSecretsFile and servingSecretsFile must be distinct files.";
      }
      {
        assertion = !realHosted || cfg.migrationPhase != null;
        message = "Real-hosted deployment requires an explicit migrationPhase; no rollback-sensitive default is permitted.";
      }
      {
        assertion = !realHosted || cfg.secretsFile == null;
        message = "Real-hosted deployment forbids the legacy combined secretsFile; use disjoint migrationSecretsFile and servingSecretsFile.";
      }
      {
        assertion = !realHosted || cfg.settings.servingDatabaseUrl == null;
        message = "Real-hosted servingDatabaseUrl must come from servingSecretsFile, not Nix configuration.";
      }
      {
        assertion = !realHosted || cfg.settings.databaseUrl == "/var/lib/agent-harbor/db.sqlite";
        message = "Real-hosted databaseUrl must remain at its non-secret default; the serving and migration DSNs belong only in their disjoint EnvironmentFiles.";
      }
      {
        assertion = !cfg.tls.enable || cfg.tls.acmeHost != null;
        message = ''
          TLS is enabled but tls.acmeHost is not set.
          Specify the domain name for ACME certificate provisioning.
        '';
      }
      {
        assertion =
          cfg.settings.execution.allowedWorkspacePrefixes != [ ]
          || cfg.settings.deploymentMode == "single-user";
        message = ''
          Multi-tenant deployments should set execution.allowedWorkspacePrefixes
          to prevent workspace path confusion attacks.

          Example:
            services.agent-harbor.access-point.settings.execution.allowedWorkspacePrefixes = [
              "/var/lib/agent-harbor/workspaces/"
            ];
        '';
      }

      # Inbound email. These encode, at evaluation, the start-up refusals of
      # ah-rest-server (AddressTemplate::from_config, ImapPoller::from_config
      # and the login-mail-key rule in config.rs).
      {
        assertion =
          !inboundCfg.enable || ((inboundCfg.mailDomain != null) != (inboundCfg.addressTemplate != null));
        message = ''
          services.agent-harbor.access-point.settings.inboundEmail requires exactly
          one of mailDomain and addressTemplate (setting both makes the address
          shape ambiguous; setting neither leaves no agent mailboxes).
        '';
      }
      {
        assertion =
          inboundCfg.enable
          || (
            inboundCfg.mailDomain == null
            && inboundCfg.addressTemplate == null
            && inboundCfg.maxMessageBytes == null
            && inboundCfg.signatureWindowSeconds == null
            && inboundCfg.adapterRequestsPerMinute == null
            && inboundCfg.imap == null
            && inboundSecretFiles == { }
            && inboundSecrets.fromEnvironmentFile == [ ]
          );
        message = ''
          services.agent-harbor.access-point inbound email options are set but
          settings.inboundEmail.enable is false; they would be ignored.
        '';
      }
      {
        assertion =
          !(inboundMailboxesConfigured && usesPostgres) || inboundSecretProvided "AH_INBOUND_LOGIN_MAIL_KEY";
        message = ''
          An access point on PostgreSQL with agent mailboxes refuses to start
          without AH_INBOUND_LOGIN_MAIL_KEY (the key that seals held login mail,
          shared by every replica). Set
          services.agent-harbor.access-point.inboundEmailSecrets.loginMailKeyFile,
          or add "AH_INBOUND_LOGIN_MAIL_KEY" to inboundEmailSecrets.fromEnvironmentFile
          when the serving EnvironmentFile carries it.
        '';
      }
      {
        assertion = inboundCfg.imap == null || inboundSecretProvided "AH_INBOUND_EMAIL_IMAP_PASSWORD";
        message = ''
          settings.inboundEmail.imap requires the mailbox password: set
          services.agent-harbor.access-point.inboundEmailSecrets.imapPasswordFile,
          or add "AH_INBOUND_EMAIL_IMAP_PASSWORD" to
          inboundEmailSecrets.fromEnvironmentFile.
        '';
      }
      {
        assertion = lib.all isRuntimePath (lib.attrValues inboundSecretFiles);
        message = "services.agent-harbor.access-point.inboundEmailSecrets.*File must be absolute runtime paths outside the Nix store.";
      }
      {
        assertion =
          !lib.any (variable: inboundSecretFiles ? ${variable}) inboundSecrets.fromEnvironmentFile;
        message = "An inbound email secret is both set through an inboundEmailSecrets.*File option and listed in inboundEmailSecrets.fromEnvironmentFile; choose one source.";
      }
      {
        assertion = inboundSecrets.fromEnvironmentFile == [ ] || servingEnvironmentFile != null;
        message = "inboundEmailSecrets.fromEnvironmentFile names secrets of the serving EnvironmentFile, but neither servingSecretsFile (real-hosted) nor secretsFile is set.";
      }
    ];

    # System user and group for the service
    users.users.${cfg.user} = {
      isSystemUser = true;
      group = cfg.group;
      description = "Agent Harbor Access Point service user";
      home = cfg.stateDir;
      createHome = true;
    };

    users.groups.${cfg.group} = { };

    # State directory with proper permissions
    systemd.tmpfiles.rules = [
      "d ${cfg.stateDir} 0750 ${cfg.user} ${cfg.group} -"
      "d ${cfg.stateDir}/logs 0750 ${cfg.user} ${cfg.group} -"
    ];

    # Credential-free release gate. It reads only variable names, proves the two
    # files do not alias (including symlinks), and emits a value-free JSON
    # allowlist/provenance report. Both migration and serving require success.
    systemd.services.agent-harbor-access-point-preflight = lib.mkIf realHosted {
      description = "Agent Harbor hosted credential separation preflight";
      before = [
        "agent-harbor-migrate.service"
        "agent-harbor-access-point.service"
      ];
      restartTriggers = [
        cfg.migratePackage
      ];
      serviceConfig = {
        Type = "oneshot";
        User = "root";
        Group = "root";
        ExecStart = ''
          ${cfg.migratePackage}/bin/ah-migrate preflight \
            --migration-environment-file ${cfg.migrationSecretsFile} \
            --serving-environment-file ${cfg.servingSecretsFile}
        '';
        RemainAfterExit = true;
        NoNewPrivileges = true;
        PrivateTmp = true;
        ProtectSystem = "strict";
        ProtectHome = true;
        RestrictAddressFamilies = [ "AF_UNIX" ];
        CapabilityBoundingSet = "";
        StandardOutput = "journal";
        StandardError = "journal";
        SyslogIdentifier = "agent-harbor-access-point-preflight";
      };
    };

    # Privileged one-shot migration. Its EnvironmentFile is never inherited by
    # the serving unit. A failed phase/preflight is a hard Requires dependency,
    # so the release cannot degrade into a serving crash loop.
    systemd.services.agent-harbor-migrate = lib.mkIf realHosted {
      description = "Agent Harbor hosted database migration";
      requires = [ "agent-harbor-access-point-preflight.service" ];
      after = [
        "agent-harbor-access-point-preflight.service"
        "network-online.target"
      ]
      ++ lib.optional (lib.hasPrefix "postgres" cfg.settings.databaseUrl) "postgresql.service";
      before = [ "agent-harbor-access-point.service" ];
      wants = [ "network-online.target" ];
      restartTriggers = [
        cfg.migratePackage
        cfg.package
        configFile
      ];
      serviceConfig = {
        Type = "oneshot";
        User = cfg.user;
        Group = cfg.group;
        ExecStart = "${cfg.migratePackage}/bin/ah-migrate run --phase ${cfg.migrationPhase}";
        EnvironmentFile = cfg.migrationSecretsFile;
        WorkingDirectory = cfg.stateDir;
        RemainAfterExit = true;
        NoNewPrivileges = true;
        PrivateTmp = true;
        PrivateDevices = true;
        ProtectSystem = "strict";
        ProtectHome = true;
        ProtectKernelTunables = true;
        ProtectKernelModules = true;
        ProtectControlGroups = true;
        RestrictAddressFamilies = [
          "AF_INET"
          "AF_INET6"
          "AF_UNIX"
        ];
        CapabilityBoundingSet = "";
        StandardOutput = "journal";
        StandardError = "journal";
        SyslogIdentifier = "agent-harbor-migrate";
      };
    };

    # Main systemd service
    systemd.services.agent-harbor-access-point = {
      description = "Agent Harbor Access Point";
      documentation = [ "https://github.com/agent-harbor/agent-harbor" ];

      after = [
        "network.target"
      ]
      ++ lib.optional (lib.hasPrefix "postgres" cfg.settings.databaseUrl) "postgresql.service"
      ++ lib.optional realHosted "agent-harbor-access-point-preflight.service"
      ++ lib.optional realHosted "agent-harbor-migrate.service";
      requires = lib.optionals realHosted [
        "agent-harbor-access-point-preflight.service"
        "agent-harbor-migrate.service"
      ];
      wants = [ "network-online.target" ];
      wantedBy = [ "multi-user.target" ];

      # Service configuration
      serviceConfig = {
        Type = "simple";
        User = cfg.user;
        Group = cfg.group;

        # Command to run
        ExecStart = if inboundSecretFiles == { } then serverCommand else "${serverLauncher}";

        # Environment variables
        EnvironmentFile = lib.mkIf (servingEnvironmentFile != null) servingEnvironmentFile;

        # Inbound email secret files, exported by serverLauncher.
        LoadCredential = lib.mkIf (inboundSecretFiles != { }) (
          lib.mapAttrsToList (variable: path: "${credentialName variable}:${path}") inboundSecretFiles
        );

        # Working directory
        WorkingDirectory = cfg.stateDir;

        # Restart policy
        Restart = "always";
        RestartSec = 5;

        # Security hardening
        # See systemd.exec(5) for documentation

        # Sandboxing
        DynamicUser = false; # We create a dedicated user for state persistence
        NoNewPrivileges = true;
        PrivateTmp = true;
        PrivateDevices = true;
        ProtectSystem = "strict";
        ProtectHome = true;
        ProtectKernelTunables = true;
        ProtectKernelModules = true;
        ProtectControlGroups = true;
        ProtectClock = true;
        ProtectHostname = true;

        # Filesystem access - state directory and configured workspace prefixes
        ReadWritePaths = [ cfg.stateDir ] ++ cfg.settings.execution.allowedWorkspacePrefixes;

        # Network access
        RestrictAddressFamilies = [
          "AF_INET"
          "AF_INET6"
          "AF_UNIX"
        ];

        # System calls
        SystemCallFilter = [
          "@system-service"
          "~@privileged"
          "~@resources"
        ];
        SystemCallErrorNumber = "EPERM";

        # Capabilities
        CapabilityBoundingSet = "";
        AmbientCapabilities = "";

        # Namespace isolation
        PrivateNetwork = false; # Needs network access

        # Limit resources
        LimitNOFILE = 65536;
        TasksMax = 4096;

        # Logging
        StandardOutput = "journal";
        StandardError = "journal";
        SyslogIdentifier = "agent-harbor-access-point";

        # Health check (watchdog)
        # The service should call sd_notify(0, "WATCHDOG=1") periodically
        # For now, we don't enable watchdog until the service implements it
        # WatchdogSec = 30;
      };

      # Environment variables for the service
      environment = {
        # Rust logging configuration
        RUST_LOG = "info,ah_rest_server=debug";
      }
      // lib.optionalAttrs (!realHosted) {
        # Compatibility/local deployments retain the historical database path.
        AH_DATABASE_PATH = cfg.settings.databaseUrl;
      };
    };

    # Firewall configuration (optional)
    # Users should explicitly open ports in their configuration
    # networking.firewall.allowedTCPPorts = [ cfg.settings.port ];

    # TLS/ACME configuration (if enabled)
    security.acme = lib.mkIf cfg.tls.enable {
      acceptTerms = true;
      defaults.email = lib.mkDefault "admin@${cfg.tls.acmeHost}";
    };

    # Optional: Configure nginx as reverse proxy for TLS termination
    # Users can enable this or use their own reverse proxy configuration
    # services.nginx = lib.mkIf cfg.tls.enable {
    #   enable = true;
    #   virtualHosts.${cfg.tls.acmeHost} = {
    #     enableACME = true;
    #     forceSSL = true;
    #     locations."/" = {
    #       proxyPass = "http://127.0.0.1:${toString cfg.settings.port}";
    #       proxyWebsockets = true;
    #     };
    #   };
    # };
  };
}
