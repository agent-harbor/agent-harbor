# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# NixOS module for Agent Harbor Load Balancer (nginx reverse proxy)
#
# This module provides production-ready nginx reverse proxy configuration with
# load balancing across multiple Agent Harbor access point instances.
#
# Features:
# - HTTP/HTTPS load balancing with health checks
# - Sticky sessions for SSE/WebSocket connections
# - Rate limiting at proxy level
# - TLS in three modes (`tls.mode`, specs/One-Click-Cloud-Launchers.md
#   § Automatic TLS Provisioning): ACME/Let's Encrypt for a public domain,
#   the hub's internal CA for a raw IP or tailnet name, or an
#   operator-supplied certificate; plus a fourth, `runtime`, for a host that
#   chooses among them at boot (the OSS Hub appliance, which reads its
#   certificate from a slot a unit of the host fills)
# - Security headers (HSTS, X-Frame-Options, etc.)
# - Prometheus metrics via nginx-prometheus-exporter
# - SSL/TLS best practices (TLS 1.2+, strong ciphers)
# - Backend connection pooling and keepalive
#
# Health Check Strategy:
# - nginx upstream module with max_fails and fail_timeout
# - Passive health checks (monitors actual request failures)
# - Backends marked unhealthy after max_fails consecutive failures
# - Automatic recovery after fail_timeout elapses
#
# Sticky Session Strategy:
# - Uses ip_hash directive for connection affinity (built-in nginx)
# - SSE/WebSocket connections route to same backend consistently
# - Fallback to round-robin if ip_hash fails
# - Alternative: cookie-based sticky sessions (requires nginx-sticky-module)
#
# See specs/Multi-Tenant-Access-Point.status.org M10 for design details.

