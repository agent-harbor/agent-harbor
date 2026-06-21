# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# NixOS module for Agent Harbor Observability Stack
#
# This module provides comprehensive monitoring, logging, and alerting
# infrastructure for Agent Harbor deployments.
#
# Features:
# - Prometheus for metrics collection and alerting
# - Grafana with pre-built Agent Harbor dashboards
# - Loki for centralized log aggregation
# - Promtail for log shipping to Loki
# - AlertManager with PagerDuty/Slack integration
# - Tempo for distributed tracing (optional)
# - Pre-configured alert rules with runbooks
# - Automated dashboard provisioning
#
# Architecture:
# - Prometheus scrapes metrics from all Agent Harbor services
# - Grafana provides visualization and dashboards
# - Loki aggregates logs from all services via Promtail
# - AlertManager handles alert routing and notifications
# - Tempo collects distributed traces (optional)
#
# Metrics Collected:
# - Access Point: HTTP request rate, latency, error rate, active connections
# - PostgreSQL: Connection pool usage, query performance, replication lag
# - PgBouncer: Pool statistics, client connections
# - Nginx: Request rate, response times, error rates
# - System: CPU, memory, disk usage
#
# Grafana Dashboards:
# 1. Access Point Overview: Request metrics, latency histograms, error rates
# 2. PostgreSQL Performance: Connections, query times, replication lag
# 3. Tenant Activity: Per-tenant request breakdown and resource usage
# 4. Auto-Scaler Status: Instance count, scaling events, resource utilization
# 5. System Overview: CPU, memory, disk, network metrics
#
# Alert Rules:
# - High request latency (p95 > 1s for 5 minutes)
# - High error rate (> 1% for 5 minutes)
# - Database connection pool exhaustion (> 90% for 5 minutes)
# - High CPU/memory usage (> 90% for 10 minutes)
# - Autoscaler at max capacity (for 5 minutes)
# - Replication lag > 10s (for 2 minutes)
# - Service down (for 1 minute)
#
# See specs/Public/Multi-Tenant-Access-Point.status.org M12 for design details.

