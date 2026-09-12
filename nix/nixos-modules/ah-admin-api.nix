# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# NixOS module for Agent Harbor Admin API service
#
# This module secures the systemd credential boundary for ah-admin-api. It is
# not evidence that every Admin/WebUI operation is ready for a restricted
# production role: the remaining catalog and authority work is tracked in
# specs/Public/Org-Team.milestones.org OT8.
#
# Features:
# - Runtime-only request-role and narrow maintenance-resolver DSNs,
#   org-context signer, and auth credentials
# - Explicit bind address and port
# - Security hardening with systemd sandboxing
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
        example = "0.0.0.0";
        description = ''
          Host address for the Admin API server. The port is configured
          separately by settings.port.

          If null, the server binds to 127.0.0.1:port (localhost only).
          For production, the admin API should typically only be accessible
          from trusted networks or via a reverse proxy.
        '';
      };

    };

    servingSecretsFile = lib.mkOption {
      # A string (not `types.path`) prevents a path literal from copying a
      # credential file into the Nix store during module evaluation.
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = ''
        Runtime-only systemd EnvironmentFile for the restricted Admin API
        serving process. The file must live outside the Nix store and contain:

          AH_SERVING_DATABASE_URL=postgresql://ah_request:...@db/agent_harbor
          AH_MAINTENANCE_DATABASE_URL=postgresql://dedicated-jit-login:...@db/agent_harbor
          AH_ORG_CONTEXT_HMAC_KEY=exact-32-byte-hex-or-base64
          ADMIN_API_BEARER_TOKENS=admin-token

        Tenant portal deployments additionally provide
        PORTAL_API_SESSION_TOKENS and/or PORTAL_API_ACCEPT_API_KEYS. Enabling
        hosted API-key authentication also requires a distinct
        AH_MAINTENANCE_DATABASE_URL whose non-owner JIT login can become the
        exact prepared SELECT-only maintenance role. The binary validates both
        its session and active principal and uses it only for the read-only
        pre-org candidate lookup; all post-verification lifecycle checks and
        writes return to the signed request-role transaction.

        Secret values are read only by systemd at process start. This module
        never renders a database URL, HMAC key, or authentication token into a
        command line, generated configuration, restart trigger, or derivation.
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
        assertion = cfg.servingSecretsFile != null;
        message = ''
          Admin API requires servingSecretsFile with its request-role database
          identity, organization-context key, and authentication credentials.

          Example configuration:
            services.agent-harbor.admin-api.servingSecretsFile =
              "/run/credentials/agent-harbor-admin.env";
        '';
      }
      {
        assertion =
          cfg.servingSecretsFile == null
          || (
            lib.hasPrefix "/" cfg.servingSecretsFile
            && !(lib.hasPrefix builtins.storeDir cfg.servingSecretsFile)
          );
        message = "Admin API servingSecretsFile must be an absolute runtime path outside the Nix store.";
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
      documentation = [ "https://github.com/agent-harbor/agent-harbor" ];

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
            --bind ${
              lib.escapeShellArg (
                if cfg.settings.bindAddress != null then cfg.settings.bindAddress else "127.0.0.1"
              )
            } \
            --port ${toString cfg.settings.port}
        '';

        # Credential values remain outside the Nix store and command line.
        EnvironmentFile = cfg.servingSecretsFile;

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
      };
    };
  };
}