{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.services.agent-harbor.load-balancer;

  acmeMode = cfg.tls.mode == "acme";

  # The runtime mode (the OSS Hub appliance, specs/One-Click-Cloud-Launchers.md
  # § Runtime Selection of TLS Mode and Database): neither the domain nor the
  # certificate is known when the configuration is evaluated, so nginx is
  # configured once for any of them. It reads its certificate from a fixed
  # directory (the "slot") that a unit of the host fills at boot, and the one
  # thing that depends on the domain, where port 80 redirects to, is a
  # fragment the same unit generates.
  runtimeMode = cfg.tls.enable && cfg.tls.mode == "runtime";
  runtimeSlot = cfg.tls.runtime.slotDirectory;

  # The nginx virtual host's name. Without a domain (internal-ca / custom on a
  # raw IP) it is nginx's catch-all `_`, made the default server so a request
  # addressed to the IP reaches it.
  hostName = if cfg.domain == "" then "_" else cfg.domain;

  # Where nginx reads the certificate and key of the non-ACME modes from. The
  # files are the hub account's (mode 0600, on a 0700 data volume), which the
  # unprivileged `nginx` user cannot open; systemd's LoadCredential= reads
  # them as root and hands the unit private copies under
  # /run/credentials/nginx.service/ (systemd.exec(5), "Credentials").
  externalCertificate =
    if cfg.tls.mode == "internal-ca" then
      {
        certificate = "${cfg.tls.internalCa.directory}/server-chain.crt";
        key = "${cfg.tls.internalCa.directory}/server.key";
      }
    else if cfg.tls.mode == "runtime" then
      {
        certificate = "${runtimeSlot}/fullchain.pem";
        key = "${runtimeSlot}/key.pem";
      }
    else
      {
        certificate = toString cfg.tls.custom.certificateFile;
        key = toString cfg.tls.custom.keyFile;
      };
  credentialsDir = "/run/credentials/nginx.service";

  # Generate upstream backend configuration
  # See: https://nginx.org/en/docs/http/ngx_http_upstream_module.html
  upstreamConfig =
    let
      # Format backend entries with health check parameters
      backendEntries = lib.concatMapStringsSep "\n    " (
        backend:
        "server ${backend.address}:${toString backend.port} max_fails=${toString cfg.healthCheck.unhealthyThreshold} fail_timeout=${cfg.healthCheck.timeout};"
      ) cfg.backends;
    in
    ''
      upstream agent_harbor_backend {
        ${if cfg.stickySession.enable then "ip_hash;" else ""}

        # Backend servers with health check parameters
        ${backendEntries}

        # Connection keepalive for better performance
        keepalive 32;
        keepalive_requests 100;
        keepalive_timeout 60s;
      }
    '';

  # Generate rate limiting zone configuration
  # See: https://nginx.org/en/docs/http/ngx_http_limit_req_module.html
  rateLimitConfig = lib.optionalString cfg.rateLimit.enable ''
    # Rate limiting zone: ${cfg.rateLimit.zoneName}
    # Limits requests per IP address to ${toString cfg.rateLimit.requestsPerSecond} req/s with burst of ${toString cfg.rateLimit.burst}
    limit_req_zone $binary_remote_addr zone=${cfg.rateLimit.zoneName}:${cfg.rateLimit.zoneSize} rate=${toString cfg.rateLimit.requestsPerSecond}r/s;

    # Connection limiting zone (prevents connection exhaustion attacks)
    limit_conn_zone $binary_remote_addr zone=addr:10m;
  '';

  # Generate security headers configuration
  # See: https://developer.mozilla.org/en-US/docs/Web/HTTP/Headers
  securityHeadersConfig = lib.optionalString cfg.securityHeaders.enable ''
    # Security headers for defense in depth
    add_header X-Frame-Options "${cfg.securityHeaders.xFrameOptions}" always;
    ${lib.optionalString cfg.securityHeaders.xContentTypeOptions "add_header X-Content-Type-Options \"nosniff\" always;"}
    ${lib.optionalString cfg.securityHeaders.xXssProtection "add_header X-XSS-Protection \"1; mode=block\" always;"}
    add_header X-Content-Security-Policy "default-src 'self'" always;
    add_header Referrer-Policy "strict-origin-when-cross-origin" always;

    ${lib.optionalString (cfg.tls.enable && cfg.securityHeaders.hsts) ''
      # HTTP Strict Transport Security (HSTS)
      # Tells browsers to only use HTTPS for this domain for ${toString cfg.securityHeaders.hstsMaxAge} seconds
      add_header Strict-Transport-Security "max-age=${toString cfg.securityHeaders.hstsMaxAge}; includeSubDomains; preload" always;
    ''}
  '';

  # Generate proxy configuration
  # See: https://nginx.org/en/docs/http/ngx_http_proxy_module.html
  proxyConfig = ''
    ${lib.optionalString (cfg.backendSourceAddress != null) ''
      # The address the backend sees this proxy connect from.
      proxy_bind ${cfg.backendSourceAddress};
    ''}
    # Proxy headers for backend
    proxy_set_header Host $host;
    proxy_set_header X-Real-IP $remote_addr;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    proxy_set_header X-Forwarded-Proto $scheme;
    proxy_set_header X-Forwarded-Host $host;
    proxy_set_header X-Forwarded-Port $server_port;

    # WebSocket and SSE support
    # These headers enable WebSocket protocol upgrade
    proxy_http_version 1.1;
    proxy_set_header Upgrade $http_upgrade;
    proxy_set_header Connection $connection_upgrade;

    # Timeouts for long-lived connections (SSE/WebSocket)
    proxy_connect_timeout 60s;
    proxy_send_timeout 3600s;
    proxy_read_timeout 3600s;

    # Buffering settings
    proxy_buffering off;  # Disable buffering for SSE
    proxy_cache off;
    proxy_request_buffering off;
  '';

  # Generate nginx configuration file
  # This is used for testing the configuration before applying
  nginxConfigFile = pkgs.writeText "nginx-agent-harbor.conf" ''
    # Agent Harbor Load Balancer Configuration
    # Generated by NixOS module

    ${rateLimitConfig}

    # Connection upgrade support for WebSocket
    map $http_upgrade $connection_upgrade {
      default upgrade;
      ''' close;
    }

    ${upstreamConfig}

    server {
      ${
        if cfg.tls.enable then
          ''
            listen 443 ssl http2;
            listen [::]:443 ssl http2;

            # TLS certificate configuration
            ssl_certificate ${config.security.acme.certs.${cfg.domain}.directory}/fullchain.pem;
            ssl_certificate_key ${config.security.acme.certs.${cfg.domain}.directory}/key.pem;
            ssl_trusted_certificate ${config.security.acme.certs.${cfg.domain}.directory}/chain.pem;

            # TLS protocol and cipher configuration
            ssl_protocols ${cfg.tls.minVersion} TLSv1.3;
            ssl_ciphers ${cfg.tls.ciphers};
            ssl_prefer_server_ciphers on;

            # TLS session optimization
            ssl_session_cache shared:SSL:10m;
            ssl_session_timeout 10m;
            ssl_session_tickets off;

            # OCSP stapling for improved TLS performance
            ssl_stapling on;
            ssl_stapling_verify on;
            resolver 8.8.8.8 8.8.4.4 valid=300s;
            resolver_timeout 5s;
          ''
        else
          ''
            listen 80;
            listen [::]:80;
          ''
      }

      server_name ${cfg.domain};

      ${securityHeadersConfig}

      # Request size limits (prevent large payload attacks)
      client_max_body_size ${cfg.clientMaxBodySize};
      client_body_buffer_size 128k;

      ${lib.optionalString cfg.rateLimit.enable ''
        # Apply rate limiting
        limit_req zone=${cfg.rateLimit.zoneName} burst=${toString cfg.rateLimit.burst} nodelay;
        limit_conn addr 10;
      ''}

      # Proxy liveness only (bypasses rate limiting): answers 200 whatever
      # the backends' state. Readiness is the REST server's /api/v1/readyz.
      location /healthz {
        access_log off;
        default_type text/plain;
        return 200 "healthy\n";
      }

      # Metrics endpoint (if monitoring is enabled)
      ${lib.optionalString cfg.monitoring.enable ''
        location /metrics {
          # Restrict access to metrics endpoint
          allow 127.0.0.1;
          deny all;

          stub_status on;
          access_log off;
        }
      ''}

      # Proxy all requests to backend
      location / {
        ${proxyConfig}

        # Backend upstream
        proxy_pass http://agent_harbor_backend;

        # Error handling
        proxy_intercept_errors on;
        error_page 502 503 504 /50x.html;
      }

      # Custom error pages (prevent information disclosure)
      location = /50x.html {
        internal;
        root ${pkgs.nginx}/html;
      }
    }

    ${lib.optionalString cfg.tls.enable ''
      # HTTP to HTTPS redirect
      server {
        listen 80;
        listen [::]:80;
        server_name ${cfg.domain};

        # Allow ACME challenges for certificate renewal
        location /.well-known/acme-challenge/ {
          root /var/lib/acme/acme-challenge;
        }

        # Redirect all other traffic to HTTPS
        location / {
          return 301 https://$host$request_uri;
        }
      }
    ''}
  '';

in
{
  options.services.agent-harbor.load-balancer = {
    enable = lib.mkEnableOption "Agent Harbor Load Balancer (nginx reverse proxy)";

    domain = lib.mkOption {
      type = lib.types.str;
      default = "";
      example = "api.example.com";
      description = ''
        Domain name for the load balancer.

        This is the public-facing domain that clients will connect to.
        Must be a valid DNS name that resolves to this server.

        Required for ACME/Let's Encrypt certificate provisioning
        (`tls.mode = "acme"`). In `internal-ca` and `custom` mode it may stay
        empty: the load balancer then answers for any name or IP address it is
        reached by, which is how a hub on a raw IP is served.
      '';
    };

    backends = lib.mkOption {
      type = lib.types.listOf (
        lib.types.submodule {
          options = {
            address = lib.mkOption {
              type = lib.types.str;
              example = "127.0.0.1";
              description = "Backend server IP address or hostname";
            };

            port = lib.mkOption {
              type = lib.types.port;
              example = 8080;
              description = "Backend server port";
            };
          };
        }
      );
      default = [ ];
      example = [
        {
          address = "127.0.0.1";
          port = 8080;
        }
        {
          address = "127.0.0.1";
          port = 8081;
        }
      ];
      description = ''
        List of backend Agent Harbor access point servers.

        Each backend should be a separate access point instance.
        The load balancer will distribute traffic across all healthy backends.

        Minimum: 1 backend (no load balancing, acts as reverse proxy)
        Recommended: 2+ backends for high availability and load distribution
      '';
    };

    backendSourceAddress = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      example = "127.65.72.1";
      description = ''
        The local address nginx connects to the backends from
        (https://nginx.org/en/docs/http/ngx_http_proxy_module.html#proxy_bind).
        A backend that believes `X-Forwarded-For` and `X-Forwarded-Proto` only
        from a proxy it knows by address can then tell this nginx from the
        other processes of the host. Every backend must be reachable from the
        address: a loopback address reaches only backends on this host, of the
        same address family.

        `null` leaves the choice to the kernel, which for a loopback backend is
        `127.0.0.1` or `::1`, the address every local process uses.
      '';
    };

    healthCheck = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = ''
          Enable passive health checks for backend servers.

          When enabled, nginx monitors backend responses and marks backends
          as unhealthy after consecutive failures. Unhealthy backends are
          temporarily removed from rotation.

          This uses nginx's built-in upstream health checking with
          max_fails and fail_timeout parameters.
        '';
      };

      interval = lib.mkOption {
        type = lib.types.str;
        default = "5s";
        description = ''
          Health check interval (not used with passive checks).

          Note: nginx's built-in health checks are passive (monitor actual requests).
          For active health checks, use nginx Plus or a separate health check service.
        '';
      };

      timeout = lib.mkOption {
        type = lib.types.str;
        default = "2s";
        example = "5s";
        description = ''
          Time after which a backend is rechecked after being marked unhealthy.

          After this timeout elapses, nginx will retry the unhealthy backend.
          Maps to nginx's fail_timeout parameter.

          Default: 2s (retry after 2 seconds)
        '';
      };

      unhealthyThreshold = lib.mkOption {
        type = lib.types.int;
        default = 3;
        description = ''
          Number of consecutive failures before marking backend unhealthy.

          Maps to nginx's max_fails parameter.
          A backend is marked down after this many failed requests within fail_timeout.

          Default: 3 failures
        '';
      };

      healthyThreshold = lib.mkOption {
        type = lib.types.int;
        default = 2;
        description = ''
          Number of successful checks before marking backend healthy again.

          Note: nginx's passive health checks don't support this parameter directly.
          Backends are automatically restored after fail_timeout elapses.

          This option is provided for API compatibility but is not used by nginx.
        '';
      };

      path = lib.mkOption {
        type = lib.types.str;
        default = "/health";
        example = "/healthz";
        description = ''
          Health check endpoint path on backend servers.

          Note: nginx's passive health checks don't actively probe this path.
          Instead, they monitor failures on actual client requests.

          This option is provided for documentation purposes.
          For active health checks, use nginx Plus or a separate monitoring service.
        '';
      };
    };

    stickySession = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = ''
          Enable sticky sessions for SSE/WebSocket connections.

          When enabled, uses nginx's ip_hash directive to ensure requests
          from the same client IP are routed to the same backend.

          This is critical for stateful connections like Server-Sent Events (SSE)
          and WebSocket, where the client needs to maintain connection to the
          same backend instance.

          Note: If you need cookie-based sticky sessions, you'll need to
          install nginx-sticky-module-ng (not included in standard nginx).
        '';
      };

      cookieName = lib.mkOption {
        type = lib.types.str;
        default = "ah_backend";
        description = ''
          Cookie name for sticky sessions (if using cookie-based method).

          Note: This requires nginx-sticky-module-ng which is not included
          in the standard nginx package. The default configuration uses
          ip_hash instead, which doesn't require a cookie.

          This option is provided for future extensibility.
        '';
      };

      ttl = lib.mkOption {
        type = lib.types.int;
        default = 3600;
        description = ''
          Cookie TTL in seconds for sticky sessions.

          Default: 3600 (1 hour)

          Note: This is only used with cookie-based sticky sessions,
          which requires nginx-sticky-module-ng.
        '';
      };
    };

    rateLimit = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = ''
          Enable rate limiting at proxy level.

          When enabled, limits requests per IP address to prevent abuse
          and ensure fair resource allocation.

          This is in addition to any rate limiting done by the backend
          access point instances.
        '';
      };

      requestsPerSecond = lib.mkOption {
        type = lib.types.int;
        default = 100;
        description = ''
          Maximum requests per second per IP address.

          Default: 100 req/s

          This is a proxy-level limit. Backend access points may have
          additional rate limiting configured.
        '';
      };

      burst = lib.mkOption {
        type = lib.types.int;
        default = 200;
        description = ''
          Maximum burst size for rate limiting.

          Allows clients to briefly exceed the rate limit by this amount.
          Excess requests are queued (if nodelay is not used) or rejected.

          Default: 200 requests
        '';
      };

      zoneName = lib.mkOption {
        type = lib.types.str;
        default = "agent_harbor_limit";
        description = ''
          Name of the rate limiting zone.

          This is an nginx internal identifier for the rate limit zone.
        '';
      };

      zoneSize = lib.mkOption {
        type = lib.types.str;
        default = "10m";
        description = ''
          Size of the rate limiting zone in memory.

          Determines how many unique IP addresses can be tracked.
          Approximately 16,000 IP addresses per megabyte.

          Default: 10m (tracks ~160,000 IP addresses)
        '';
      };
    };

    tls = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = ''
          Enable TLS/HTTPS. The certificate comes from `tls.mode`: ACME
          (Let's Encrypt) automation by default.

          When enabled in `acme` mode, the load balancer will:
          - Obtain and renew TLS certificates automatically via Let's Encrypt
          - Force HTTPS (redirect HTTP to HTTPS)
          - Use TLS 1.2+ with strong cipher suites
          - Enable HSTS headers

          When disabled, the load balancer will serve HTTP only (development use).
        '';
      };

      mode = lib.mkOption {
        type = lib.types.enum [
          "acme"
          "internal-ca"
          "custom"
          "runtime"
        ];
        default = "acme";
        example = "internal-ca";
        description = ''
          How the HTTPS endpoint obtains its certificate
          (specs/One-Click-Cloud-Launchers.md § Automatic TLS Provisioning):

          - `acme`: Let's Encrypt for `domain` (HTTP-01 on port 80, which also
            redirects everything else to HTTPS with 308). Needs `domain` and
            `acmeEmail`.
          - `internal-ca`: the certificate `ah server tls-internal` keeps under
            `internalCa.directory`, signed by the hub's own root CA, for a hub
            reached by IP address or tailnet name. The root's fingerprint is
            pinned in the bootstrap token.
          - `custom`: the operator's own certificate and key
            (`custom.certificateFile`, `custom.keyFile`).
          - `runtime`: the mode, the domain and the certificate are chosen at
            boot by the host, not by this configuration (the OSS Hub appliance
            image). nginx is the catch-all default server, reads the
            certificate and key as credentials from `runtime.slotDirectory`
            (`fullchain.pem`, `key.pem`), which the unit named by
            `runtime.provisionUnit` fills before nginx starts, and answers
            port 80 with whatever redirect that unit wrote to
            `runtime.slotDirectory/redirect.conf`.

          Only meaningful with `tls.enable = true`.
        '';
      };

      internalCa.directory = lib.mkOption {
        type = lib.types.str;
        default = "/var/lib/ah/identity/tls-internal";
        description = ''
          Directory `ah server tls-internal` maintains. nginx serves
          `server-chain.crt` (the server certificate followed by the root CA,
          so a client pinning the root by fingerprint finds it in the chain)
          with `server.key`.
        '';
      };

      internalCa.provisionUnit = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "ah-hub-tls-internal.service";
        description = ''
          The systemd unit that creates and renews the files in
          `internalCa.directory`. nginx starts after it and requires it, so it
          never runs without a certificate. `null` when something else
          provisions the directory.
        '';
      };

      internalCa.requiresMountsFor = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [ ];
        description = ''
          Mount points that must be mounted before nginx starts, when
          `internalCa.directory` lives on one (the appliance's data volume).
        '';
      };

      runtime.slotDirectory = lib.mkOption {
        type = lib.types.str;
        default = "/run/ah-hub/tls";
        description = ''
          The directory nginx reads its certificate from in `runtime` mode:
          `fullchain.pem` and `key.pem` (the certificate chain and its key,
          usually symbolic links to wherever the selected mode keeps them) and
          `redirect.conf`, a single `return 308 https://...;` statement that
          answers every port-80 request but the ones a mode serves itself. The
          provisioning unit writes all three; nginx reads the first two as
          systemd credentials (so as root, at each start) and includes the
          third.
        '';
      };

      runtime.provisionUnit = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "ah-hub-tls-slot.service";
        description = ''
          The systemd unit that fills `runtime.slotDirectory`. nginx starts
          after it and requires it, so nginx never runs without a certificate
          or its redirect fragment. Required in `runtime` mode.
        '';
      };

      runtime.acmeChallengeRoot = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "/run/ah-hub/acme-challenge";
        description = ''
          Webroot of the ACME HTTP-01 challenge in `runtime` mode. When set,
          the port-80 host answers `/.well-known/acme-challenge/<token>` from
          `<root>/.well-known/acme-challenge/<token>` (the layout lego's and
          certbot's webroot solvers write) and keeps the `308` redirect for
          every other path. The ACME client is the host's own unit (the
          `runtime` mode has no `security.acme` certificate); the directory
          must be readable by the `nginx` user. `null` serves no challenge,
          which is what a mode without ACME wants.
        '';
      };

      runtime.requiresMountsFor = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [ ];
        description = ''
          Mount points that must be mounted before nginx starts in `runtime`
          mode, when the slot links to files on one (the appliance's data
          volume).
        '';
      };

      custom.certificateFile = lib.mkOption {
        type = lib.types.nullOr lib.types.path;
        default = null;
        description = ''
          PEM certificate (with its intermediate certificates) for
          `tls.mode = "custom"`. Passed to nginx as a systemd credential, so it
          may be readable by root only. Give the path as a string
          (`"/run/secrets/hub.crt"`), not a path literal, to keep the file out
          of the Nix store.
        '';
      };

      custom.keyFile = lib.mkOption {
        type = lib.types.nullOr lib.types.path;
        default = null;
        description = ''
          PEM private key for `tls.mode = "custom"`. See `custom.certificateFile`.
        '';
      };

      acmeEmail = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "admin@example.com";
        description = ''
          Email address for ACME/Let's Encrypt notifications.

          Let's Encrypt will send certificate expiration notices to this email
          (though certificates are automatically renewed).

          Required when tls.enable is true and tls.mode is "acme".
        '';
      };

      minVersion = lib.mkOption {
        type = lib.types.enum [
          "TLSv1.2"
          "TLSv1.3"
        ];
        default = "TLSv1.2";
        description = ''
          Minimum TLS protocol version.

          Default: TLSv1.2 (also enables TLSv1.3)

          SSLv3, TLS 1.0, and TLS 1.1 are not supported due to security vulnerabilities.
          TLS 1.2 is the minimum acceptable version as of 2025.
        '';
      };

      ciphers = lib.mkOption {
        type = lib.types.str;
        default = "ECDHE-ECDSA-AES128-GCM-SHA256:ECDHE-RSA-AES128-GCM-SHA256:ECDHE-ECDSA-AES256-GCM-SHA384:ECDHE-RSA-AES256-GCM-SHA384:ECDHE-ECDSA-CHACHA20-POLY1305:ECDHE-RSA-CHACHA20-POLY1305:DHE-RSA-AES128-GCM-SHA256:DHE-RSA-AES256-GCM-SHA384";
        description = ''
          TLS cipher suite configuration.

          Default: Strong ciphers with forward secrecy (ECDHE/DHE) and
          AEAD modes (GCM, CHACHA20-POLY1305).

          This configuration:
          - Prioritizes ECDHE (faster than DHE)
          - Uses AEAD ciphers (GCM, ChaCha20-Poly1305)
          - Excludes weak ciphers (RC4, MD5, DES, 3DES)
          - Provides forward secrecy

          Compatible with modern browsers and tools (2020+).
        '';
      };
    };

    securityHeaders = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = ''
          Enable security headers in HTTP responses.

          When enabled, adds headers like X-Frame-Options, X-Content-Type-Options,
          HSTS, etc. to protect against common web vulnerabilities.
        '';
      };

      hsts = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = ''
          Enable HTTP Strict Transport Security (HSTS) header.

          Only applies when TLS is enabled.
          Tells browsers to only use HTTPS for this domain.
        '';
      };

      hstsMaxAge = lib.mkOption {
        type = lib.types.int;
        default = 31536000;
        description = ''
          HSTS max-age in seconds.

          Default: 31536000 (1 year)

          After the first HTTPS visit, browsers will enforce HTTPS for
          this duration even if the user types "http://" in the address bar.
        '';
      };

      xFrameOptions = lib.mkOption {
        type = lib.types.str;
        default = "DENY";
        example = "SAMEORIGIN";
        description = ''
          X-Frame-Options header value.

          Options:
          - DENY: Cannot be embedded in frames/iframes (most secure)
          - SAMEORIGIN: Can be embedded in same-origin frames
          - ALLOW-FROM uri: Can be embedded from specific URI (deprecated)

          Default: DENY (prevents clickjacking attacks)
        '';
      };

      xContentTypeOptions = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = ''
          Enable X-Content-Type-Options: nosniff header.

          Prevents browsers from MIME-sniffing responses, reducing risk
          of content-type confusion attacks.
        '';
      };

      xXssProtection = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = ''
          Enable X-XSS-Protection header.

          Enables browser XSS filtering. Note that Content-Security-Policy
          is more effective, but this provides defense-in-depth.
        '';
      };
    };

    monitoring = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = ''
          Enable Prometheus metrics via nginx-prometheus-exporter.

          Exposes nginx metrics on a separate port for Prometheus scraping.
          Includes request counts, response times, upstream health, etc.
        '';
      };

      port = lib.mkOption {
        type = lib.types.port;
        default = 9113;
        description = ''
          Port for nginx-prometheus-exporter metrics endpoint.

          Default: 9113 (standard nginx-prometheus-exporter port)
          Prometheus should scrape http://localhost:9113/metrics
        '';
      };

      listenAddress = lib.mkOption {
        type = lib.types.str;
        default = "127.0.0.1";
        description = ''
          Listen address for nginx-prometheus-exporter.

          Default: 127.0.0.1 (localhost only)
        '';
      };
    };

    clientMaxBodySize = lib.mkOption {
      type = lib.types.str;
      default = "10m";
      example = "100m";
      description = ''
        Maximum request body size (client_max_body_size).

        Prevents large payload attacks and limits resource usage.

        Default: 10m (10 megabytes)
      '';
    };

    user = lib.mkOption {
      type = lib.types.str;
      default = "nginx";
      description = ''
        System user to run nginx as.

        Default: nginx (created by NixOS nginx module)
      '';
    };

    group = lib.mkOption {
      type = lib.types.str;
      default = "nginx";
      description = ''
        System group for nginx user.

        Default: nginx (created by NixOS nginx module)
      '';
    };
  };

  config = lib.mkIf cfg.enable {
    # Assertions for configuration validation
    assertions = [
      {
        assertion = cfg.backends != [ ];
        message = ''
          Load balancer requires at least one backend server.

          Configure backends with:
            services.agent-harbor.load-balancer.backends = [
              { address = "127.0.0.1"; port = 8080; }
            ];
        '';
      }
      {
        assertion = !cfg.tls.enable || !acmeMode || cfg.tls.acmeEmail != null;
        message = ''
          TLS is enabled but tls.acmeEmail is not set.
          Provide an email address for ACME/Let's Encrypt notifications.

          Example:
            services.agent-harbor.load-balancer.tls.acmeEmail = "admin@example.com";
        '';
      }
      {
        assertion = !cfg.tls.enable || !acmeMode || cfg.domain != "";
        message = ''
          Domain name is required for load balancer configuration with
          tls.mode = "acme": Let's Encrypt issues certificates for names. For a
          hub reached by IP address use tls.mode = "internal-ca".

          Example:
            services.agent-harbor.load-balancer.domain = "api.example.com";
        '';
      }
      {
        assertion = cfg.tls.enable || cfg.domain != "";
        message = ''
          Domain name is required for the plain-HTTP load balancer
          (tls.enable = false); only the TLS modes serve an IP address.
        '';
      }
      {
        assertion =
          !cfg.tls.enable
          || cfg.tls.mode != "custom"
          || (cfg.tls.custom.certificateFile != null && cfg.tls.custom.keyFile != null);
        message = ''
          tls.mode = "custom" needs both tls.custom.certificateFile and
          tls.custom.keyFile.
        '';
      }
      {
        assertion =
          !cfg.tls.enable
          || cfg.tls.mode != "internal-ca"
          || (lib.hasPrefix "/" cfg.tls.internalCa.directory);
        message = ''
          tls.internalCa.directory must be an absolute path.
        '';
      }
      {
        assertion =
          !cfg.tls.enable
          || cfg.tls.mode != "runtime"
          || (cfg.tls.runtime.provisionUnit != null && lib.hasPrefix "/" cfg.tls.runtime.slotDirectory);
        message = ''
          tls.mode = "runtime" needs tls.runtime.provisionUnit (the unit that
          fills the slot nginx reads its certificate from) and an absolute
          tls.runtime.slotDirectory.
        '';
      }
      {
        assertion = cfg.rateLimit.requestsPerSecond > 0;
        message = ''
          Rate limit requests per second must be positive.
        '';
      }
      {
        assertion = cfg.healthCheck.unhealthyThreshold > 0;
        message = ''
          Health check unhealthy threshold must be positive.
        '';
      }
    ];

    # Configure ACME for TLS certificates
    security.acme = lib.mkIf (cfg.tls.enable && acmeMode) {
      acceptTerms = true;
      defaults.email = cfg.tls.acmeEmail;

      # Configure certificate for the domain
      certs.${cfg.domain} = {
        group = cfg.group;
        # Use DNS challenge if available, otherwise HTTP challenge
        # For production, HTTP challenge is usually sufficient
      };
    };

    # Configure nginx
    services.nginx = {
      enable = true;
      user = cfg.user;
      group = cfg.group;

      # Performance tuning
      # See: https://nginx.org/en/docs/ngx_core_module.html
      eventsConfig = ''
        worker_connections 4096;
        use epoll;
      '';

      # Append to http context
      appendHttpConfig = ''
        ${rateLimitConfig}

        # Connection upgrade support for WebSocket
        map $http_upgrade $connection_upgrade {
          default upgrade;
          ''' close;
        }

        ${upstreamConfig}
      '';

      # Virtual host configuration
      virtualHosts.${hostName} = {
        # ACME certificate (acme mode), or the files the other modes name.
        enableACME = cfg.tls.enable && acmeMode;
        forceSSL = cfg.tls.enable && !runtimeMode;
        # The runtime mode serves port 443 only here; port 80 is the host
        # below, whose redirect target depends on the domain, known at boot.
        onlySSL = runtimeMode;
        # Port 80 redirects everything but the ACME challenge with 308
        # (specs/One-Click-Cloud-Launchers.md, Mode 1): unlike 301, a POST
        # keeps its method and body across it.
        redirectCode = 308;
        # Without a name, this host answers for the IP address too.
        default = cfg.domain == "";
        sslCertificate = lib.mkIf (cfg.tls.enable && !acmeMode) "${credentialsDir}/tls.crt";
        sslCertificateKey = lib.mkIf (cfg.tls.enable && !acmeMode) "${credentialsDir}/tls.key";

        # Additional SSL and general settings
        extraConfig =
          lib.optionalString cfg.tls.enable ''
            ssl_protocols ${cfg.tls.minVersion} TLSv1.3;
            ssl_ciphers ${cfg.tls.ciphers};
            ssl_prefer_server_ciphers on;
            ssl_session_cache shared:SSL:10m;
            ssl_session_timeout 10m;
            ssl_session_tickets off;
          ''
          + lib.optionalString cfg.tls.enable (
            if acmeMode then
              ''
                ssl_stapling on;
                ssl_stapling_verify on;
                resolver 8.8.8.8 8.8.4.4 valid=300s;
                resolver_timeout 5s;
              ''
            else
              ''
                # A private CA's certificate names no OCSP responder, so there
                # is nothing to staple.
                ssl_stapling off;
                ssl_stapling_verify off;
              ''
          )
          + ''
            # Security headers
            ${securityHeadersConfig}

            # Request size limits
            client_max_body_size ${cfg.clientMaxBodySize};
            client_body_buffer_size 128k;

            ${lib.optionalString cfg.rateLimit.enable ''
              # Apply rate limiting
              limit_req zone=${cfg.rateLimit.zoneName} burst=${toString cfg.rateLimit.burst} nodelay;
              limit_conn addr 10;
            ''}
          '';

        locations = {
          # Health check endpoint (bypasses rate limiting)
          "/healthz" = {
            extraConfig = ''
              access_log off;
              default_type text/plain;
              return 200 "healthy\n";
            '';
          };

          # Metrics endpoint (if monitoring is enabled)
          "/nginx_status" = lib.mkIf cfg.monitoring.enable {
            extraConfig = ''
              # Restrict access to metrics endpoint
              allow 127.0.0.1;
              deny all;

              stub_status on;
              access_log off;
            '';
          };

          # Proxy all other requests to backend
          "/" = {
            proxyPass = "http://agent_harbor_backend";

            extraConfig = ''
              ${proxyConfig}

              # Error handling
              proxy_intercept_errors on;
              error_page 502 503 504 /50x.html;
            '';
          };

          # Custom error pages
          "= /50x.html" = {
            extraConfig = ''
              internal;
              root ${pkgs.nginx}/html;
            '';
          };
        };
      };

      # Recommended settings
      recommendedGzipSettings = true;
      recommendedOptimisation = true;
      # Proxy headers and WebSocket/SSE settings are generated explicitly in
      # proxyConfig above; enabling this would duplicate location directives.
      recommendedProxySettings = false;
      recommendedTlsSettings = true;
    };

    # Port 80 in the runtime mode (spec § Runtime Selection, section 3: `308`
    # to HTTPS in every mode that does not answer an ACME challenge). The target
    # is `https://<AH_PUBLIC_DOMAIN>` when a domain was given and the request's
    # own host otherwise; both are decided at boot, so the statement is the
    # `redirect.conf` the provisioning unit generates, included here. A 308
    # (unlike a 301) keeps a POST's method and body across the redirect. When
    # the host runs an ACME client (`runtime.acmeChallengeRoot`), the HTTP-01
    # challenge path is the one thing port 80 answers itself: `^~` makes this
    # prefix win over every regex location and `/`, and `try_files` answers
    # 404 for a token that is not there instead of redirecting a CA's
    # validation request to HTTPS (RFC 8555 section 8.3: the CA fetches
    # `http://<domain>/.well-known/acme-challenge/<token>`).
    services.nginx.virtualHosts."ah-load-balancer-http" = lib.mkIf runtimeMode {
      serverName = hostName;
      default = cfg.domain == "";
      locations = {
        "/".extraConfig = ''
          include ${runtimeSlot}/redirect.conf;
        '';
      }
      // lib.optionalAttrs (cfg.tls.runtime.acmeChallengeRoot != null) {
        "^~ /.well-known/acme-challenge/".extraConfig = ''
          root ${cfg.tls.runtime.acmeChallengeRoot};
          default_type text/plain;
          try_files $uri =404;
        '';
      };
    };

    # The non-ACME modes' certificate and key, read by systemd as root (see
    # `externalCertificate`), and nginx held back until the files exist.
    systemd.services.nginx = lib.mkIf (cfg.tls.enable && !acmeMode) (
      let
        # The unit that makes the files nginx reads, when something does.
        provisionUnit =
          if cfg.tls.mode == "internal-ca" then
            cfg.tls.internalCa.provisionUnit
          else if cfg.tls.mode == "runtime" then
            cfg.tls.runtime.provisionUnit
          else
            null;
      in
      {
        serviceConfig.LoadCredential = [
          "tls.crt:${externalCertificate.certificate}"
          "tls.key:${externalCertificate.key}"
        ];
        after = lib.optional (provisionUnit != null) provisionUnit;
        requires = lib.optional (provisionUnit != null) provisionUnit;
        unitConfig.RequiresMountsFor =
          lib.optionals (cfg.tls.mode == "internal-ca") cfg.tls.internalCa.requiresMountsFor
          ++ lib.optionals runtimeMode cfg.tls.runtime.requiresMountsFor;
      }
    );

    # nginx-prometheus-exporter service (if monitoring enabled)
    systemd.services.nginx-prometheus-exporter = lib.mkIf cfg.monitoring.enable {
      description = "Prometheus nginx exporter for Agent Harbor Load Balancer";
      after = [ "nginx.service" ];
      wants = [ "nginx.service" ];
      wantedBy = [ "multi-user.target" ];

      serviceConfig = {
        Type = "simple";
        User = "nobody";
        Group = "nogroup";
        ExecStart = ''
          ${pkgs.prometheus-nginx-exporter}/bin/nginx-prometheus-exporter \
            -nginx.scrape-uri=http://127.0.0.1/nginx_status \
            -web.listen-address=${cfg.monitoring.listenAddress}:${toString cfg.monitoring.port}
        '';
        Restart = "always";
        RestartSec = 5;

        # Security hardening
        NoNewPrivileges = true;
        PrivateTmp = true;
        ProtectSystem = "strict";
        ProtectHome = true;
        ProtectKernelTunables = true;
        ProtectKernelModules = true;
        ProtectControlGroups = true;
      };
    };

    # Open firewall ports
    networking.firewall.allowedTCPPorts = (
      if cfg.tls.enable then
        [
          80
          443
        ]
      else
        [ 80 ]
    );

    # Ensure required packages are available
    environment.systemPackages =
      with pkgs;
      [
        nginx
      ]
      ++ lib.optional cfg.monitoring.enable pkgs.prometheus-nginx-exporter;
  };
}
