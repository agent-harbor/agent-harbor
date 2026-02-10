# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# NixOS module for Agent Harbor WebUI (Admin Dashboard + Tenant Portal)
#
# This module provides a production-ready configuration for serving the
# Agent Harbor web interface, which includes:
# - Admin Dashboard (/admin/*) - For platform administrators
# - Tenant Portal (/portal/*) - For tenant self-service
# - Main application UI (/*) - Task management interface
#
# Features:
# - SolidJS SSR application with Node.js runtime
# - Nginx reverse proxy with TLS termination
# - Static asset caching with optimal cache headers
# - Security headers (CSP, HSTS, X-Frame-Options, etc.)
# - Health check endpoints for load balancers
# - Prometheus metrics via nginx-prometheus-exporter
#
# Architecture:
# The WebUI is a SolidJS application built with Vinxi that supports
# server-side rendering. It runs as a Node.js process and serves
# both SSR pages and static assets. Nginx sits in front for:
# - TLS termination (ACME/Let's Encrypt)
# - Static asset caching
# - Security headers
# - Request logging
#
# See specs/Public/Multi-Tenant-Access-Point.status.org M15-M16 for design details.

{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.services.agent-harbor.webui;

  # Generate Node.js environment configuration
  nodeEnvFile = pkgs.writeText "ah-webui.env" ''
    NODE_ENV=production
    PORT=${toString cfg.settings.port}
    HOST=${cfg.settings.host}
    ${lib.optionalString (cfg.settings.apiBaseUrl != null) "API_BASE_URL=${cfg.settings.apiBaseUrl}"}
    ${lib.optionalString (
      cfg.settings.adminApiBaseUrl != null
    ) "ADMIN_API_BASE_URL=${cfg.settings.adminApiBaseUrl}"}
  '';

in
{
  options.services.agent-harbor.webui = {
    enable = lib.mkEnableOption "Agent Harbor WebUI (Admin Dashboard + Tenant Portal)";

    package = lib.mkOption {
      type = lib.types.package;
      default = pkgs.ah-webui or (throw "ah-webui package not available");
      defaultText = lib.literalExpression "pkgs.ah-webui";
      description = ''
        The Agent Harbor WebUI package to use.

        This should be the built SolidJS application with SSR support.
        The package must include the Node.js server and all static assets.
      '';
    };

    settings = {
      port = lib.mkOption {
        type = lib.types.port;
        default = 3002;
        description = ''
          Port for the Node.js SSR server (internal).

          This is the port where the Node.js process listens.
          Nginx will proxy requests to this port.
          This should not be exposed directly to the internet.
        '';
      };

      host = lib.mkOption {
        type = lib.types.str;
        default = "127.0.0.1";
        description = ''
          Host address for the Node.js SSR server to bind to.

          Default: 127.0.0.1 (localhost only, proxied by nginx).
          Do not change this unless you have a specific reason.
        '';
      };

      apiBaseUrl = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "http://127.0.0.1:3000";
        description = ''
          Base URL for the Access Point REST API.

          The WebUI makes server-side requests to this URL.
          If null, defaults to the configured access point service.
        '';
      };

      adminApiBaseUrl = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "http://127.0.0.1:3001";
        description = ''
          Base URL for the Admin API.

          The Admin Dashboard makes server-side requests to this URL.
          If null, defaults to the configured admin-api service.
        '';
      };
    };

    nginx = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = ''
          Enable nginx reverse proxy for the WebUI.

          When enabled (default): Nginx is configured to proxy requests
          to the Node.js server with TLS, caching, and security headers.

          When disabled: You must configure your own reverse proxy.
        '';
      };

      domain = lib.mkOption {
        type = lib.types.str;
        example = "app.example.com";
        description = ''
          Domain name for the WebUI.

          This is the public-facing domain that users will access.
          Required for ACME/Let's Encrypt certificate provisioning when TLS is enabled.
        '';
      };

      tls = {
        enable = lib.mkOption {
          type = lib.types.bool;
          default = true;
          description = ''
            Enable TLS/HTTPS with ACME (Let's Encrypt) automation.

            When enabled (default): Nginx will obtain and renew TLS certificates
            automatically via Let's Encrypt, and force HTTPS.

            When disabled: Nginx will serve HTTP only (development use).
          '';
        };

        acmeEmail = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          example = "admin@example.com";
          description = ''
            Email address for ACME/Let's Encrypt notifications.

            Required when tls.enable is true.
          '';
        };
      };

      caching = {
        staticAssetsTtl = lib.mkOption {
          type = lib.types.str;
          default = "1y";
          description = ''
            Cache TTL for static assets (JS, CSS, images).

            These assets have content hashes in filenames, so they can be
            cached indefinitely. Default: 1 year.
          '';
        };

        htmlTtl = lib.mkOption {
          type = lib.types.str;
          default = "0";
          description = ''
            Cache TTL for HTML pages.

            HTML pages should not be cached to ensure users get the latest
            version. Default: 0 (no caching).
          '';
        };
      };

      securityHeaders = {
        enable = lib.mkOption {
          type = lib.types.bool;
          default = true;
          description = ''
            Enable security headers in HTTP responses.

            Adds headers like Content-Security-Policy, X-Frame-Options,
            HSTS, etc. to protect against common web vulnerabilities.
          '';
        };

        contentSecurityPolicy = lib.mkOption {
          type = lib.types.str;
          default = "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data: https:; connect-src 'self' wss: https:; font-src 'self'; frame-ancestors 'none'";
          description = ''
            Content-Security-Policy header value.

            Default policy:
            - Only load resources from same origin
            - Allow inline scripts (required for SolidJS hydration)
            - Allow inline styles (required for Tailwind)
            - Allow images from same origin, data URIs, and HTTPS
            - Allow WebSocket and HTTPS connections
            - Prevent embedding in frames (clickjacking protection)
          '';
        };

        xFrameOptions = lib.mkOption {
          type = lib.types.str;
          default = "DENY";
          description = ''
            X-Frame-Options header value.

            DENY (default): Cannot be embedded in frames/iframes.
            SAMEORIGIN: Can be embedded in same-origin frames.
          '';
        };
      };

      monitoring = {
        enable = lib.mkOption {
          type = lib.types.bool;
          default = true;
          description = ''
            Enable nginx status endpoint for monitoring.

            Exposes /nginx_status for Prometheus nginx exporter.
          '';
        };
      };
    };

    user = lib.mkOption {
      type = lib.types.str;
      default = "agent-harbor-webui";
      description = ''
        System user to run the Node.js service as.

        The user will be created automatically if it doesn't exist.
      '';
    };

    group = lib.mkOption {
      type = lib.types.str;
      default = "agent-harbor-webui";
      description = ''
        System group for the service user.
      '';
    };

    stateDir = lib.mkOption {
      type = lib.types.str;
      default = "/var/lib/agent-harbor-webui";
      description = ''
        Directory for persistent state (logs, cache, etc.)
      '';
    };
  };

  config = lib.mkIf cfg.enable {
    # Assertions for configuration validation
    assertions = [
      {
        assertion = !cfg.nginx.enable || cfg.nginx.domain != "";
        message = ''
          WebUI nginx is enabled but domain is not set.
          Specify the domain name for the WebUI:

            services.agent-harbor.webui.nginx.domain = "app.example.com";
        '';
      }
      {
        assertion = !cfg.nginx.tls.enable || cfg.nginx.tls.acmeEmail != null;
        message = ''
          WebUI TLS is enabled but acmeEmail is not set.
          Provide an email address for ACME/Let's Encrypt:

            services.agent-harbor.webui.nginx.tls.acmeEmail = "admin@example.com";
        '';
      }
    ];

    # System user and group for the service
    users.users.${cfg.user} = {
      isSystemUser = true;
      group = cfg.group;
      description = "Agent Harbor WebUI service user";
      home = cfg.stateDir;
      createHome = true;
    };

    users.groups.${cfg.group} = { };

    # State directory with proper permissions
    systemd.tmpfiles.rules = [
      "d ${cfg.stateDir} 0750 ${cfg.user} ${cfg.group} -"
      "d ${cfg.stateDir}/logs 0750 ${cfg.user} ${cfg.group} -"
    ];

    # Node.js SSR server service
    systemd.services.agent-harbor-webui = {
      description = "Agent Harbor WebUI (SolidJS SSR)";
      documentation = [ "https://github.com/blocksense-network/agent-harbor" ];

      after = [
        "network.target"
      ];
      wants = [ "network-online.target" ];
      wantedBy = [ "multi-user.target" ];

      serviceConfig = {
        Type = "simple";
        User = cfg.user;
        Group = cfg.group;

        # Command to run the Node.js server
        ExecStart = "${pkgs.nodejs}/bin/node ${cfg.package}/server.js";

        # Environment file
        EnvironmentFile = nodeEnvFile;

        # Working directory
        WorkingDirectory = cfg.stateDir;

        # Restart policy
        Restart = "always";
        RestartSec = 5;

        # Security hardening
        NoNewPrivileges = true;
        PrivateTmp = true;
        PrivateDevices = true;
        ProtectSystem = "strict";
        ProtectHome = true;
        ProtectKernelTunables = true;
        ProtectKernelModules = true;
        ProtectControlGroups = true;

        # Filesystem access
        ReadWritePaths = [ cfg.stateDir ];

        # Network access
        RestrictAddressFamilies = [
          "AF_INET"
          "AF_INET6"
          "AF_UNIX"
        ];

        # Limit resources
        LimitNOFILE = 16384;
        TasksMax = 256;

        # Logging
        StandardOutput = "journal";
        StandardError = "journal";
        SyslogIdentifier = "agent-harbor-webui";
      };

      environment = {
        NODE_ENV = "production";
        PORT = toString cfg.settings.port;
        HOST = cfg.settings.host;
      };
    };

    # Configure nginx reverse proxy
    services.nginx = lib.mkIf cfg.nginx.enable {
      enable = true;

      # Performance settings
      recommendedGzipSettings = true;
      recommendedOptimisation = true;
      recommendedProxySettings = true;
      recommendedTlsSettings = lib.mkIf cfg.nginx.tls.enable true;

      # Virtual host configuration
      virtualHosts.${cfg.nginx.domain} = {
        # ACME certificate (if TLS enabled)
        enableACME = cfg.nginx.tls.enable;
        forceSSL = cfg.nginx.tls.enable;

        # Root for static assets (fallback)
        root = "${cfg.package}/dist/public";

        # Security headers
        extraConfig = lib.optionalString cfg.nginx.securityHeaders.enable ''
          # Security headers
          add_header X-Frame-Options "${cfg.nginx.securityHeaders.xFrameOptions}" always;
          add_header X-Content-Type-Options "nosniff" always;
          add_header X-XSS-Protection "1; mode=block" always;
          add_header Referrer-Policy "strict-origin-when-cross-origin" always;
          add_header Content-Security-Policy "${cfg.nginx.securityHeaders.contentSecurityPolicy}" always;

          ${lib.optionalString cfg.nginx.tls.enable ''
            # HSTS (HTTP Strict Transport Security)
            add_header Strict-Transport-Security "max-age=31536000; includeSubDomains; preload" always;
          ''}
        '';

        locations = {
          # Health check endpoint (for load balancers)
          "/healthz" = {
            extraConfig = ''
              access_log off;
              return 200 "healthy\n";
              add_header Content-Type text/plain;
            '';
          };

          # Nginx status for monitoring
          "/nginx_status" = lib.mkIf cfg.nginx.monitoring.enable {
            extraConfig = ''
              allow 127.0.0.1;
              deny all;
              stub_status on;
              access_log off;
            '';
          };

          # Static assets with long cache TTL
          # Assets have content hashes in filenames (e.g., app.abc123.js)
          "/_build/" = {
            root = "${cfg.package}/dist/public";
            extraConfig = ''
              expires ${cfg.nginx.caching.staticAssetsTtl};
              add_header Cache-Control "public, immutable";
              access_log off;
            '';
          };

          # Static assets directory
          "/assets/" = {
            root = "${cfg.package}/dist/public";
            extraConfig = ''
              expires ${cfg.nginx.caching.staticAssetsTtl};
              add_header Cache-Control "public, immutable";
              access_log off;
            '';
          };

          # Proxy all other requests to Node.js SSR server
          "/" = {
            proxyPass = "http://${cfg.settings.host}:${toString cfg.settings.port}";
            proxyWebsockets = true;
            extraConfig = ''
              # No caching for SSR pages
              add_header Cache-Control "no-cache, no-store, must-revalidate";
              add_header Pragma "no-cache";
              add_header Expires "0";

              # Proxy headers
              proxy_set_header Host $host;
              proxy_set_header X-Real-IP $remote_addr;
              proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
              proxy_set_header X-Forwarded-Proto $scheme;

              # Timeouts for SSR
              proxy_connect_timeout 60s;
              proxy_send_timeout 60s;
              proxy_read_timeout 60s;
            '';
          };
        };
      };
    };

    # ACME configuration for TLS
    security.acme = lib.mkIf (cfg.nginx.enable && cfg.nginx.tls.enable) {
      acceptTerms = true;
      defaults.email = cfg.nginx.tls.acmeEmail;
    };

    # Open firewall ports
    networking.firewall.allowedTCPPorts = lib.mkIf cfg.nginx.enable (
      if cfg.nginx.tls.enable then
        [
          80
          443
        ]
      else
        [ 80 ]
    );
  };
}
