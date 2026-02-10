# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# NixOS module for Agent Harbor Admin API service
#
# This module provides a production-ready systemd service for running the
# Agent Harbor Admin Dashboard Backend API (ah-admin-api) for managing
# tenants, quotas, API keys, usage statistics, and audit logs.
#
# Features:
# - Tenant CRUD operations for multi-tenant management
# - Quota configuration and enforcement
# - API key generation with Argon2 hashing
# - Usage statistics and audit log querying
# - OpenAPI/Swagger documentation
# - Security hardening with systemd sandboxing
# - Secrets management via sops-nix
#
# See specs/Public/Multi-Tenant-Access-Point.status.org M14-M16 for design details.

{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.services.agent-harbor.admin-api;

  # Generate TOML configuration file from Nix options
  configFile = pkgs.writeText "ah-admin-api.toml" (
    lib.generators.toINI { } {
      server = {
        port = cfg.settings.port;
        database_url = cfg.settings.databaseUrl;
      }
      // lib.optionalAttrs (cfg.settings.bindAddress != null) {
        bind_addr = cfg.settings.bindAddress;
      };

      security = {
        require_admin_role = cfg.settings.security.requireAdminRole;
        jwt_issuer = cfg.settings.security.jwtIssuer;
      }
      // lib.optionalAttrs (cfg.settings.security.allowedOrigins != [ ]) {
        allowed_origins = cfg.settings.security.allowedOrigins;
      };

      rate_limit = {
        requests_per_second = cfg.settings.rateLimit.requestsPerSecond;
        burst_size = cfg.settings.rateLimit.burstSize;
      };

      audit = {
        enabled = cfg.settings.audit.enable;
        retention_days = cfg.settings.audit.retentionDays;
      };
    }
  );

  # Environment variables for runtime configuration
  # Secrets should be injected via environment variables, not config files
  environmentFile = if cfg.secretsFile != null then cfg.secretsFile else null;