{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.services.agent-harbor.observability;
  grafanaGeneratedSecretKeyFile = "/var/lib/grafana/agent-harbor-secret-key";
  grafanaSecretKeyFile =
    if cfg.grafana.secretKeyFile != null then
      cfg.grafana.secretKeyFile
    else
      grafanaGeneratedSecretKeyFile;

  # Grafana dashboard JSON files
  # Dashboard: Access Point Overview
  # Metrics: HTTP request rate, latency percentiles, error rates
  accessPointDashboard = pkgs.writeText "access-point-dashboard.json" (
    builtins.toJSON {
      title = "Agent Harbor - Access Point Overview";
      uid = "ah-access-point";
      timezone = "browser";
      schemaVersion = 38;
      version = 1;
      refresh = "30s";

      panels = [
        {
          id = 1;
          title = "Request Rate";
          type = "graph";
          gridPos = {
            x = 0;
            y = 0;
            w = 12;
            h = 8;
          };
          targets = [
            {
              expr = "rate(ah_http_requests_total{job=\"access-point\"}[5m])";
              legendFormat = "{{method}} {{status}}";
            }
          ];
          yaxes = [
            {
              format = "reqps";
              label = "Requests/sec";
            }
            { format = "short"; }
          ];
        }
        {
          id = 2;
          title = "Request Latency (p50, p95, p99)";
          type = "graph";
          gridPos = {
            x = 12;
            y = 0;
            w = 12;
            h = 8;
          };
          targets = [
            {
              expr = "histogram_quantile(0.50, rate(ah_http_request_duration_seconds_bucket{job=\"access-point\"}[5m]))";
              legendFormat = "p50";
            }
            {
              expr = "histogram_quantile(0.95, rate(ah_http_request_duration_seconds_bucket{job=\"access-point\"}[5m]))";
              legendFormat = "p95";
            }
            {
              expr = "histogram_quantile(0.99, rate(ah_http_request_duration_seconds_bucket{job=\"access-point\"}[5m]))";
              legendFormat = "p99";
            }
          ];
          yaxes = [
            {
              format = "s";
              label = "Duration";
            }
            { format = "short"; }
          ];
        }
        {
          id = 3;
          title = "Error Rate";
          type = "graph";
          gridPos = {
            x = 0;
            y = 8;
            w = 12;
            h = 8;
          };
          targets = [
            {
              expr = "rate(ah_http_requests_total{job=\"access-point\",status=~\"5..\"}[5m]) / rate(ah_http_requests_total{job=\"access-point\"}[5m])";
              legendFormat = "Error Rate";
            }
          ];
          yaxes = [
            {
              format = "percentunit";
              label = "Error %";
            }
            { format = "short"; }
          ];
        }
        {
          id = 4;
          title = "Active Connections";
          type = "graph";
          gridPos = {
            x = 12;
            y = 8;
            w = 12;
            h = 8;
          };
          targets = [
            {
              expr = "ah_active_connections{job=\"access-point\"}";
              legendFormat = "{{instance}}";
            }
          ];
          yaxes = [
            {
              format = "short";
              label = "Connections";
            }
            { format = "short"; }
          ];
        }
      ];
    }
  );

  # Dashboard: PostgreSQL Performance
  postgresqlDashboard = pkgs.writeText "postgresql-dashboard.json" (
    builtins.toJSON {
      title = "Agent Harbor - PostgreSQL Performance";
      uid = "ah-postgresql";
      timezone = "browser";
      schemaVersion = 38;
      version = 1;
      refresh = "30s";

      panels = [
        {
          id = 1;
          title = "Active Connections";
          type = "graph";
          gridPos = {
            x = 0;
            y = 0;
            w = 8;
            h = 8;
          };
          targets = [
            {
              expr = "pg_stat_activity_count{job=\"postgresql\"}";
              legendFormat = "{{state}}";
            }
          ];
        }
        {
          id = 2;
          title = "Connection Pool Usage";
          type = "graph";
          gridPos = {
            x = 8;
            y = 0;
            w = 8;
            h = 8;
          };
          targets = [
            {
              expr = "pg_stat_database_numbackends{job=\"postgresql\"}";
              legendFormat = "{{datname}}";
            }
            {
              expr = "pg_settings_max_connections{job=\"postgresql\"}";
              legendFormat = "Max Connections";
            }
          ];
        }
        {
          id = 3;
          title = "Query Duration (p95)";
          type = "graph";
          gridPos = {
            x = 16;
            y = 0;
            w = 8;
            h = 8;
          };
          targets = [
            {
              expr = "pg_stat_statements_mean_exec_time_seconds{job=\"postgresql\"}";
              legendFormat = "{{query}}";
            }
          ];
          yaxes = [
            {
              format = "s";
              label = "Duration";
            }
            { format = "short"; }
          ];
        }
        {
          id = 4;
          title = "Replication Lag";
          type = "graph";
          gridPos = {
            x = 0;
            y = 8;
            w = 12;
            h = 8;
          };
          targets = [
            {
              expr = "pg_replication_lag{job=\"postgresql\"}";
              legendFormat = "{{application_name}}";
            }
          ];
          yaxes = [
            {
              format = "s";
              label = "Lag";
            }
            { format = "short"; }
          ];
        }
        {
          id = 5;
          title = "Database Size";
          type = "graph";
          gridPos = {
            x = 12;
            y = 8;
            w = 12;
            h = 8;
          };
          targets = [
            {
              expr = "pg_database_size_bytes{job=\"postgresql\"}";
              legendFormat = "{{datname}}";
            }
          ];
          yaxes = [
            {
              format = "bytes";
              label = "Size";
            }
            { format = "short"; }
          ];
        }
      ];
    }
  );

  # Dashboard: Tenant Activity
  tenantActivityDashboard = pkgs.writeText "tenant-activity-dashboard.json" (
    builtins.toJSON {
      title = "Agent Harbor - Tenant Activity";
      uid = "ah-tenant-activity";
      timezone = "browser";
      schemaVersion = 38;
      version = 1;
      refresh = "1m";

      panels = [
        {
          id = 1;
          title = "Requests per Tenant";
          type = "graph";
          gridPos = {
            x = 0;
            y = 0;
            w = 12;
            h = 8;
          };
          targets = [
            {
              expr = "rate(ah_http_requests_total{job=\"access-point\"}[5m])";
              legendFormat = "{{tenant_id}}";
            }
          ];
        }
        {
          id = 2;
          title = "Active Tasks per Tenant";
          type = "graph";
          gridPos = {
            x = 12;
            y = 0;
            w = 12;
            h = 8;
          };
          targets = [
            {
              expr = "ah_active_tasks{job=\"access-point\"}";
              legendFormat = "{{tenant_id}}";
            }
          ];
        }
        {
          id = 3;
          title = "Tenant Latency (p95)";
          type = "graph";
          gridPos = {
            x = 0;
            y = 8;
            w = 12;
            h = 8;
          };
          targets = [
            {
              expr = "histogram_quantile(0.95, rate(ah_http_request_duration_seconds_bucket{job=\"access-point\"}[5m]))";
              legendFormat = "{{tenant_id}}";
            }
          ];
          yaxes = [
            {
              format = "s";
              label = "Duration";
            }
            { format = "short"; }
          ];
        }
        {
          id = 4;
          title = "Rate Limited Requests";
          type = "graph";
          gridPos = {
            x = 12;
            y = 8;
            w = 12;
            h = 8;
          };
          targets = [
            {
              expr = "rate(ah_rate_limited_requests_total{job=\"access-point\"}[5m])";
              legendFormat = "{{tenant_id}}";
            }
          ];
        }
      ];
    }
  );

  # Dashboard: Auto-Scaler Status
  autoscalerDashboard = pkgs.writeText "autoscaler-dashboard.json" (
    builtins.toJSON {
      title = "Agent Harbor - Auto-Scaler Status";
      uid = "ah-autoscaler";
      timezone = "browser";
      schemaVersion = 38;
      version = 1;
      refresh = "30s";

      panels = [
        {
          id = 1;
          title = "Instance Count";
          type = "graph";
          gridPos = {
            x = 0;
            y = 0;
            w = 12;
            h = 8;
          };
          targets = [
            {
              expr = "count(up{job=\"access-point\"} == 1)";
              legendFormat = "Active Instances";
            }
          ];
        }
        {
          id = 2;
          title = "Scaling Events";
          type = "graph";
          gridPos = {
            x = 12;
            y = 0;
            w = 12;
            h = 8;
          };
          targets = [
            {
              expr = "rate(ah_autoscaler_scale_up_total[5m])";
              legendFormat = "Scale Up";
            }
            {
              expr = "rate(ah_autoscaler_scale_down_total[5m])";
              legendFormat = "Scale Down";
            }
          ];
        }
        {
          id = 3;
          title = "Average CPU Usage";
          type = "graph";
          gridPos = {
            x = 0;
            y = 8;
            w = 8;
            h = 8;
          };
          targets = [
            {
              expr = "avg(ah_cpu_percent{job=\"access-point\"})";
              legendFormat = "CPU %";
            }
          ];
        }
        {
          id = 4;
          title = "Average Memory Usage";
          type = "graph";
          gridPos = {
            x = 8;
            y = 8;
            w = 8;
            h = 8;
          };
          targets = [
            {
              expr = "avg(ah_memory_percent{job=\"access-point\"})";
              legendFormat = "Memory %";
            }
          ];
        }
        {
          id = 5;
          title = "Total Request Rate";
          type = "graph";
          gridPos = {
            x = 16;
            y = 8;
            w = 8;
            h = 8;
          };
          targets = [
            {
              expr = "sum(rate(ah_http_requests_total{job=\"access-point\"}[5m]))";
              legendFormat = "Requests/sec";
            }
          ];
        }
      ];
    }
  );

  # Prometheus alerting rules
  # See: https://prometheus.io/docs/prometheus/latest/configuration/alerting_rules/
  prometheusAlertRules = pkgs.writeText "ah-alert-rules.yml" ''
    groups:
      - name: agent-harbor-access-point
        interval: 30s
        rules:
          # Alert when request latency p95 exceeds 1 second for 5 minutes
          - alert: AgentHarborHighLatency
            expr: histogram_quantile(0.95, rate(ah_http_request_duration_seconds_bucket{job="access-point"}[5m])) > 1
            for: 5m
            labels:
              severity: warning
              component: access-point
            annotations:
              summary: "Agent Harbor request latency is high"
              description: "P95 latency is {{ $value }}s (threshold: 1s)"
              runbook: |
                1. Check access point logs for errors: journalctl -u agent-harbor-access-point
                2. Verify database connection pool is not exhausted
                3. Check if autoscaler has reached max instances
                4. Review slow queries in PostgreSQL: SELECT * FROM pg_stat_statements ORDER BY mean_exec_time DESC LIMIT 10
                5. Consider scaling up resources or optimizing queries

          # Alert when error rate exceeds 1% for 5 minutes
          - alert: AgentHarborHighErrorRate
            expr: |
              rate(ah_http_requests_total{job="access-point",status=~"5.."}[5m])
              / rate(ah_http_requests_total{job="access-point"}[5m]) > 0.01
            for: 5m
            labels:
              severity: critical
              component: access-point
            annotations:
              summary: "Agent Harbor error rate is high"
              description: "Error rate is {{ $value | humanizePercentage }} (threshold: 1%)"
              runbook: |
                1. Check access point logs: journalctl -u agent-harbor-access-point -n 100
                2. Verify database connectivity: systemctl status postgresql
                3. Check for rate limiting or authentication failures
                4. Review recent deployments or configuration changes
                5. Investigate specific error messages in logs

          # Alert when service is down for 1 minute
          - alert: AgentHarborServiceDown
            expr: up{job="access-point"} == 0
            for: 1m
            labels:
              severity: critical
              component: access-point
            annotations:
              summary: "Agent Harbor service is down"
              description: "Instance {{ $labels.instance }} is unreachable"
              runbook: |
                1. Check service status: systemctl status agent-harbor-access-point
                2. Review service logs: journalctl -u agent-harbor-access-point -n 100
                3. Verify the service can bind to the configured port
                4. Check if the process crashed or was OOM killed: dmesg | tail
                5. Restart the service if needed: systemctl restart agent-harbor-access-point

      - name: agent-harbor-postgresql
        interval: 30s
        rules:
          # Alert when connection pool is near exhaustion (>90% for 5 minutes)
          - alert: PostgreSQLConnectionPoolNearExhaustion
            expr: |
              pg_stat_database_numbackends{job="postgresql"}
              / pg_settings_max_connections{job="postgresql"} > 0.9
            for: 5m
            labels:
              severity: warning
              component: postgresql
            annotations:
              summary: "PostgreSQL connection pool near exhaustion"
              description: "Connection usage is {{ $value | humanizePercentage }} of max_connections"
              runbook: |
                1. Check active connections: SELECT count(*) FROM pg_stat_activity
                2. Identify long-running queries: SELECT pid, now() - pg_stat_activity.query_start AS duration, query FROM pg_stat_activity WHERE state = 'active' ORDER BY duration DESC
                3. Consider increasing max_connections or PgBouncer pool size
                4. Review application connection management (ensure connections are closed)
                5. Check for connection leaks in application code

          # Alert when replication lag exceeds 10 seconds
          - alert: PostgreSQLReplicationLag
            expr: pg_replication_lag{job="postgresql"} > 10
            for: 2m
            labels:
              severity: warning
              component: postgresql
            annotations:
              summary: "PostgreSQL replication lag is high"
              description: "Replication lag is {{ $value }}s (threshold: 10s)"
              runbook: |
                1. Check replication status: SELECT * FROM pg_stat_replication
                2. Verify network connectivity between primary and replicas
                3. Check if replica is applying WAL: SELECT pg_is_in_recovery(), pg_last_wal_receive_lsn(), pg_last_wal_replay_lsn()
                4. Review replica server load (CPU, disk I/O)
                5. Consider increasing wal_keep_size if lag is due to WAL retention

          # Alert when database is down
          - alert: PostgreSQLServiceDown
            expr: pg_up{job="postgresql"} == 0
            for: 1m
            labels:
              severity: critical
              component: postgresql
            annotations:
              summary: "PostgreSQL service is down"
              description: "PostgreSQL instance {{ $labels.instance }} is unreachable"
              runbook: |
                1. Check service status: systemctl status postgresql
                2. Review PostgreSQL logs: journalctl -u postgresql -n 100
                3. Check disk space: df -h /var/lib/postgresql
                4. Verify PostgreSQL process: ps aux | grep postgres
                5. Attempt to restart: systemctl restart postgresql

      - name: agent-harbor-system
        interval: 30s
        rules:
          # Alert when CPU usage exceeds 90% for 10 minutes
          - alert: HighCPUUsage
            expr: 100 - (avg by (instance) (irate(node_cpu_seconds_total{mode="idle"}[5m])) * 100) > 90
            for: 10m
            labels:
              severity: warning
              component: system
            annotations:
              summary: "High CPU usage detected"
              description: "CPU usage is {{ $value }}% on {{ $labels.instance }}"
              runbook: |
                1. Check top processes: top or htop
                2. Identify CPU-intensive processes: ps aux --sort=-%cpu | head
                3. Review access point and database performance metrics
                4. Consider scaling up resources or optimizing workloads
                5. Check if autoscaler is at max capacity

          # Alert when memory usage exceeds 90% for 10 minutes
          - alert: HighMemoryUsage
            expr: (1 - (node_memory_MemAvailable_bytes / node_memory_MemTotal_bytes)) * 100 > 90
            for: 10m
            labels:
              severity: warning
              component: system
            annotations:
              summary: "High memory usage detected"
              description: "Memory usage is {{ $value }}% on {{ $labels.instance }}"
              runbook: |
                1. Check memory usage: free -h
                2. Identify memory-intensive processes: ps aux --sort=-%mem | head
                3. Review PostgreSQL shared_buffers and work_mem settings
                4. Check for memory leaks in access point service
                5. Consider increasing available RAM or optimizing memory usage

          # Alert when disk usage exceeds 85%
          - alert: HighDiskUsage
            expr: (1 - (node_filesystem_avail_bytes{fstype!="tmpfs"} / node_filesystem_size_bytes)) * 100 > 85
            for: 5m
            labels:
              severity: warning
              component: system
            annotations:
              summary: "High disk usage detected"
              description: "Disk usage is {{ $value }}% on {{ $labels.instance }} ({{ $labels.mountpoint }})"
              runbook: |
                1. Check disk usage: df -h
                2. Identify large files/directories: du -h --max-depth=1 / | sort -hr | head
                3. Review PostgreSQL database size and logs
                4. Check backup repository size
                5. Clean up old logs, backups, or temporary files
                6. Consider increasing disk space

      - name: agent-harbor-autoscaler
        interval: 30s
        rules:
          # Alert when autoscaler is at max instances for 5 minutes
          - alert: AutoscalerAtMaxCapacity
            expr: count(up{job="access-point"} == 1) >= ${toString cfg.autoscalerMaxInstances}
            for: 5m
            labels:
              severity: warning
              component: autoscaler
            annotations:
              summary: "Autoscaler at maximum capacity"
              description: "Running {{ $value }} instances (max: ${toString cfg.autoscalerMaxInstances})"
              runbook: |
                1. Review current load and request rate
                2. Check if load is legitimate or due to attack/abuse
                3. Consider increasing max_instances configuration
                4. Review rate limiting configuration
                5. Investigate if specific tenants are causing high load
                6. Consider scaling infrastructure (bigger instances, more resources)
  '';

  # Loki configuration file
  # See: https://grafana.com/docs/loki/latest/configuration/
  lokiConfig = pkgs.writeText "loki.yaml" ''
    auth_enabled: false

    server:
      http_listen_port: ${toString cfg.loki.port}
      grpc_listen_port: 9096

    common:
      path_prefix: /var/lib/loki
      storage:
        filesystem:
          chunks_directory: /var/lib/loki/chunks
          rules_directory: /var/lib/loki/rules
      replication_factor: 1
      ring:
        instance_addr: 127.0.0.1
        kvstore:
          store: inmemory

    schema_config:
      configs:
        - from: 2020-10-24
          store: boltdb-shipper
          object_store: filesystem
          schema: v11
          index:
            prefix: index_
            period: 24h

    limits_config:
      retention_period: ${toString cfg.loki.retentionDays}d
      max_query_length: 0h  # No limit
      max_query_lookback: ${toString cfg.loki.retentionDays}d

    chunk_store_config:
      max_look_back_period: ${toString cfg.loki.retentionDays}d

    table_manager:
      retention_deletes_enabled: true
      retention_period: ${toString cfg.loki.retentionDays}d

    compactor:
      working_directory: /var/lib/loki/compactor
      shared_store: filesystem
      compaction_interval: 10m
      retention_enabled: true
      retention_delete_delay: 2h
      retention_delete_worker_count: 150
  '';

  # Promtail configuration file
  # See: https://grafana.com/docs/loki/latest/clients/promtail/configuration/
  promtailConfig = pkgs.writeText "promtail.yaml" ''
    server:
      http_listen_port: 9080
      grpc_listen_port: 0

    positions:
      filename: /var/lib/promtail/positions.yaml

    clients:
      - url: ${cfg.promtail.lokiUrl}/loki/api/v1/push

    scrape_configs:
      # Scrape systemd journal logs
      - job_name: systemd-journal
        journal:
          json: false
          max_age: 12h
          path: /var/log/journal
          labels:
            job: systemd-journal
        relabel_configs:
          - source_labels: ['__journal__systemd_unit']
            target_label: 'unit'
          - source_labels: ['__journal__hostname']
            target_label: 'host'
          - source_labels: ['__journal_priority']
            target_label: 'priority'

      # Scrape Agent Harbor access point logs
      - job_name: agent-harbor-access-point
        static_configs:
          - targets:
              - localhost
            labels:
              job: access-point
              __path__: /var/log/agent-harbor/access-point.log

      # Scrape Agent Harbor autoscaler logs
      - job_name: agent-harbor-autoscaler
        static_configs:
          - targets:
              - localhost
            labels:
              job: autoscaler
              __path__: /var/log/agent-harbor/autoscaler.log

      # Scrape nginx logs
      - job_name: nginx
        static_configs:
          - targets:
              - localhost
            labels:
              job: nginx
              __path__: /var/log/nginx/*.log
  '';

  # Tempo configuration file (optional)
  # See: https://grafana.com/docs/tempo/latest/configuration/
  tempoConfig = pkgs.writeText "tempo.yaml" ''
    server:
      http_listen_port: ${toString cfg.tempo.port}

    distributor:
      receivers:
        jaeger:
          protocols:
            thrift_http:
            grpc:
            thrift_binary:
            thrift_compact:
        zipkin:
        otlp:
          protocols:
            http:
            grpc:
        opencensus:

    ingester:
      trace_idle_period: 10s
      max_block_bytes: 1_000_000
      max_block_duration: 5m

    compactor:
      compaction:
        block_retention: ${toString cfg.tempo.retentionDays}d

    storage:
      trace:
        backend: local
        local:
          path: /var/lib/tempo/traces
        wal:
          path: /var/lib/tempo/wal
        pool:
          max_workers: 100
          queue_depth: 10000
  '';

in
{
  options.services.agent-harbor.observability = {
    enable = lib.mkEnableOption "Agent Harbor Observability Stack";

    prometheus = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = ''
          Enable Prometheus metrics collection.

          Prometheus scrapes metrics from all Agent Harbor services
          and evaluates alert rules.
        '';
      };

      port = lib.mkOption {
        type = lib.types.port;
        default = 9090;
        description = ''
          Prometheus web UI and API port.

          Default: 9090 (standard Prometheus port)
        '';
      };

      retentionDays = lib.mkOption {
        type = lib.types.int;
        default = 15;
        description = ''
          Number of days to retain metrics data.

          Default: 15 days
        '';
      };

      scrapeConfigs = lib.mkOption {
        type = lib.types.listOf lib.types.attrs;
        default = [ ];
        description = ''
          Additional Prometheus scrape configurations.

          By default, the module auto-configures scraping for:
          - Access Point instances (if ah-access-point module is enabled)
          - PostgreSQL (if ah-postgresql.monitoring is enabled)
          - PgBouncer (if ah-postgresql.pgbouncer is enabled)
          - Nginx (if ah-load-balancer.monitoring is enabled)

          Use this option to add custom scrape targets.
        '';
      };
    };

    grafana = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = ''
          Enable Grafana dashboards and visualization.

          Grafana provides pre-built dashboards for Agent Harbor metrics.
        '';
      };

      port = lib.mkOption {
        type = lib.types.port;
        default = 3001;
        description = ''
          Grafana web UI port.

          Default: 3001 (to avoid conflict with access point default port)
        '';
      };

      domain = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "grafana.example.com";
        description = ''
          Domain name for Grafana web UI.

          If set, enables TLS/ACME integration via nginx reverse proxy.
        '';
      };

      adminUser = lib.mkOption {
        type = lib.types.str;
        default = "admin";
        description = ''
          Grafana admin username.

          Default: admin
        '';
      };

      adminPasswordFile = lib.mkOption {
        type = lib.types.nullOr lib.types.path;
        default = null;
        example = "/run/secrets/grafana-admin-password";
        description = ''
          Path to file containing Grafana admin password.

          If not set, Grafana will generate a random password on first start.
          The password will be logged to the journal.

          For production, use a secret management solution like sops-nix.
        '';
      };

      secretKeyFile = lib.mkOption {
        type = lib.types.nullOr lib.types.path;
        default = null;
        example = "/run/secrets/grafana-secret-key";
        description = ''
          Path to a file containing Grafana's security.secret_key.

          Grafana uses this key to encrypt secrets in its database. When this
          option is unset, the module generates a persistent local key at
          ${grafanaGeneratedSecretKeyFile} during Grafana startup and references
          it through Grafana's file provider. For production deployments, set
          this to a secret-managed runtime path such as a sops-nix secret.
        '';
      };

      dashboards = {
        accessPoint = lib.mkOption {
          type = lib.types.bool;
          default = true;
          description = "Enable Access Point dashboard";
        };

        postgresql = lib.mkOption {
          type = lib.types.bool;
          default = true;
          description = "Enable PostgreSQL dashboard";
        };

        tenantActivity = lib.mkOption {
          type = lib.types.bool;
          default = true;
          description = "Enable Tenant Activity dashboard";
        };

        autoscaler = lib.mkOption {
          type = lib.types.bool;
          default = true;
          description = "Enable Auto-Scaler dashboard";
        };
      };
    };

    loki = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = ''
          Enable Loki log aggregation.

          Loki collects logs from all Agent Harbor services via Promtail.
        '';
      };

      port = lib.mkOption {
        type = lib.types.port;
        default = 3100;
        description = ''
          Loki HTTP API port.

          Default: 3100 (standard Loki port)
        '';
      };

      retentionDays = lib.mkOption {
        type = lib.types.int;
        default = 7;
        description = ''
          Number of days to retain log data.

          Default: 7 days
        '';
      };
    };

    promtail = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = ''
          Enable Promtail log shipping to Loki.

          Promtail collects logs from systemd journal and log files,
          then forwards them to Loki.
        '';
      };

      lokiUrl = lib.mkOption {
        type = lib.types.str;
        default = "http://localhost:${toString cfg.loki.port}";
        description = ''
          Loki instance URL for log shipping.

          Default: http://localhost:3100 (local Loki instance)
        '';
      };
    };

    alertmanager = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = ''
          Enable AlertManager for alert routing and notifications.

          AlertManager receives alerts from Prometheus and routes them
          to configured notification channels (Slack, PagerDuty, etc.)
        '';
      };

      port = lib.mkOption {
        type = lib.types.port;
        default = 9093;
        description = ''
          AlertManager web UI and API port.

          Default: 9093 (standard AlertManager port)
        '';
      };

      slack = {
        enable = lib.mkOption {
          type = lib.types.bool;
          default = false;
          description = "Enable Slack notifications";
        };

        webhookUrl = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          example = "https://hooks.slack.com/services/XXX/YYY/ZZZ";
          description = ''
            Slack webhook URL for notifications.

            Deprecated and rejected when slack.enable is true because inline
            notification webhook URLs are capability-bearing secrets that would
            be rendered into the Nix store. Use webhookUrlFile instead.
          '';
        };

        webhookUrlFile = lib.mkOption {
          type = lib.types.nullOr lib.types.path;
          default = null;
          example = "/run/secrets/agent-harbor/slack-webhook-url";
          description = ''
            Path to a file containing the Slack webhook URL for notifications.

            Required when slack.enable is true. Prefer a runtime secret path
            such as a sops-nix secret so the webhook URL is not copied into
            the Nix store or generated service configuration.
          '';
        };

        channel = lib.mkOption {
          type = lib.types.str;
          default = "#alerts";
          example = "#agent-harbor-alerts";
          description = "Slack channel for notifications";
        };
      };

      pagerduty = {
        enable = lib.mkOption {
          type = lib.types.bool;
          default = false;
          description = "Enable PagerDuty notifications";
        };

        serviceKey = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          example = "your-pagerduty-service-key";
          description = ''
            PagerDuty integration key for notifications.

            Deprecated and rejected when pagerduty.enable is true because
            inline notification keys are capability-bearing secrets that would
            be rendered into the Nix store. Use serviceKeyFile instead.
          '';
        };

        serviceKeyFile = lib.mkOption {
          type = lib.types.nullOr lib.types.path;
          default = null;
          example = "/run/secrets/agent-harbor/pagerduty-service-key";
          description = ''
            Path to a file containing the PagerDuty integration key for
            notifications.

            Required when pagerduty.enable is true. Prefer a runtime secret
            path such as a sops-nix secret so the integration key is not
            copied into the Nix store or generated service configuration.
          '';
        };
      };
    };

    tempo = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = ''
          Enable Tempo distributed tracing.

          Tempo collects and stores distributed traces from Agent Harbor
          services. This is optional and primarily useful for debugging
          complex multi-service requests.
        '';
      };

      port = lib.mkOption {
        type = lib.types.port;
        default = 3200;
        description = ''
          Tempo HTTP API port.

          Default: 3200 (standard Tempo port)
        '';
      };

      retentionDays = lib.mkOption {
        type = lib.types.int;
        default = 7;
        description = ''
          Number of days to retain trace data.

          Default: 7 days
        '';
      };
    };

    # Internal option for alert rules (used by autoscaler alerts)
    autoscalerMaxInstances = lib.mkOption {
      type = lib.types.int;
      default = 10;
      internal = true;
      description = "Maximum autoscaler instances (for alert rules)";
    };
  };

  config = lib.mkIf cfg.enable {
    # Assertions for configuration validation
    assertions = [
      {
        assertion = !cfg.alertmanager.slack.enable || cfg.alertmanager.slack.webhookUrl == null;
        message = ''
          Slack notifications set alertmanager.slack.webhookUrl, which would
          embed a capability-bearing webhook URL in the Nix store. Use
          alertmanager.slack.webhookUrlFile instead.
        '';
      }
      {
        assertion = !cfg.alertmanager.slack.enable || cfg.alertmanager.slack.webhookUrlFile != null;
        message = ''
          Slack notifications are enabled but webhookUrlFile is not set.
          Set services.agent-harbor.observability.alertmanager.slack.webhookUrlFile
        '';
      }
      {
        assertion = !cfg.alertmanager.pagerduty.enable || cfg.alertmanager.pagerduty.serviceKey == null;
        message = ''
          PagerDuty notifications set alertmanager.pagerduty.serviceKey, which
          would embed a capability-bearing integration key in the Nix store.
          Use alertmanager.pagerduty.serviceKeyFile instead.
        '';
      }
      {
        assertion = !cfg.alertmanager.pagerduty.enable || cfg.alertmanager.pagerduty.serviceKeyFile != null;
        message = ''
          PagerDuty notifications are enabled but serviceKeyFile is not set.
          Set services.agent-harbor.observability.alertmanager.pagerduty.serviceKeyFile
        '';
      }
      {
        assertion = !cfg.promtail.enable || cfg.loki.enable;
        message = ''
          Promtail is enabled but Loki is disabled.
          Either enable Loki or disable Promtail.
        '';
      }
    ];

    # Prometheus service configuration
    services.prometheus = lib.mkIf cfg.prometheus.enable {
      enable = true;
      port = cfg.prometheus.port;

      # Retention configuration
      retentionTime = "${toString cfg.prometheus.retentionDays}d";

      # AlertManager integration
      alertmanagers = lib.mkIf cfg.alertmanager.enable [
        {
          static_configs = [
            {
              targets = [ "localhost:${toString cfg.alertmanager.port}" ];
            }
          ];
        }
      ];

      # AlertManager configuration (if enabled)
      alertmanager = lib.mkIf cfg.alertmanager.enable {
        enable = true;
        port = cfg.alertmanager.port;
        # Use a Nix attribute set for configuration instead of reading YAML
        configuration = {
          global = {
            resolve_timeout = "5m";
          };
          route = {
            group_by = [
              "alertname"
              "cluster"
              "service"
            ];
            group_wait = "10s";
            group_interval = "10s";
            repeat_interval = "12h";
            receiver = "default";
            routes =
              [ ]
              ++ lib.optionals cfg.alertmanager.slack.enable [
                {
                  match = {
                    severity = "critical";
                  };
                  receiver = "slack-critical";
                  continue = true;
                }
                {
                  match = {
                    severity = "warning";
                  };
                  receiver = "slack-warning";
                  continue = true;
                }
              ]
              ++ lib.optionals cfg.alertmanager.pagerduty.enable [
                {
                  match = {
                    severity = "critical";
                  };
                  receiver = "pagerduty";
                  continue = true;
                }
              ];
          };
          receivers = [
            { name = "default"; }
          ]
          ++ lib.optional cfg.alertmanager.slack.enable {
            name = "slack-critical";
            slack_configs = [
              (
                {
                  channel = cfg.alertmanager.slack.channel;
                  title = ":fire: [{{ .Status | toUpper }}] {{ .GroupLabels.alertname }}";
                  text = ''
                    {{ range .Alerts }}
                      *Alert:* {{ .Annotations.summary }}
                      *Description:* {{ .Annotations.description }}
                      *Severity:* {{ .Labels.severity }}
                      *Component:* {{ .Labels.component }}
                      {{ if .Annotations.runbook }}*Runbook:*
                      {{ .Annotations.runbook }}{{ end }}
                    {{ end }}
                  '';
                  send_resolved = true;
                  color = "{{ if eq .Status \"firing\" }}danger{{ else }}good{{ end }}";
                }
                // lib.optionalAttrs (cfg.alertmanager.slack.webhookUrlFile != null) {
                  api_url_file = toString cfg.alertmanager.slack.webhookUrlFile;
                }
              )
            ];
          }
          ++ lib.optional cfg.alertmanager.slack.enable {
            name = "slack-warning";
            slack_configs = [
              (
                {
                  channel = cfg.alertmanager.slack.channel;
                  title = ":warning: [{{ .Status | toUpper }}] {{ .GroupLabels.alertname }}";
                  text = ''
                    {{ range .Alerts }}
                      *Alert:* {{ .Annotations.summary }}
                      *Description:* {{ .Annotations.description }}
                      *Severity:* {{ .Labels.severity }}
                      *Component:* {{ .Labels.component }}
                    {{ end }}
                  '';
                  send_resolved = true;
                  color = "{{ if eq .Status \"firing\" }}warning{{ else }}good{{ end }}";
                }
                // lib.optionalAttrs (cfg.alertmanager.slack.webhookUrlFile != null) {
                  api_url_file = toString cfg.alertmanager.slack.webhookUrlFile;
                }
              )
            ];
          }
          ++ lib.optional cfg.alertmanager.pagerduty.enable {
            name = "pagerduty";
            pagerduty_configs = [
              (
                {
                  description = "{{ .GroupLabels.alertname }}";
                  details = {
                    summary = "{{ .Annotations.summary }}";
                    description = "{{ .Annotations.description }}";
                    severity = "{{ .Labels.severity }}";
                    component = "{{ .Labels.component }}";
                  };
                }
                // lib.optionalAttrs (cfg.alertmanager.pagerduty.serviceKeyFile != null) {
                  service_key_file = toString cfg.alertmanager.pagerduty.serviceKeyFile;
                }
              )
            ];
          };
          inhibit_rules = [
            {
              source_match = {
                severity = "critical";
              };
              target_match = {
                severity = "warning";
              };
              equal = [
                "alertname"
                "instance"
              ];
            }
          ];
        };
      };

      # Alert rules
      ruleFiles = [ prometheusAlertRules ];

      # Scrape configurations
      # Auto-discover Agent Harbor services if their modules are enabled
      scrapeConfigs = [
        # Prometheus self-monitoring
        {
          job_name = "prometheus";
          static_configs = [
            {
              targets = [ "localhost:${toString cfg.prometheus.port}" ];
            }
          ];
        }
      ]
      ++ lib.optional (config.services.agent-harbor.postgresql.monitoring.enable or false) {
        # PostgreSQL metrics (postgres_exporter)
        job_name = "postgresql";
        static_configs = [
          {
            targets = [ "localhost:${toString config.services.agent-harbor.postgresql.monitoring.port}" ];
          }
        ];
      }
      ++ lib.optional (config.services.agent-harbor.postgresql.pgbouncer.enable or false) {
        # PgBouncer metrics (pgbouncer_exporter)
        job_name = "pgbouncer";
        static_configs = [
          {
            targets = [ "localhost:9127" ]; # Standard pgbouncer_exporter port
          }
        ];
      }
      ++ lib.optional (config.services.agent-harbor.load-balancer.monitoring.enable or false) {
        # Nginx metrics (nginx-prometheus-exporter)
        job_name = "nginx";
        static_configs = [
          {
            targets = [ "localhost:${toString config.services.agent-harbor.load-balancer.monitoring.port}" ];
          }
        ];
      }
      ++ lib.optional (config.services.agent-harbor.access-point.enable or false) {
        # Access Point metrics (if metrics endpoint is implemented)
        job_name = "access-point";
        static_configs = [
          {
            targets = [ "localhost:${toString config.services.agent-harbor.access-point.settings.port}" ];
          }
        ];
      }
      ++ cfg.prometheus.scrapeConfigs; # User-provided scrape configs

      # Global configuration
      globalConfig = {
        scrape_interval = "15s";
        evaluation_interval = "15s";
      };
    };

    # Grafana service configuration
    services.grafana = lib.mkIf cfg.grafana.enable {
      enable = true;

      settings = {
        server = {
          http_port = cfg.grafana.port;
          domain = if cfg.grafana.domain != null then cfg.grafana.domain else "localhost";
          root_url =
            if cfg.grafana.domain != null then
              "https://${cfg.grafana.domain}"
            else
              "http://localhost:${toString cfg.grafana.port}";
        };

        security = {
          admin_user = cfg.grafana.adminUser;
          secret_key = "$__file{${grafanaSecretKeyFile}}";
          admin_password = lib.mkIf (
            cfg.grafana.adminPasswordFile != null
          ) "$__file{${cfg.grafana.adminPasswordFile}}";
        };

        analytics = {
          reporting_enabled = false;
          check_for_updates = false;
        };
      };

      # Provision Prometheus datasource
      provision = {
        enable = true;

        datasources.settings.datasources = [
          {
            name = "Prometheus";
            type = "prometheus";
            access = "proxy";
            url = "http://localhost:${toString cfg.prometheus.port}";
            isDefault = true;
          }
        ]
        ++ lib.optional cfg.loki.enable {
          name = "Loki";
          type = "loki";
          access = "proxy";
          url = "http://localhost:${toString cfg.loki.port}";
        }
        ++ lib.optional cfg.tempo.enable {
          name = "Tempo";
          type = "tempo";
          access = "proxy";
          url = "http://localhost:${toString cfg.tempo.port}";
        };

        # Provision dashboards
        dashboards.settings.providers = [
          {
            name = "Agent Harbor";
            type = "file";
            options.path = "/var/lib/grafana/dashboards";
          }
        ];
      };
    };

    systemd.services.grafana.preStart =
      lib.mkIf (cfg.grafana.enable && cfg.grafana.secretKeyFile == null)
        (
          lib.mkBefore ''
            secret_key_file=${lib.escapeShellArg grafanaGeneratedSecretKeyFile}
            if [ ! -s "$secret_key_file" ]; then
              umask 077
              ${pkgs.coreutils}/bin/head -c 48 /dev/urandom | ${pkgs.coreutils}/bin/base64 > "$secret_key_file"
              ${pkgs.coreutils}/bin/chown grafana:grafana "$secret_key_file"
              ${pkgs.coreutils}/bin/chmod 0600 "$secret_key_file"
            fi
          ''
        );

    # Create dashboard files in Grafana's dashboard directory
    systemd.tmpfiles.rules = lib.mkIf cfg.grafana.enable (
      [ "d /var/lib/grafana/dashboards 0755 grafana grafana -" ]
      ++ lib.optional cfg.grafana.dashboards.accessPoint "L+ /var/lib/grafana/dashboards/access-point.json - - - - ${accessPointDashboard}"
      ++ lib.optional cfg.grafana.dashboards.postgresql "L+ /var/lib/grafana/dashboards/postgresql.json - - - - ${postgresqlDashboard}"
      ++ lib.optional cfg.grafana.dashboards.tenantActivity "L+ /var/lib/grafana/dashboards/tenant-activity.json - - - - ${tenantActivityDashboard}"
      ++ lib.optional cfg.grafana.dashboards.autoscaler "L+ /var/lib/grafana/dashboards/autoscaler.json - - - - ${autoscalerDashboard}"
    );

    # Loki service configuration
    systemd.services.loki = lib.mkIf cfg.loki.enable {
      description = "Loki log aggregation system";
      after = [ "network.target" ];
      wantedBy = [ "multi-user.target" ];

      serviceConfig = {
        Type = "simple";
        User = "loki";
        Group = "loki";
        ExecStart = "${pkgs.grafana-loki}/bin/loki -config.file=${lokiConfig}";
        Restart = "always";
        RestartSec = 5;

        # State directory
        StateDirectory = "loki";
        StateDirectoryMode = "0750";

        # Security hardening
        NoNewPrivileges = true;
        PrivateTmp = true;
        ProtectSystem = "strict";
        ProtectHome = true;
        ReadWritePaths = [ "/var/lib/loki" ];
      };
    };

    # Create loki user
    users.users.loki = lib.mkIf cfg.loki.enable {
      isSystemUser = true;
      group = "loki";
      description = "Loki service user";
    };

    users.groups.loki = lib.mkIf cfg.loki.enable { };

    # Promtail service configuration
    systemd.services.promtail = lib.mkIf cfg.promtail.enable {
      description = "Promtail log shipping agent";
      after = [ "network.target" ] ++ lib.optional cfg.loki.enable "loki.service";
      wantedBy = [ "multi-user.target" ];

      serviceConfig = {
        Type = "simple";
        User = "promtail";
        Group = "promtail";
        ExecStart = "${pkgs.grafana-loki}/bin/promtail -config.file=${promtailConfig}";
        Restart = "always";
        RestartSec = 5;

        # State directory
        StateDirectory = "promtail";
        StateDirectoryMode = "0750";

        # Security hardening
        NoNewPrivileges = true;
        PrivateTmp = true;
        ProtectSystem = "strict";
        ProtectHome = true;
        ReadWritePaths = [
          "/var/lib/promtail"
          "/var/log"
        ];

        # Grant access to systemd journal
        SupplementaryGroups = [ "systemd-journal" ];
      };
    };

    # Create promtail user
    users.users.promtail = lib.mkIf cfg.promtail.enable {
      isSystemUser = true;
      group = "promtail";
      description = "Promtail service user";
    };

    users.groups.promtail = lib.mkIf cfg.promtail.enable { };

    # Tempo service configuration
    systemd.services.tempo = lib.mkIf cfg.tempo.enable {
      description = "Tempo distributed tracing system";
      after = [ "network.target" ];
      wantedBy = [ "multi-user.target" ];

      serviceConfig = {
        Type = "simple";
        User = "tempo";
        Group = "tempo";
        ExecStart = "${pkgs.tempo}/bin/tempo -config.file=${tempoConfig}";
        Restart = "always";
        RestartSec = 5;

        # State directory
        StateDirectory = "tempo";
        StateDirectoryMode = "0750";

        # Security hardening
        NoNewPrivileges = true;
        PrivateTmp = true;
        ProtectSystem = "strict";
        ProtectHome = true;
        ReadWritePaths = [ "/var/lib/tempo" ];
      };
    };

    # Create tempo user
    users.users.tempo = lib.mkIf cfg.tempo.enable {
      isSystemUser = true;
      group = "tempo";
      description = "Tempo service user";
    };

    users.groups.tempo = lib.mkIf cfg.tempo.enable { };

    # Firewall configuration (optional - users should explicitly open ports)
    # networking.firewall.allowedTCPPorts = [
    #   cfg.prometheus.port
    #   cfg.grafana.port
    #   cfg.loki.port
    #   cfg.alertmanager.port
    # ] ++ lib.optional cfg.tempo.enable cfg.tempo.port;
  };
}
