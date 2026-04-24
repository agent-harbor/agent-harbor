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
# - Secrets management via sops-nix
# - Agent Client Protocol (ACP) gateway support
#
# See specs/Public/Multi-Tenant-Access-Point.status.org for design details.

{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.services.agent-harbor.access-point;

  # Generate TOML configuration file from Nix options
  configFile = pkgs.writeText "ah-access-point.toml" (
    lib.generators.toINI { } {
      server = {
        port = cfg.settings.port;
        database_path = cfg.settings.databaseUrl;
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
        allowed_workspace_prefixes = lib.concatStringsSep "," cfg.settings.execution.allowedWorkspacePrefixes;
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
  );

  # Environment variables for runtime configuration
  # Secrets should be injected via environment variables, not config files
  environmentFile = if cfg.secretsFile != null then cfg.secretsFile else null;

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

          Security: For production, use secretsFile to inject credentials
          via environment variable AH_DATABASE_URL instead of storing them
          in the Nix configuration.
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
            - Requires jwtSecret configuration (via secretsFile)

          See specs/Public/Multi-Tenant-Access-Point.status.org for details.
        '';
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
            Enable sandbox execution (firejail, bubblewrap, etc.)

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
    };

    secretsFile = lib.mkOption {
      type = lib.types.nullOr lib.types.path;
      default = null;
      example = lib.literalExpression "config.sops.secrets.\"agent-harbor/secrets\".path";
      description = ''
        Path to a file containing secrets as environment variables.

        The file should be in the format:
          AH_JWT_SECRET=your-secret-key-here
          AH_API_KEY=your-api-key-here
          AH_DATABASE_URL=postgresql://user:pass@host:port/dbname

        For production deployments, use sops-nix to encrypt secrets:

          sops.secrets."agent-harbor/secrets" = {
            format = "dotenv";
            owner = "agent-harbor";
            group = "agent-harbor";
            mode = "0400";
          };

          services.agent-harbor.access-point.secretsFile =
            config.sops.secrets."agent-harbor/secrets".path;

        Available environment variables:
        - AH_JWT_SECRET: JWT signing secret (required for multi-tenant mode)
        - AH_API_KEY: API key for basic authentication
        - AH_DATABASE_URL: Override databaseUrl setting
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
        assertion = cfg.settings.deploymentMode == "single-user" || cfg.secretsFile != null;
        message = ''
          Multi-tenant deployment mode requires secretsFile to be set.
          JWT authentication needs AH_JWT_SECRET environment variable.

          Example configuration:
            services.agent-harbor.access-point.secretsFile = "/etc/secrets/agent-harbor";
        '';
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

    # Main systemd service
    systemd.services.agent-harbor-access-point = {
      description = "Agent Harbor Access Point";
      documentation = [ "https://github.com/blocksense-network/agent-harbor" ];

      after = [
        "network.target"
      ]
      ++ lib.optional (lib.hasPrefix "postgres" cfg.settings.databaseUrl) "postgresql.service";
      wants = [ "network-online.target" ];
      wantedBy = [ "multi-user.target" ];

      # Service configuration
      serviceConfig = {
        Type = "simple";
        User = cfg.user;
        Group = cfg.group;

        # Command to run
        ExecStart = ''
          ${cfg.package}/bin/ah-rest-server \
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
        # Ensure the service uses the correct database path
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
