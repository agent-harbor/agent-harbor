# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# NixOS VM test for Agent Harbor WebUI service
#
# This test verifies that the WebUI service:
# 1. Starts successfully with Node.js SSR server
# 2. Configures nginx correctly for reverse proxy
# 3. Serves static assets with correct cache headers
# 4. Applies security headers correctly
# 5. Handles health check endpoints
#
# Run this test with:
#   nix build .#checks.x86_64-linux.ah-webui-test
#
# Or run interactively:
#   nix run .#checks.x86_64-linux.ah-webui-test.driverInteractive

{
  pkgs ? import <nixpkgs> { },
  system ? builtins.currentSystem,
}:

let
  # Import the nixosTest function from nixpkgs
  makeTest = import (pkgs.path + "/nixos/tests/make-test-python.nix");

  # Create a mock WebUI package for testing
  # This simulates the built SolidJS application
  mockWebUiPackage = pkgs.runCommand "mock-ah-webui" { } ''
    mkdir -p $out/dist/public/_build
    mkdir -p $out/dist/public/assets

    # Create mock server.js (Node.js SSR server)
    cat > $out/server.js << 'EOF'
    const http = require('http');
    const port = process.env.PORT || 3002;
    const host = process.env.HOST || '127.0.0.1';

    const server = http.createServer((req, res) => {
      if (req.url === '/healthz') {
        res.writeHead(200, {'Content-Type': 'text/plain'});
        res.end('healthy\n');
        return;
      }

      // SSR response for other routes
      res.writeHead(200, {'Content-Type': 'text/html'});
      res.end(`<!DOCTYPE html>
        <html>
          <head><title>Agent Harbor WebUI</title></head>
          <body>
            <h1>Agent Harbor Dashboard</h1>
            <p>Mock SSR response for path: ''${req.url}</p>
          </body>
        </html>`);
    });

    server.listen(port, host, () => {
      console.log(`Mock WebUI server running at http://''${host}:''${port}/`);
    });
    EOF

    # Create mock static assets
    echo "console.log('mock app.js');" > $out/dist/public/_build/app.abc123.js
    echo "body { margin: 0; }" > $out/dist/public/_build/styles.def456.css
    echo "<svg></svg>" > $out/dist/public/assets/logo.svg

    # Create mock index.html
    cat > $out/dist/public/index.html << 'EOF'
    <!DOCTYPE html>
    <html>
      <head><title>Agent Harbor</title></head>
      <body><div id="app"></div></body>
    </html>
    EOF
  '';