in
{
  options.services.agent-harbor.admin-api = {
    enable = lib.mkEnableOption "Agent Harbor Admin API service";

    package = lib.mkOption {
      type = lib.types.package;
      default = pkgs.ah-admin-api or (throw "ah-admin-api package not available");
      defaultText = lib.literalExpression "pkgs.ah-admin-api";
      description = ''
        The Agent Harbor Admin API package to use.

        By default, uses the ah-admin-api package from the flake.
        You can override this to use a custom build or specific version.
      '';
    };

    settings = {
      port = lib.mkOption {
        type = lib.types.port;
        default = 3001;
        description = ''
          HTTP port for the Admin API server.

          The server will bind to 127.0.0.1:port by default.
          This port should be different from the main access point port (3000).
          To bind to all interfaces, set bindAddress explicitly.
        '';
      };

      bindAddress = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "0.0.0.0:3001";
        description = ''
          Full bind address for the Admin API server.

          If null, the server binds to 127.0.0.1:port (localhost only).
          For production, the admin API should typically only be accessible
          from trusted networks or via a reverse proxy.
        '';
      };

      databaseUrl = lib.mkOption {
        type = lib.types.str;
        default = "postgresql://agent-harbor@/agent_harbor?host=/run/pgbouncer";
        example = "postgresql://admin:pass@localhost:5432/agent_harbor";
        description = ''
          PostgreSQL database connection URL.

          The Admin API requires PostgreSQL for multi-tenant data storage.
          SQLite is not supported for the admin API as it requires
          full ACID compliance for tenant operations.

          Security: For production, use secretsFile to inject credentials
          via environment variable AH_ADMIN_DATABASE_URL instead of storing
          them in the Nix configuration.
        '';
      };

      security = {
        requireAdminRole = lib.mkOption {
          type = lib.types.bool;
          default = true;
          description = ''
            Require admin role in JWT claims to access the API.

            When true (default): Only users with 'admin' role can access endpoints.
            When false: Any authenticated user can access (development only).

            Warning: Never disable this in production deployments.
          '';
        };

        jwtIssuer = lib.mkOption {
          type = lib.types.str;
          default = "agent-harbor";
          description = ''
            Expected JWT issuer claim for token validation.

            Tokens with a different issuer will be rejected.
            Must match the issuer configured in your identity provider.
          '';
        };

        allowedOrigins = lib.mkOption {
          type = lib.types.listOf lib.types.str;
          default = [ ];
          example = [ "https://admin.example.com" ];
          description = ''
            Allowed CORS origins for the Admin API.

            When empty (default): Only same-origin requests are allowed.
            When set: These origins are allowed for cross-origin requests.

            For production, set this to the admin dashboard URL only.
          '';
        };
      };

      rateLimit = {
        requestsPerSecond = lib.mkOption {
          type = lib.types.int;
          default = 10;
          description = ''
            Maximum requests per second per authenticated user.

            Default: 10 req/s (higher than tenant API since admin operations
            are less frequent but may involve batch operations).

            This protects the server from abuse while allowing efficient
            administrative workflows.
          '';
        };

        burstSize = lib.mkOption {
          type = lib.types.int;
          default = 50;
          description = ''
            Maximum burst size for rate limiting.

            Allows clients to briefly exceed the rate limit by this amount.
            Default: 50 requests (allows batch operations).
          '';
        };
      };

      audit = {
        enable = lib.mkOption {
          type = lib.types.bool;
          default = true;
          description = ''
            Enable audit logging for all admin operations.

            When enabled (default): All create, update, delete operations
            are logged with actor, action, resource, and timestamp.

            Audit logs are essential for security compliance and debugging.
          '';
        };

        retentionDays = lib.mkOption {
          type = lib.types.int;
          default = 90;
          description = ''
            Number of days to retain audit log entries.

            Default: 90 days (3 months).

            Older entries are automatically purged to manage database size.
            Set to 0 to disable automatic purging (not recommended).
          '';
        };
      };
    };

    secretsFile = lib.mkOption {
      type = lib.types.nullOr lib.types.path;
      default = null;
      example = lib.literalExpression "config.sops.secrets.\"agent-harbor/admin-secrets\".path";
      description = ''
        Path to a file containing secrets as environment variables.

        The file should be in the format:
          AH_ADMIN_JWT_SECRET=your-jwt-secret-here
          AH_ADMIN_DATABASE_URL=postgresql://user:pass@host:port/dbname

        For production deployments, use sops-nix to encrypt secrets:

          sops.secrets."agent-harbor/admin-secrets" = {
            format = "dotenv";
            owner = "agent-harbor-admin";
            group = "agent-harbor-admin";
            mode = "0400";
          };

          services.agent-harbor.admin-api.secretsFile =
            config.sops.secrets."agent-harbor/admin-secrets".path;

        Available environment variables:
        - AH_ADMIN_JWT_SECRET: JWT signing secret (required)
        - AH_ADMIN_DATABASE_URL: Override databaseUrl setting
      '';
    };

    user = lib.mkOption {
      type = lib.types.str;
      default = "agent-harbor-admin";
      description = ''
        System user to run the service as.

        The user will be created automatically if it doesn't exist.
        For security, the service runs as a dedicated unprivileged user
        separate from the main access point service.
      '';
    };

    group = lib.mkOption {
      type = lib.types.str;
      default = "agent-harbor-admin";
      description = ''
        System group for the service user.

        The group will be created automatically if it doesn't exist.
      '';
    };

    stateDir = lib.mkOption {
      type = lib.types.str;
      default = "/var/lib/agent-harbor-admin";
      description = ''
        Directory for persistent state (logs, cache, etc.)

        This directory is created automatically with proper permissions.
        It must be writable by the service user.
      '';
    };
  };

  config = lib.mkIf cfg.enable {
    # Assertions for configuration validation
    assertions = [
      {
        assertion = cfg.secretsFile != null;
        message = ''
          Admin API requires secretsFile to be set for JWT authentication.

          Example configuration:
            services.agent-harbor.admin-api.secretsFile = "/etc/secrets/admin-api";

          The file must contain at least:
            AH_ADMIN_JWT_SECRET=your-jwt-secret-here
        '';
      }
      {
        assertion = lib.hasPrefix "postgres" cfg.settings.databaseUrl;
        message = ''
          Admin API requires PostgreSQL database.
          SQLite is not supported for multi-tenant administration.

          Example:
            services.agent-harbor.admin-api.settings.databaseUrl =
              "postgresql://admin@/agent_harbor?host=/run/pgbouncer";
        '';
      }
    ];

    # System user and group for the service
    users.users.${cfg.user} = {
      isSystemUser = true;
      group = cfg.group;
      description = "Agent Harbor Admin API service user";
      home = cfg.stateDir;
      createHome = true;
    };

    users.groups.${cfg.group} = { };

    # State directory with proper permissions
    systemd.tmpfiles.rules = [
      "d ${cfg.stateDir} 0750 ${cfg.user} ${cfg.group} -"
      "d ${cfg.stateDir}/logs 0750 ${cfg.user} ${cfg.group} -"
    ];

    # Main systemd service
    systemd.services.agent-harbor-admin-api = {
      description = "Agent Harbor Admin API";
      documentation = [ "https://github.com/blocksense-network/agent-harbor" ];

      after = [
        "network.target"
        "postgresql.service"
      ];
      wants = [ "network-online.target" ];
      wantedBy = [ "multi-user.target" ];

      # Service configuration
      serviceConfig = {
        Type = "simple";
        User = cfg.user;
        Group = cfg.group;

        # Command to run
        ExecStart = ''
          ${cfg.package}/bin/ah-admin-api \
            --config ${configFile} \
            --bind 127.0.0.1:${toString cfg.settings.port}
        '';

        # Environment variables
        EnvironmentFile = lib.mkIf (environmentFile != null) environmentFile;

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

        # Filesystem access - state directory only
        ReadWritePaths = [ cfg.stateDir ];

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
        LimitNOFILE = 16384;
        TasksMax = 256;

        # Logging
        StandardOutput = "journal";
        StandardError = "journal";
        SyslogIdentifier = "agent-harbor-admin-api";
      };

      # Environment variables for the service
      environment = {
        # Rust logging configuration
        RUST_LOG = "info,ah_admin_api=debug";
        # Database URL from config
        AH_ADMIN_DATABASE_URL = cfg.settings.databaseUrl;
      };
    };
  };
}
