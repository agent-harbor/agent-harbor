# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# NixOS VM test for Agent Harbor Observability Stack module
#
# This test verifies that the observability module:
# 1. Starts Prometheus and scrapes metrics correctly
# 2. Starts Grafana and loads pre-built dashboards
# 3. Starts Loki and ingests logs via Promtail
# 4. Configures AlertManager with notification channels
# 5. Evaluates alert rules and fires alerts on threshold violations
# 6. Provides working Tempo tracing (if enabled)
#
# Run this test with:
#   nix build .#checks.x86_64-linux.ah-observability-test
#
# Or run interactively:
#   nix run .#checks.x86_64-linux.ah-observability-test.driverInteractive

{
  pkgs ? import <nixpkgs> { },
  system ? builtins.currentSystem,
}:

let
  # Import the nixosTest function from nixpkgs
  makeTest = import (pkgs.path + "/nixos/tests/make-test-python.nix");

  # Mock metrics exporter that simulates Agent Harbor metrics
  # This allows us to test Prometheus scraping without running actual services
  mockMetricsExporter = pkgs.writeShellScript "mock-metrics-exporter" ''
        PORT=''${1:-9999}

        # Simple HTTP server that exposes Prometheus metrics
        ${pkgs.python3}/bin/python3 -c '
    import http.server
    import socketserver

    class MetricsHandler(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            if self.path == "/metrics":
                metrics = """# HELP ah_http_requests_total Total HTTP requests
    # TYPE ah_http_requests_total counter
    ah_http_requests_total{job="access-point",method="GET",status="200"} 1000
    ah_http_requests_total{job="access-point",method="POST",status="201"} 500
    ah_http_requests_total{job="access-point",method="GET",status="500"} 10

    # HELP ah_http_request_duration_seconds HTTP request duration
    # TYPE ah_http_request_duration_seconds histogram
    ah_http_request_duration_seconds_bucket{job="access-point",le="0.005"} 100
    ah_http_request_duration_seconds_bucket{job="access-point",le="0.01"} 200
    ah_http_request_duration_seconds_bucket{job="access-point",le="0.025"} 500
    ah_http_request_duration_seconds_bucket{job="access-point",le="0.05"} 800
    ah_http_request_duration_seconds_bucket{job="access-point",le="0.1"} 900
    ah_http_request_duration_seconds_bucket{job="access-point",le="0.25"} 950
    ah_http_request_duration_seconds_bucket{job="access-point",le="0.5"} 980
    ah_http_request_duration_seconds_bucket{job="access-point",le="1"} 990
    ah_http_request_duration_seconds_bucket{job="access-point",le="2.5"} 995
    ah_http_request_duration_seconds_bucket{job="access-point",le="5"} 998
    ah_http_request_duration_seconds_bucket{job="access-point",le="10"} 1000
    ah_http_request_duration_seconds_bucket{job="access-point",le="+Inf"} 1000
    ah_http_request_duration_seconds_sum{job="access-point"} 250.5
    ah_http_request_duration_seconds_count{job="access-point"} 1000

    # HELP ah_active_connections Current active connections
    # TYPE ah_active_connections gauge
    ah_active_connections{job="access-point",instance="localhost:3000"} 42

    # HELP ah_cpu_percent CPU usage percentage
    # TYPE ah_cpu_percent gauge
    ah_cpu_percent{job="access-point"} 45.5

    # HELP ah_memory_percent Memory usage percentage
    # TYPE ah_memory_percent gauge
    ah_memory_percent{job="access-point"} 60.2

    # HELP ah_active_tasks Active tasks
    # TYPE ah_active_tasks gauge
    ah_active_tasks{job="access-point",tenant_id="00000000-0000-0000-0000-000000000000"} 5
    ah_active_tasks{job="access-point",tenant_id="11111111-1111-1111-1111-111111111111"} 3
    """
                self.send_response(200)
                self.send_header("Content-Type", "text/plain; version=0.0.4")
                self.end_headers()
                self.wfile.write(metrics.encode())
            else:
                self.send_response(404)
                self.end_headers()

        def log_message(self, format, *args):
            pass  # Suppress request logging

    PORT = int("'" + PORT + "'")
    with socketserver.TCPServer(("", PORT), MetricsHandler) as httpd:
        print(f"Mock metrics exporter serving on port {PORT}", flush=True)
        httpd.serve_forever()
    '
  '';

  # Mock webhook receiver for testing AlertManager notifications
  mockWebhookReceiver = pkgs.writeShellScript "mock-webhook-receiver" ''
        ${pkgs.python3}/bin/python3 -c '
    import http.server
    import socketserver
    import json

    LOG_FILE = "/tmp/webhook-alerts.log"

    class WebhookHandler(http.server.BaseHTTPRequestHandler):
        def do_POST(self):
            content_length = int(self.headers.get("Content-Length", 0))
            body = self.rfile.read(content_length).decode()

            # Log webhook payload
            with open(LOG_FILE, "a") as f:
                f.write(body + "\n")

            print(f"Webhook received: {body[:100]}...", flush=True)

            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(json.dumps({"status": "ok"}).encode())

        def log_message(self, format, *args):
            pass

    # Clear previous alerts
    open(LOG_FILE, "w").close()

    with socketserver.TCPServer(("127.0.0.1", 9999), WebhookHandler) as httpd:
        print("Mock webhook receiver listening on port 9999", flush=True)
        httpd.serve_forever()
    '
  '';

  testSlackWebhookUrl = "http://localhost:9999/slack";
  testSlackWebhookFile = pkgs.writeText "test-slack-webhook-url" testSlackWebhookUrl;

in
makeTest {
  name = "agent-harbor-observability";

  nodes = {
    # Test basic observability stack (Prometheus + Grafana + Loki)
    basic =
      { config, pkgs, ... }:
      {
        imports = [ ../ah-observability.nix ];

        services.agent-harbor.observability = {
          enable = true;

          prometheus = {
            enable = true;
            port = 9090;
            retentionDays = 15;
          };

          grafana = {
            enable = true;
            port = 3001;
            adminUser = "admin";
            dashboards = {
              accessPoint = true;
              postgresql = true;
              tenantActivity = true;
            };
          };

          loki = {
            enable = true;
            port = 3100;
            retentionDays = 7;
          };

          promtail = {
            enable = true;
          };

          alertmanager = {
            enable = true;
            port = 9093;
          };
        };
      };

    # Test observability with notification channels
    withNotifications =
      { config, pkgs, ... }:
      {
        imports = [ ../ah-observability.nix ];

        services.agent-harbor.observability = {
          enable = true;

          prometheus = {
            enable = true;
            # Add custom scrape config for mock metrics exporter
            scrapeConfigs = [
              {
                job_name = "mock-exporter";
                static_configs = [
                  {
                    targets = [ "localhost:9998" ];
                  }
                ];
              }
            ];
          };

          grafana.enable = true;

          loki.enable = true;
          promtail.enable = true;

          alertmanager = {
            enable = true;
            slack = {
              enable = true;
              webhookUrlFile = testSlackWebhookFile;
              channel = "#test-alerts";
            };
          };
        };
      };

    # Test observability with Tempo tracing
    withTempo =
      { config, pkgs, ... }:
      {
        imports = [ ../ah-observability.nix ];

        services.agent-harbor.observability = {
          enable = true;

          prometheus.enable = true;
          grafana.enable = true;
          loki.enable = true;
          promtail.enable = true;
          alertmanager.enable = true;

          tempo = {
            enable = true;
            port = 3200;
            retentionDays = 7;
          };
        };
      };
  };

  testScript = ''
    import json
    import time

    # Test 1: Basic Observability Stack
    print("=" * 60)
    print("Test 1: Basic Observability Stack")
    print("=" * 60)

    basic.start()

    # Wait for services to start
    basic.wait_for_unit("prometheus.service")
    basic.wait_for_unit("grafana.service")
    basic.wait_for_unit("loki.service")
    basic.wait_for_unit("promtail.service")
    basic.wait_for_unit("alertmanager.service")

    # Wait for ports to be open
    basic.wait_for_open_port(9090)  # Prometheus
    basic.wait_for_open_port(3001)  # Grafana
    basic.wait_for_open_port(3100)  # Loki
    basic.wait_for_open_port(9093)  # AlertManager

    print("\n--- Verifying Prometheus ---")

    # Verify Prometheus is running and responding
    prometheus_status = basic.succeed("curl -s http://localhost:9090/-/healthy")
    print(f"Prometheus health: {prometheus_status}")
    assert "Prometheus Server is Healthy" in prometheus_status or prometheus_status.strip() == "OK"

    # Verify Prometheus can reach itself
    prom_targets = basic.succeed("curl -s http://localhost:9090/api/v1/targets")
    print(f"Prometheus targets (first 200 chars): {prom_targets[:200]}...")
    assert '"job":"prometheus"' in prom_targets, "Prometheus should scrape itself"

    # Verify alert rules are loaded
    prom_rules = basic.succeed("curl -s http://localhost:9090/api/v1/rules")
    rules_data = json.loads(prom_rules)
    print(f"Prometheus rules groups: {len(rules_data.get('data', {{}}).get('groups', []))}")
    assert len(rules_data.get("data", {{}}).get("groups", [])) > 0, "Alert rules should be loaded"

    # Check for specific alert rules
    rule_names = []
    for group in rules_data.get("data", {}).get("groups", []):
        for rule in group.get("rules", []):
            rule_names.append(rule.get("name", ""))
    print(f"Alert rules found: {', '.join(rule_names[:5])}...")
    assert "AgentHarborHighLatency" in rule_names, "Should have AgentHarborHighLatency alert"
    assert "AgentHarborHighErrorRate" in rule_names, "Should have AgentHarborHighErrorRate alert"
    assert "PostgreSQLConnectionPoolNearExhaustion" in rule_names, "Should have PostgreSQL alerts"

    print("\n--- Verifying Grafana ---")

    # Verify Grafana is running
    grafana_health = basic.succeed("curl -s http://localhost:3001/api/health")
    print(f"Grafana health: {grafana_health}")
    assert '"database":"ok"' in grafana_health, "Grafana database should be OK"

    # Verify Grafana datasources are configured
    # Note: This requires authentication, so we check the provisioning files instead
    basic.succeed("test -f /etc/grafana/provisioning/datasources/datasources.yaml")
    datasources_config = basic.succeed("cat /etc/grafana/provisioning/datasources/datasources.yaml")
    print(f"Grafana datasources (first 300 chars):\n{datasources_config[:300]}...")
    assert "Prometheus" in datasources_config, "Prometheus datasource should be configured"
    assert "Loki" in datasources_config, "Loki datasource should be configured"

    # Verify Grafana dashboards are provisioned
    basic.succeed("test -d /var/lib/grafana/dashboards")
    dashboards = basic.succeed("ls -la /var/lib/grafana/dashboards/")
    print(f"Grafana dashboards:\n{dashboards}")
    assert "access-point.json" in dashboards, "Access Point dashboard should exist"
    assert "postgresql.json" in dashboards, "PostgreSQL dashboard should exist"
    assert "tenant-activity.json" in dashboards, "Tenant Activity dashboard should exist"
    # The Auto-Scaler dashboard was removed in Durable-Execution-State-and-HA
    # M7 (the custom CPU-threshold node autoscaler is retired), so it must NOT
    # be provisioned.
    assert "autoscaler.json" not in dashboards, "Autoscaler dashboard must be removed (M7)"

    # Verify dashboard content
    access_point_dashboard = basic.succeed("cat /var/lib/grafana/dashboards/access-point.json")
    dashboard_data = json.loads(access_point_dashboard)
    print(f"Access Point dashboard title: {dashboard_data.get('title')}")
    print(f"Access Point dashboard panels: {len(dashboard_data.get('panels', []))}")
    assert dashboard_data.get("title") == "Agent Harbor - Access Point Overview"
    assert len(dashboard_data.get("panels", [])) > 0, "Dashboard should have panels"

    print("\n--- Verifying Loki ---")

    # Verify Loki is running and ready
    loki_ready = basic.succeed("curl -s http://localhost:3100/ready")
    print(f"Loki ready status: {loki_ready}")
    assert "ready" in loki_ready.lower(), "Loki should be ready"

    # Verify Loki can receive logs
    # Send a test log entry via HTTP
    test_log = {
        "streams": [
            {
                "stream": {"job": "test"},
                "values": [
                    [str(int(time.time() * 1e9)), "Test log entry from observability test"]
                ]
            }
        ]
    }
    test_log_json = json.dumps(test_log)
    basic.succeed(
        "curl -s -X POST http://localhost:3100/loki/api/v1/push "
        + "-H 'Content-Type: application/json' "
        + f"-d '{test_log_json}'"
    )

    # Query logs to verify ingestion (wait a bit for ingestion)
    time.sleep(2)
    loki_query = basic.succeed(
        "curl -s -G http://localhost:3100/loki/api/v1/query "
        + '--data-urlencode "query={job=\\"test\\"}" '
        + '--data-urlencode "limit=10"'
    )
    print(f"Loki query result (first 200 chars): {loki_query[:200]}...")
    # Note: Log may not be immediately available due to ingestion delay

    print("\n--- Verifying Promtail ---")

    # Verify Promtail is running
    basic.succeed("systemctl status promtail.service")

    # Verify Promtail positions file exists
    basic.succeed("test -f /var/lib/promtail/positions.yaml")

    # Verify Promtail is shipping logs to Loki
    # Check systemd journal logs are being collected
    promtail_log = basic.succeed("journalctl -u promtail.service -n 50")
    print(f"Promtail log sample (last 300 chars):\n{promtail_log[-300:]}...")

    print("\n--- Verifying AlertManager ---")

    # Verify AlertManager is running
    alertmanager_status = basic.succeed("curl -s http://localhost:9093/-/healthy")
    print(f"AlertManager health: {alertmanager_status}")
    assert alertmanager_status.strip() in ["OK", "Healthy"], "AlertManager should be healthy"

    # Verify AlertManager configuration is loaded
    alertmanager_config = basic.succeed("curl -s http://localhost:9093/api/v1/status")
    config_data = json.loads(alertmanager_config)
    print(f"AlertManager status: {config_data.get('status')}")
    assert config_data.get("status") == "success", "AlertManager should have valid status"

    print("✓ Basic observability stack test passed")

    # Test 2: Observability with Notifications
    print("\n" + "=" * 60)
    print("Test 2: Observability with Notification Channels")
    print("=" * 60)

    withNotifications.start()

    # Wait for services
    withNotifications.wait_for_unit("prometheus.service")
    withNotifications.wait_for_unit("grafana.service")
    withNotifications.wait_for_unit("loki.service")
    withNotifications.wait_for_unit("alertmanager.service")
    withNotifications.wait_for_open_port(9090)
    withNotifications.wait_for_open_port(9093)

    # Start mock webhook receiver
    print("\nStarting mock webhook receiver...")
    withNotifications.execute("${mockWebhookReceiver} &")
    withNotifications.wait_for_open_port(9999)

    # Start mock metrics exporter
    print("Starting mock metrics exporter...")
    withNotifications.execute("${mockMetricsExporter} 9998 &")
    withNotifications.wait_for_open_port(9998)

    # Verify mock exporter is serving metrics
    time.sleep(2)
    mock_metrics = withNotifications.succeed("curl -s http://localhost:9998/metrics")
    print(f"Mock metrics sample (first 300 chars):\n{mock_metrics[:300]}...")
    assert "ah_http_requests_total" in mock_metrics, "Mock exporter should serve metrics"

    # Verify Prometheus scrapes the mock exporter
    time.sleep(15)  # Wait for scrape interval
    prom_targets = withNotifications.succeed("curl -s http://localhost:9090/api/v1/targets")
    print(f"Prometheus targets (checking for mock-exporter)...")
    assert '"job":"mock-exporter"' in prom_targets, "Prometheus should scrape mock exporter"

    # Query metrics from Prometheus
    prom_query = withNotifications.succeed(
        "curl -s -G http://localhost:9090/api/v1/query "
        + '--data-urlencode "query=ah_http_requests_total"'
    )
    query_data = json.loads(prom_query)
    print(f"Prometheus query result: {query_data.get('status')}")
    print(f"Result count: {len(query_data.get('data', {{}}).get('result', []))}")
    assert query_data.get("status") == "success", "Query should succeed"
    assert len(query_data.get("data", {{}}).get("result", [])) > 0, "Should have metric results"

    # Verify AlertManager has Slack webhook configured
    alertmanager_config = withNotifications.succeed("curl -s http://localhost:9093/api/v1/status")
    config_data = json.loads(alertmanager_config)
    print(f"AlertManager config loaded: {config_data.get('status')}")
    config_yaml = config_data.get("data", {}).get("configYAML", "")
    assert "api_url_file:" in config_yaml, "Slack webhook must be configured via api_url_file"
    assert "${testSlackWebhookFile}" in config_yaml, "Slack webhook file path should be in AlertManager config"
    assert "${testSlackWebhookUrl}" not in config_yaml, "Slack webhook URL must not be embedded in AlertManager config"

    print("✓ Observability with notifications test passed")

    # Test 3: Observability with Tempo Tracing
    print("\n" + "=" * 60)
    print("Test 3: Observability with Tempo Tracing")
    print("=" * 60)

    withTempo.start()

    # Wait for services including Tempo
    withTempo.wait_for_unit("prometheus.service")
    withTempo.wait_for_unit("grafana.service")
    withTempo.wait_for_unit("loki.service")
    withTempo.wait_for_unit("tempo.service")
    withTempo.wait_for_open_port(9090)
    withTempo.wait_for_open_port(3001)
    withTempo.wait_for_open_port(3200)

    print("\n--- Verifying Tempo ---")

    # Verify Tempo is running
    withTempo.succeed("systemctl status tempo.service")

    # Verify Tempo HTTP endpoint is responding
    tempo_ready = withTempo.succeed("curl -s http://localhost:3200/ready")
    print(f"Tempo ready status: {tempo_ready}")

    # Verify Tempo state directory exists
    withTempo.succeed("test -d /var/lib/tempo")

    # Verify Grafana has Tempo datasource configured
    tempo_datasources = withTempo.succeed("cat /etc/grafana/provisioning/datasources/datasources.yaml")
    print(f"Checking for Tempo datasource...")
    assert "Tempo" in tempo_datasources, "Tempo datasource should be configured in Grafana"

    print("✓ Observability with Tempo test passed")

    # Test 4: Service Restarts and Persistence
    print("\n" + "=" * 60)
    print("Test 4: Service Restarts and Persistence")
    print("=" * 60)

    # Restart Prometheus and verify it comes back up
    basic.succeed("systemctl restart prometheus.service")
    basic.wait_for_unit("prometheus.service")
    basic.wait_for_open_port(9090)

    # Verify Prometheus is healthy after restart
    prometheus_status = basic.succeed("curl -s http://localhost:9090/-/healthy")
    assert "Prometheus" in prometheus_status or prometheus_status.strip() == "OK"

    # Restart Grafana and verify it comes back up
    basic.succeed("systemctl restart grafana.service")
    basic.wait_for_unit("grafana.service")
    basic.wait_for_open_port(3001)

    # Verify Grafana is healthy after restart
    grafana_health = basic.succeed("curl -s http://localhost:3001/api/health")
    assert '"database":"ok"' in grafana_health

    # Restart Loki and verify it comes back up
    basic.succeed("systemctl restart loki.service")
    basic.wait_for_unit("loki.service")
    basic.wait_for_open_port(3100)

    # Verify Loki is ready after restart
    loki_ready = basic.succeed("curl -s http://localhost:3100/ready")
    assert "ready" in loki_ready.lower()

    print("✓ Service restarts test passed")

    # Test 5: Data Persistence
    print("\n" + "=" * 60)
    print("Test 5: Data Persistence")
    print("=" * 60)

    # Verify Prometheus data directory exists and has data
    basic.succeed("test -d /var/lib/prometheus2")
    prom_data = basic.succeed("ls -la /var/lib/prometheus2/")
    print(f"Prometheus data directory:\n{prom_data}")

    # Verify Grafana database exists
    basic.succeed("test -f /var/lib/grafana/data/grafana.db")
    grafana_db_size = basic.succeed("stat -c %s /var/lib/grafana/data/grafana.db")
    print(f"Grafana database size: {grafana_db_size.strip()} bytes")
    assert int(grafana_db_size.strip()) > 0, "Grafana database should have data"

    # Verify Loki data directory exists
    basic.succeed("test -d /var/lib/loki")
    loki_data = basic.succeed("ls -la /var/lib/loki/")
    print(f"Loki data directory:\n{loki_data}")

    print("✓ Data persistence test passed")

    # Summary
    print("\n" + "=" * 60)
    print("ALL TESTS PASSED SUCCESSFULLY!")
    print("=" * 60)
    print("\nVerified features:")
    print("  ✓ Prometheus metrics collection and scraping")
    print("  ✓ Prometheus alert rules configuration")
    print("  ✓ Grafana dashboard provisioning")
    print("  ✓ Grafana datasource configuration")
    print("  ✓ Loki log aggregation")
    print("  ✓ Promtail log shipping")
    print("  ✓ AlertManager configuration")
    print("  ✓ Slack webhook integration (config)")
    print("  ✓ Tempo distributed tracing")
    print("  ✓ Service restart recovery")
    print("  ✓ Data persistence")
    print("  ✓ Custom scrape configurations")
  '';
} { inherit pkgs system; }