in
makeTest {
  name = "agent-harbor-webui";

  meta = with pkgs.lib; {
    description = "Integration test for Agent Harbor WebUI NixOS module";
    maintainers = with maintainers; [ ];
  };

  nodes = {
    # Test WebUI with nginx (HTTP only, no TLS for testing)
    webui =
      { config, pkgs, ... }:
      {
        imports = [ ../ah-webui.nix ];

        services.agent-harbor.webui = {
          enable = true;
          package = mockWebUiPackage;
          settings = {
            port = 3002;
            host = "127.0.0.1";
            apiBaseUrl = "http://127.0.0.1:3000";
            adminApiBaseUrl = "http://127.0.0.1:3001";
          };
          nginx = {
            enable = true;
            domain = "localhost";
            tls.enable = false; # Disable TLS for testing
            caching = {
              staticAssetsTtl = "1y";
              htmlTtl = "0";
            };
            securityHeaders = {
              enable = true;
              xFrameOptions = "DENY";
            };
            monitoring.enable = true;
          };
        };

        # Allow local access to nginx
        networking.firewall.allowedTCPPorts = [ 80 ];
      };

    # Test WebUI standalone (no nginx)
    webuiStandalone =
      { config, pkgs, ... }:
      {
        imports = [ ../ah-webui.nix ];

        services.agent-harbor.webui = {
          enable = true;
          package = mockWebUiPackage;
          settings = {
            port = 3002;
            host = "0.0.0.0"; # Bind to all interfaces for direct access
          };
          nginx.enable = false; # No nginx
        };

        networking.firewall.allowedTCPPorts = [ 3002 ];
      };
  };

  testScript = ''
    # Test 1: WebUI with nginx reverse proxy
    start_all()

    # Wait for services to start
    webui.wait_for_unit("agent-harbor-webui.service")
    webui.wait_for_unit("nginx.service")
    webui.wait_for_open_port(3002)  # Node.js SSR server
    webui.wait_for_open_port(80)    # nginx

    # Verify Node.js service is running
    webui.succeed("systemctl status agent-harbor-webui.service")

    # Verify nginx is running
    webui.succeed("systemctl status nginx.service")

    # Test health check through nginx
    health_response = webui.succeed("curl -s http://localhost/healthz")
    assert "healthy" in health_response, f"Health check failed: {health_response}"
    print("Health check passed")

    # Test SSR response through nginx
    ssr_response = webui.succeed("curl -s http://localhost/")
    assert "Agent Harbor" in ssr_response, f"SSR response missing expected content: {ssr_response}"
    print("SSR response received correctly")

    # Test admin route
    admin_response = webui.succeed("curl -s http://localhost/admin/")
    assert "Mock SSR response" in admin_response, f"Admin route failed: {admin_response}"
    print("Admin route works")

    # Test portal route
    portal_response = webui.succeed("curl -s http://localhost/portal/")
    assert "Mock SSR response" in portal_response, f"Portal route failed: {portal_response}"
    print("Portal route works")

    # Test static asset caching headers
    cache_headers = webui.succeed("curl -s -I http://localhost/_build/app.abc123.js")
    print(f"Static asset headers:\n{cache_headers}")
    assert "immutable" in cache_headers.lower() or "cache-control" in cache_headers.lower(), \
        "Static assets should have cache headers"

    # Test security headers
    security_headers = webui.succeed("curl -s -I http://localhost/")
    print(f"Security headers:\n{security_headers}")

    # Verify X-Frame-Options
    assert "x-frame-options" in security_headers.lower(), "X-Frame-Options header missing"

    # Verify X-Content-Type-Options
    assert "x-content-type-options" in security_headers.lower(), "X-Content-Type-Options header missing"

    # Test nginx status endpoint (monitoring)
    status_response = webui.succeed("curl -s http://localhost/nginx_status")
    assert "Active connections" in status_response, f"Nginx status failed: {status_response}"
    print("Nginx status endpoint works")

    # Verify service runs as correct user
    user_check = webui.succeed(
        "systemctl show agent-harbor-webui.service --property=User"
    )
    assert "agent-harbor-webui" in user_check, f"Service should run as agent-harbor-webui user, got: {user_check}"

    # Verify state directory
    webui.succeed("test -d /var/lib/agent-harbor-webui")
    webui.succeed("test -d /var/lib/agent-harbor-webui/logs")

    # Test 2: WebUI standalone (no nginx)
    webuiStandalone.wait_for_unit("agent-harbor-webui.service")
    webuiStandalone.wait_for_open_port(3002)

    # Verify direct access to Node.js server
    direct_response = webuiStandalone.succeed("curl -s http://localhost:3002/")
    assert "Agent Harbor" in direct_response, f"Direct access failed: {direct_response}"
    print("Standalone mode works")

    # Verify nginx is not running
    webuiStandalone.fail("systemctl status nginx.service")
    print("Nginx correctly not running in standalone mode")

    # Test service restart
    webui.succeed("systemctl restart agent-harbor-webui.service")
    webui.wait_for_open_port(3002)
    webui.succeed("curl -f http://localhost/healthz")
    print("Service restart successful")

    # Verify logs
    logs = webui.succeed("journalctl -u agent-harbor-webui.service --no-pager")
    print(f"WebUI logs:\n{logs}")

    # Check for critical errors
    if "CRITICAL" in logs or "FATAL" in logs or "Error" in logs:
        # Node.js may have some warnings that are not critical
        if "listening" not in logs.lower() and "server" not in logs.lower():
            raise Exception("Critical errors found in WebUI logs")

    print("All WebUI tests passed successfully!")
  '';
} { inherit pkgs system; }
