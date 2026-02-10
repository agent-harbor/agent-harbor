# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# NixOS module for Agent Harbor Auto-Scaler
#
# This module provides automatic scaling of Agent Harbor access point instances
# based on Prometheus metrics (CPU, memory, request rate, queue depth).
#
# Features:
# - Metric collection from Prometheus (CPU, memory, request rate, queue depth)
# - Configurable scaling policies with thresholds
# - NixOS-native implementation using systemd instantiated services
# - Graceful shutdown handling for scale-down with connection draining
# - Cooldown periods to prevent thrashing
# - Alerting for scaling events via Prometheus Alertmanager
# - Min/max instance limits enforcement
# - Support for multiple backend types (systemd, docker, libvirt, cloud)
#
# Architecture:
# - Controller service monitors Prometheus metrics at regular intervals
# - Makes scaling decisions based on configurable thresholds
# - Uses systemd instantiated services (ah-access-point@N.service) for scaling
# - Implements connection draining before stopping instances
# - Logs all scaling events for audit trail
#
# Scaling Decision Logic:
# 1. Query Prometheus for current metrics (average over evaluation period)
# 2. Compare against scale-up and scale-down thresholds
# 3. Check cooldown period (prevent rapid scaling changes)
# 4. Respect min/max instance limits
# 5. For scale-up: Start new instance immediately
# 6. For scale-down: Mark instance for draining, wait for connections, then stop
#
# Connection Draining Process:
# 1. Mark instance as "draining" in load balancer (remove from rotation)
# 2. Wait for active connections to complete (up to draining.timeout)
# 3. Check health endpoint to verify no active connections
# 4. Stop the instance gracefully (SIGTERM, then SIGKILL if timeout)
#
# Prometheus Metrics Used:
# - ah_cpu_percent: CPU usage percentage
# - ah_memory_percent: Memory usage percentage
# - ah_http_requests_per_second: Request rate
# - ah_queue_depth: Number of queued requests
# - ah_active_connections: Number of active connections (for draining)
#
# See specs/Public/Multi-Tenant-Access-Point.status.org M11 for design details.

{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.services.agent-harbor.autoscaler;

  # Autoscaler controller script (Bash implementation)
  # This could be rewritten in Rust for better performance and type safety,
  # but Bash is sufficient for the initial implementation and integrates
  # well with systemd and Prometheus CLI tools.
  #
  # The controller:
  # 1. Queries Prometheus for current metrics
  # 2. Makes scaling decisions based on thresholds
  # 3. Manages systemd service instances
  # 4. Implements connection draining for graceful shutdown
  # 5. Logs all scaling events
  controllerScript = pkgs.writeShellScript "ah-autoscaler-controller" ''
    set -euo pipefail

    # Configuration from NixOS module options
    METRICS_ENDPOINT="${cfg.metricsEndpoint}"
    MIN_INSTANCES=${toString cfg.instances.min}
    MAX_INSTANCES=${toString cfg.instances.max}
    SCALE_UP_CPU_THRESHOLD=${toString cfg.scaling.scaleUpThreshold.cpuPercent}
    SCALE_UP_MEMORY_THRESHOLD=${toString cfg.scaling.scaleUpThreshold.memoryPercent}
    SCALE_UP_RPS_THRESHOLD=${toString cfg.scaling.scaleUpThreshold.requestsPerSecond}
    SCALE_DOWN_CPU_THRESHOLD=${toString cfg.scaling.scaleDownThreshold.cpuPercent}
    SCALE_DOWN_MEMORY_THRESHOLD=${toString cfg.scaling.scaleDownThreshold.memoryPercent}
    SCALE_DOWN_RPS_THRESHOLD=${toString cfg.scaling.scaleDownThreshold.requestsPerSecond}
    SCALE_UP_COOLDOWN=${toString cfg.scaling.scaleUpCooldown}
    SCALE_DOWN_COOLDOWN=${toString cfg.scaling.scaleDownCooldown}
    EVALUATION_PERIODS=${toString cfg.scaling.evaluationPeriods}
    DRAINING_ENABLED=${if cfg.draining.enable then "true" else "false"}
    DRAINING_TIMEOUT=${toString cfg.draining.timeout}
    HEALTH_CHECK_PATH="${cfg.draining.healthCheckPath}"
    SERVICE_TEMPLATE="${cfg.backend.serviceTemplate}"
    WEBHOOK_URL="${if cfg.alerting.webhookUrl != null then cfg.alerting.webhookUrl else ""}"
    WEBHOOK_SECRET_FILE="${
      if cfg.alerting.webhookSecretFile != null then toString cfg.alerting.webhookSecretFile else ""
    }"
    LOG_FILE="/var/log/agent-harbor/autoscaler.log"
    STATE_DIR="/var/lib/agent-harbor/autoscaler"

    # Ensure state directory exists
    mkdir -p "$STATE_DIR"
    mkdir -p "$(dirname "$LOG_FILE")"

    # Logging function
    log() {
      local level="$1"
      shift
      echo "[$(date -Iseconds)] [$level] $*" | tee -a "$LOG_FILE"
    }

    # Query Prometheus for a metric value
    # Usage: query_metric "metric_name" "label_filters"
    # Returns: numeric value or empty string if query fails
    # See: https://prometheus.io/docs/prometheus/latest/querying/api/
    query_metric() {
      local metric="$1"
      local labels="$2"
      local query="$metric{$labels}"

      # Use PromQL avg_over_time to get average over evaluation period
      local time_range="''${EVALUATION_PERIODS}m"
      local promql="avg_over_time($query[$time_range])"

      # Query Prometheus HTTP API
      # See: https://prometheus.io/docs/prometheus/latest/querying/api/#instant-queries
      local result
      result=$(${pkgs.curl}/bin/curl -s -G \
        --max-time 10 \
        --connect-timeout 5 \
        --data-urlencode "query=$promql" \
        "$METRICS_ENDPOINT/api/v1/query" 2>/dev/null || echo "")

      # Parse JSON response and extract value
      # Expected format: {"status":"success","data":{"resultType":"vector","result":[{"metric":{},"value":[timestamp,value]}]}}
      if [ -n "$result" ]; then
        echo "$result" | ${pkgs.jq}/bin/jq -r '.data.result[0].value[1] // empty' 2>/dev/null || echo ""
      else
        echo ""
      fi
    }

    # Get current number of running instances
    get_instance_count() {
      ${pkgs.systemd}/bin/systemctl list-units "$SERVICE_TEMPLATE*.service" --state=running --no-legend | wc -l
    }

    # Get list of running instance numbers
    get_running_instances() {
      ${pkgs.systemd}/bin/systemctl list-units "$SERVICE_TEMPLATE*.service" --state=running --no-legend | \
        ${pkgs.gawk}/bin/awk '{print $1}' | \
        ${pkgs.gnused}/bin/sed -E "s/^$SERVICE_TEMPLATE([0-9]+)\.service$/\1/" | \
        sort -n
    }

    # Start a new instance
    # Returns: instance number on success, empty on failure
    start_instance() {
      local current_count
      current_count=$(get_instance_count)

      if [ "$current_count" -ge "$MAX_INSTANCES" ]; then
        log "WARN" "Cannot scale up: already at max instances ($MAX_INSTANCES)"
        return 1
      fi

      # Find next available instance number
      local next_num=0
      while ${pkgs.systemd}/bin/systemctl is-active "$SERVICE_TEMPLATE$next_num.service" &>/dev/null; do
        next_num=$((next_num + 1))
      done

      log "INFO" "Scaling up: starting instance $next_num"

      if ${pkgs.systemd}/bin/systemctl start "$SERVICE_TEMPLATE$next_num.service"; then
        log "INFO" "Successfully started instance $next_num"
        echo "$SCALE_UP" > "$STATE_DIR/last_scale_action"
        date +%s > "$STATE_DIR/last_scale_up_time"

        # Send webhook notification if configured
        send_webhook "scale_up" "$next_num" "$current_count" "$((current_count + 1))"

        echo "$next_num"
        return 0
      else
        log "ERROR" "Failed to start instance $next_num"
        return 1
      fi
    }

    # Stop an instance with optional connection draining
    # Args: instance_number
    stop_instance() {
      local instance_num="$1"
      local service_name="$SERVICE_TEMPLATE$instance_num.service"

      if ! ${pkgs.systemd}/bin/systemctl is-active "$service_name" &>/dev/null; then
        log "WARN" "Instance $instance_num is not running, skipping"
        return 1
      fi

      log "INFO" "Scaling down: stopping instance $instance_num"

      # Implement connection draining if enabled
      if [ "$DRAINING_ENABLED" = "true" ]; then
        log "INFO" "Draining connections for instance $instance_num (timeout: ''${DRAINING_TIMEOUT}s)"

        # Mark instance as draining (this would integrate with load balancer)
        # For now, we just wait and check health endpoint
        echo "draining" > "$STATE_DIR/instance_$instance_num.state"

        # Wait for connections to drain
        local elapsed=0
        local check_interval=2
        while [ $elapsed -lt $DRAINING_TIMEOUT ]; do
          # Check if instance still has active connections
          # This queries the health endpoint which should report active connection count
          local active_conns
          active_conns=$(${pkgs.curl}/bin/curl -s \
            --max-time 5 \
            --connect-timeout 2 \
            "http://localhost:$((8080 + instance_num))$HEALTH_CHECK_PATH" 2>/dev/null | \
            ${pkgs.jq}/bin/jq -r '.active_connections // 0' 2>/dev/null || echo "0")

          if [ "$active_conns" -eq 0 ]; then
            log "INFO" "All connections drained for instance $instance_num"
            break
          fi

          log "DEBUG" "Instance $instance_num still has $active_conns active connections, waiting..."
          sleep $check_interval
          elapsed=$((elapsed + check_interval))
        done

        if [ $elapsed -ge $DRAINING_TIMEOUT ]; then
          log "WARN" "Draining timeout reached for instance $instance_num, proceeding with shutdown"
        fi
      fi

      # Stop the instance
      local current_count
      current_count=$(get_instance_count)

      if ${pkgs.systemd}/bin/systemctl stop "$service_name"; then
        log "INFO" "Successfully stopped instance $instance_num"
        echo "$SCALE_DOWN" > "$STATE_DIR/last_scale_action"
        date +%s > "$STATE_DIR/last_scale_down_time"
        rm -f "$STATE_DIR/instance_$instance_num.state"

        # Send webhook notification if configured
        send_webhook "scale_down" "$instance_num" "$current_count" "$((current_count - 1))"

        return 0
      else
        log "ERROR" "Failed to stop instance $instance_num"
        return 1
      fi
    }

    # Send webhook notification for scaling events
    # Args: event_type instance_num old_count new_count
    send_webhook() {
      # Read webhook URL from secret file if configured
      local webhook_url="$WEBHOOK_URL"
      if [ -n "$WEBHOOK_SECRET_FILE" ] && [ -f "$WEBHOOK_SECRET_FILE" ]; then
        webhook_url=$(cat "$WEBHOOK_SECRET_FILE")
      fi

      if [ -z "$webhook_url" ]; then
        return 0
      fi

      local event_type="$1"
      local instance_num="$2"
      local old_count="$3"
      local new_count="$4"

      local payload
      payload=$(${pkgs.jq}/bin/jq -n \
        --arg event "$event_type" \
        --arg instance "$instance_num" \
        --arg old "$old_count" \
        --arg new "$new_count" \
        --arg timestamp "$(date -Iseconds)" \
        '{
          event: $event,
          instance: $instance | tonumber,
          old_count: $old | tonumber,
          new_count: $new | tonumber,
          timestamp: $timestamp
        }')

      ${pkgs.curl}/bin/curl -s -X POST \
        --max-time 5 \
        --connect-timeout 2 \
        -H "Content-Type: application/json" \
        -d "$payload" \
        "$webhook_url" &>/dev/null || log "WARN" "Failed to send webhook notification"
    }

    # Check if we're in cooldown period
    # Args: cooldown_seconds
    # Returns: 0 if not in cooldown, 1 if in cooldown
    check_cooldown() {
      local cooldown="$1"
      local last_action_file="$2"

      if [ ! -f "$last_action_file" ]; then
        return 0
      fi

      local last_time
      last_time=$(cat "$last_action_file")
      local current_time
      current_time=$(date +%s)
      local elapsed=$((current_time - last_time))

      if [ $elapsed -lt $cooldown ]; then
        log "DEBUG" "In cooldown period: $elapsed/$cooldown seconds elapsed"
        return 1
      fi

      return 0
    }

    # Main autoscaling logic
    run_autoscaler() {
      log "INFO" "Starting autoscaler evaluation"

      # Get current instance count
      local current_count
      current_count=$(get_instance_count)
      log "INFO" "Current instance count: $current_count"

      # Query Prometheus metrics
      # Note: These metric names are examples and should match actual Prometheus metrics
      # exposed by the access point instances
      local cpu_usage
      local memory_usage
      local request_rate

      cpu_usage=$(query_metric "ah_cpu_percent" "job=\"agent-harbor\"")
      memory_usage=$(query_metric "ah_memory_percent" "job=\"agent-harbor\"")
      request_rate=$(query_metric "rate(ah_http_requests_total[1m])" "job=\"agent-harbor\"")

      log "DEBUG" "Metrics - CPU: $cpu_usage%, Memory: $memory_usage%, RPS: $request_rate"

      # Check if metrics are available
      if [ -z "$cpu_usage" ] || [ -z "$memory_usage" ] || [ -z "$request_rate" ]; then
        log "WARN" "Unable to retrieve metrics from Prometheus, skipping evaluation"
        return 1
      fi

      # Determine if we should scale up
      local should_scale_up=false
      if [ "$(echo "$cpu_usage >= $SCALE_UP_CPU_THRESHOLD" | ${pkgs.bc}/bin/bc -l)" -eq 1 ] || \
         [ "$(echo "$memory_usage >= $SCALE_UP_MEMORY_THRESHOLD" | ${pkgs.bc}/bin/bc -l)" -eq 1 ] || \
         [ "$(echo "$request_rate >= $SCALE_UP_RPS_THRESHOLD" | ${pkgs.bc}/bin/bc -l)" -eq 1 ]; then
        should_scale_up=true
      fi

      # Determine if we should scale down
      local should_scale_down=false
      if [ "$current_count" -gt "$MIN_INSTANCES" ] && \
         [ "$(echo "$cpu_usage <= $SCALE_DOWN_CPU_THRESHOLD" | ${pkgs.bc}/bin/bc -l)" -eq 1 ] && \
         [ "$(echo "$memory_usage <= $SCALE_DOWN_MEMORY_THRESHOLD" | ${pkgs.bc}/bin/bc -l)" -eq 1 ] && \
         [ "$(echo "$request_rate <= $SCALE_DOWN_RPS_THRESHOLD" | ${pkgs.bc}/bin/bc -l)" -eq 1 ]; then
        should_scale_down=true
      fi

      # Execute scaling decision
      if [ "$should_scale_up" = "true" ]; then
        if check_cooldown "$SCALE_UP_COOLDOWN" "$STATE_DIR/last_scale_up_time"; then
          log "INFO" "Scale-up conditions met (CPU: $cpu_usage%, Memory: $memory_usage%, RPS: $request_rate)"
          start_instance
        else
          log "INFO" "Scale-up triggered but in cooldown period"
        fi
      elif [ "$should_scale_down" = "true" ]; then
        if check_cooldown "$SCALE_DOWN_COOLDOWN" "$STATE_DIR/last_scale_down_time"; then
          log "INFO" "Scale-down conditions met (CPU: $cpu_usage%, Memory: $memory_usage%, RPS: $request_rate)"

          # Find the highest numbered instance to stop (LIFO strategy)
          local instances
          instances=$(get_running_instances)
          local highest_instance
          highest_instance=$(echo "$instances" | tail -n 1)

          if [ -n "$highest_instance" ]; then
            stop_instance "$highest_instance"
          fi
        else
          log "INFO" "Scale-down triggered but in cooldown period"
        fi
      else
        log "DEBUG" "No scaling action needed"
      fi
    }

    # Main loop
    log "INFO" "Agent Harbor Autoscaler Controller started"
    log "INFO" "Configuration: min=$MIN_INSTANCES, max=$MAX_INSTANCES"
    log "INFO" "Scale-up thresholds: CPU=$SCALE_UP_CPU_THRESHOLD%, Memory=$SCALE_UP_MEMORY_THRESHOLD%, RPS=$SCALE_UP_RPS_THRESHOLD"
    log "INFO" "Scale-down thresholds: CPU=$SCALE_DOWN_CPU_THRESHOLD%, Memory=$SCALE_DOWN_MEMORY_THRESHOLD%, RPS=$SCALE_DOWN_RPS_THRESHOLD"
    log "INFO" "Cooldowns: scale-up=$SCALE_UP_COOLDOWN"s", scale-down=$SCALE_DOWN_COOLDOWN"s""
    log "INFO" "Evaluation period: $EVALUATION_PERIODS minutes"

    # Run autoscaler evaluation
    run_autoscaler

    log "INFO" "Autoscaler evaluation completed"
  '';

  # Prometheus alerting rules for scaling events
  # These rules generate alerts when autoscaling events occur
  # See: https://prometheus.io/docs/prometheus/latest/configuration/alerting_rules/
  prometheusRules = pkgs.writeText "ah-autoscaler-rules.yml" ''
    groups:
      - name: agent-harbor-autoscaler
        interval: 60s
        rules:
          # Alert when CPU is consistently high (potential scale-up trigger)
          - alert: AgentHarborHighCPU
            expr: avg(ah_cpu_percent{job="agent-harbor"}) > ${toString cfg.scaling.scaleUpThreshold.cpuPercent}
            for: ${toString (cfg.scaling.evaluationPeriods * 60)}s
            labels:
              severity: warning
              component: autoscaler
            annotations:
              summary: "Agent Harbor CPU usage is high"
              description: "CPU usage is {{ $value }}%, exceeding threshold of ${toString cfg.scaling.scaleUpThreshold.cpuPercent}%"

          # Alert when memory is consistently high
          - alert: AgentHarborHighMemory
            expr: avg(ah_memory_percent{job="agent-harbor"}) > ${toString cfg.scaling.scaleUpThreshold.memoryPercent}
            for: ${toString (cfg.scaling.evaluationPeriods * 60)}s
            labels:
              severity: warning
              component: autoscaler
            annotations:
              summary: "Agent Harbor memory usage is high"
              description: "Memory usage is {{ $value }}%, exceeding threshold of ${toString cfg.scaling.scaleUpThreshold.memoryPercent}%"

          # Alert when request rate is consistently high
          - alert: AgentHarborHighRequestRate
            expr: rate(ah_http_requests_total{job="agent-harbor"}[1m]) > ${toString cfg.scaling.scaleUpThreshold.requestsPerSecond}
            for: ${toString (cfg.scaling.evaluationPeriods * 60)}s
            labels:
              severity: warning
              component: autoscaler
            annotations:
              summary: "Agent Harbor request rate is high"
              description: "Request rate is {{ $value }} req/s, exceeding threshold of ${toString cfg.scaling.scaleUpThreshold.requestsPerSecond} req/s"

          # Alert when at max instances (can't scale up further)
          - alert: AgentHarborMaxInstances
            expr: count(up{job="agent-harbor"} == 1) >= ${toString cfg.instances.max}
            for: 5m
            labels:
              severity: critical
              component: autoscaler
            annotations:
              summary: "Agent Harbor at maximum instances"
              description: "Running {{ $value }} instances (max: ${toString cfg.instances.max}). Consider increasing max_instances or investigating performance issues."

          # Alert when at min instances with high load (can't scale down)
          - alert: AgentHarborMinInstancesHighLoad
            expr: count(up{job="agent-harbor"} == 1) <= ${toString cfg.instances.min} and avg(ah_cpu_percent{job="agent-harbor"}) > 80
            for: 10m
            labels:
              severity: warning
              component: autoscaler
            annotations:
              summary: "Agent Harbor at minimum instances with high load"
              description: "Running {{ $value }} instances (min: ${toString cfg.instances.min}) but CPU usage is high. Consider increasing min_instances."
  '';

in
{
  options.services.agent-harbor.autoscaler = {
    enable = lib.mkEnableOption "Agent Harbor Auto-Scaler";

    metricsEndpoint = lib.mkOption {
      type = lib.types.str;
      default = "http://localhost:9090";
      example = "http://prometheus.example.com:9090";
      description = ''
        Prometheus endpoint URL for querying metrics.

        The autoscaler queries Prometheus for current metrics to make
        scaling decisions. Ensure Prometheus is scraping metrics from
        Agent Harbor access point instances.

        Default: http://localhost:9090 (local Prometheus instance)
      '';
    };

    instances = {
      min = lib.mkOption {
        type = lib.types.ints.positive;
        default = 1;
        description = ''
          Minimum number of instances to maintain.

          The autoscaler will never scale below this number, even if
          load is very low. This ensures availability and handles
          sudden traffic spikes.

          Default: 1 (at least one instance always running)
        '';
      };

      max = lib.mkOption {
        type = lib.types.ints.positive;
        default = 10;
        example = 20;
        description = ''
          Maximum number of instances to scale up to.

          This prevents runaway scaling and limits resource usage.
          Set based on available system resources and capacity planning.

          Default: 10 instances
        '';
      };

      initial = lib.mkOption {
        type = lib.types.ints.positive;
        default = 2;
        description = ''
          Initial number of instances to start on system boot.

          Must be between min and max. This determines the starting
          capacity before autoscaling takes effect.

          Default: 2 instances
        '';
      };
    };

    scaling = {
      scaleUpThreshold = {
        cpuPercent = lib.mkOption {
          type = lib.types.ints.between 1 100;
          default = 80;
          description = ''
            CPU usage percentage threshold for scaling up.

            When average CPU usage across all instances exceeds this
            threshold for the evaluation period, trigger scale-up.

            Default: 80% (scale up when CPU is consistently above 80%)
          '';
        };

        memoryPercent = lib.mkOption {
          type = lib.types.ints.between 1 100;
          default = 85;
          description = ''
            Memory usage percentage threshold for scaling up.

            When average memory usage exceeds this threshold for the
            evaluation period, trigger scale-up.

            Default: 85%
          '';
        };

        requestsPerSecond = lib.mkOption {
          type = lib.types.ints.positive;
          default = 1000;
          example = 5000;
          description = ''
            Request rate threshold (requests per second) for scaling up.

            When request rate exceeds this threshold for the evaluation
            period, trigger scale-up.

            Default: 1000 req/s
          '';
        };
      };

      scaleDownThreshold = {
        cpuPercent = lib.mkOption {
          type = lib.types.ints.between 1 100;
          default = 20;
          description = ''
            CPU usage percentage threshold for scaling down.

            When average CPU usage is below this threshold for the
            evaluation period, consider scaling down. Scale-down also
            requires memory and RPS to be below their thresholds.

            Default: 20% (scale down when CPU is consistently below 20%)
          '';
        };

        memoryPercent = lib.mkOption {
          type = lib.types.ints.between 1 100;
          default = 30;
          description = ''
            Memory usage percentage threshold for scaling down.

            Default: 30%
          '';
        };

        requestsPerSecond = lib.mkOption {
          type = lib.types.ints.positive;
          default = 100;
          example = 500;
          description = ''
            Request rate threshold (requests per second) for scaling down.

            Default: 100 req/s
          '';
        };
      };

      scaleUpCooldown = lib.mkOption {
        type = lib.types.ints.positive;
        default = 60;
        example = 120;
        description = ''
          Cooldown period in seconds after scaling up.

          After a scale-up event, the autoscaler will not scale up again
          for this duration. This prevents rapid successive scale-ups
          and allows new instances to stabilize.

          Default: 60 seconds (1 minute)
        '';
      };

      scaleDownCooldown = lib.mkOption {
        type = lib.types.ints.positive;
        default = 300;
        example = 600;
        description = ''
          Cooldown period in seconds after scaling down.

          After a scale-down event, the autoscaler will not scale down
          again for this duration. This is typically longer than
          scaleUpCooldown to prevent flapping.

          Default: 300 seconds (5 minutes)
        '';
      };

      evaluationPeriods = lib.mkOption {
        type = lib.types.ints.positive;
        default = 3;
        description = ''
          Number of metric collection periods to average before making
          a scaling decision (in minutes).

          Higher values reduce noise but increase reaction time.
          Lower values react faster but may cause unnecessary scaling.

          For example, evaluationPeriods = 3 means the autoscaler will
          average metrics over the last 3 minutes before deciding to scale.

          Default: 3 (average over 3 minutes)
        '';
      };
    };

    draining = {
      enable =
        lib.mkEnableOption ''
          Connection draining before instance termination.

          When enabled, the autoscaler waits for active connections to
          complete before stopping an instance. This ensures graceful
          shutdown without interrupting in-flight requests.
        ''
        // {
          default = true;
        };

      timeout = lib.mkOption {
        type = lib.types.ints.positive;
        default = 30;
        example = 60;
        description = ''
          Maximum time in seconds to wait for connections to drain.

          After this timeout, the instance is forcefully stopped even
          if connections are still active.

          Default: 30 seconds
        '';
      };

      healthCheckPath = lib.mkOption {
        type = lib.types.str;
        default = "/health";
        example = "/healthz";
        description = ''
          Health check endpoint path on access point instances.

          The autoscaler queries this endpoint to check active connection
          count during draining. The endpoint should return JSON with
          an "active_connections" field.

          Default: /health
        '';
      };
    };

    alerting = {
      enable =
        lib.mkEnableOption ''
          Alerting for scaling events.

          When enabled, generates Prometheus alerting rules for scaling
          events (high load, max instances reached, etc.)
        ''
        // {
          default = true;
        };

      webhookUrl = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "https://hooks.slack.com/services/XXX/YYY/ZZZ";
        description = ''
          Optional webhook URL for scaling event notifications.

          When set, the autoscaler sends HTTP POST requests to this URL
          with JSON payload containing scaling event details:
          {
            "event": "scale_up" or "scale_down",
            "instance": instance_number,
            "old_count": previous_instance_count,
            "new_count": new_instance_count,
            "timestamp": ISO8601_timestamp
          }

          Useful for integrating with Slack, Discord, PagerDuty, etc.

          SECURITY WARNING: The URL is stored in the Nix store and may be
          visible to all users. Use webhookSecretFile for URLs containing
          sensitive tokens.

          Default: null (no webhook notifications)
        '';
      };

      webhookSecretFile = lib.mkOption {
        type = lib.types.nullOr lib.types.path;
        default = null;
        example = "/run/secrets/autoscaler-webhook-url";
        description = ''
          Path to file containing webhook URL.

          This file should contain the full webhook URL including any
          authentication tokens. The file must be readable by the
          autoscaler user.

          Using a secret file prevents webhook URLs from being stored
          in the Nix store. If both webhookUrl and webhookSecretFile
          are set, webhookSecretFile takes precedence.

          Default: null (use webhookUrl if set)
        '';
      };

      prometheusRules = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = ''
          Generate Prometheus alerting rules for autoscaling events.

          When true, creates Prometheus alert rules for:
          - High CPU/memory/request rate
          - Max instances reached
          - Min instances with high load

          These rules should be loaded by Prometheus via rule_files
          configuration. The rules file is available at:
            ${prometheusRules}

          Default: true
        '';
      };
    };

    backend = {
      type = lib.mkOption {
        type = lib.types.enum [
          "systemd"
          "docker"
          "libvirt"
          "aws"
          "gcp"
        ];
        default = "systemd";
        description = ''
          Backend type for managing instances.

          - systemd: Use systemd instantiated services (recommended for NixOS)
          - docker: Use Docker containers (future implementation)
          - libvirt: Use libvirt VMs (future implementation)
          - aws: Use AWS EC2 Auto Scaling (future implementation)
          - gcp: Use GCP Instance Groups (future implementation)

          Default: systemd (NixOS-native implementation)

          Note: Only systemd backend is currently implemented. Other
          backends are reserved for future extensibility.
        '';
      };

      serviceTemplate = lib.mkOption {
        type = lib.types.str;
        default = "ah-access-point@";
        example = "agent-harbor-api@";
        description = ''
          Systemd service template name (without instance specifier).

          The autoscaler will start/stop services using this template:
          - Start: systemctl start ''${serviceTemplate}N.service
          - Stop: systemctl stop ''${serviceTemplate}N.service

          Where N is the instance number (0, 1, 2, ...).

          The service template must be configured separately with a
          systemd service file that supports instantiation.

          Default: ah-access-point@ (matches ah-access-point module)
        '';
      };

      cloudConfig = lib.mkOption {
        type = lib.types.attrs;
        default = { };
        example = {
          region = "us-west-2";
          instanceType = "t3.medium";
          amiId = "ami-xxxxx";
        };
        description = ''
          Configuration for cloud backends (AWS, GCP, etc.)

          This is a placeholder for future cloud provider integration.
          Not used with systemd backend.

          Default: {} (empty)
        '';
      };
    };

    checkInterval = lib.mkOption {
      type = lib.types.ints.positive;
      default = 60;
      example = 30;
      description = ''
        Interval in seconds between autoscaler evaluations.

        The autoscaler controller runs periodically at this interval,
        querying metrics and making scaling decisions.

        Default: 60 seconds (1 minute)

        Note: This is implemented via a systemd timer.
      '';
    };

    user = lib.mkOption {
      type = lib.types.str;
      default = "agent-harbor-autoscaler";
      description = ''
        System user to run the autoscaler controller as.

        Must have permissions to start/stop systemd services.
        The default user is a dedicated system user with minimal
        privileges, granted via polkit rules for managing only
        the target service instances.

        Default: agent-harbor-autoscaler (dedicated system user)
      '';
    };

    group = lib.mkOption {
      type = lib.types.str;
      default = "agent-harbor-autoscaler";
      description = ''
        System group for the autoscaler controller user.

        Default: agent-harbor-autoscaler
      '';
    };
  };

  config = lib.mkIf cfg.enable {
    # Create dedicated autoscaler user and group
    users.users.agent-harbor-autoscaler = lib.mkIf (cfg.user == "agent-harbor-autoscaler") {
      isSystemUser = true;
      group = "agent-harbor-autoscaler";
      description = "Agent Harbor Autoscaler service user";
    };

    users.groups.agent-harbor-autoscaler = lib.mkIf (cfg.user == "agent-harbor-autoscaler") { };

    # Polkit rules to allow autoscaler user to manage service instances
    # This enables non-root operation by granting specific systemd privileges
    # See: https://www.freedesktop.org/software/polkit/docs/latest/polkit.8.html
    security.polkit.extraConfig = lib.mkIf (cfg.user != "root") ''
      polkit.addRule(function(action, subject) {
        if (action.id == "org.freedesktop.systemd1.manage-units" &&
            subject.user == "${cfg.user}") {
          // Allow managing only the configured service template instances
          // Match pattern: serviceTemplate + number + .service
          // Example: ah-access-point@0.service, ah-access-point@1.service, etc.
          var unit = action.lookup("unit");
          if (unit && unit.match(/^${lib.escapeRegex cfg.backend.serviceTemplate}[0-9]+\.service$/)) {
            return polkit.Result.YES;
          }
        }
        return polkit.Result.NOT_HANDLED;
      });
    '';

    # Assertions for configuration validation
    assertions = [
      {
        assertion = cfg.instances.min <= cfg.instances.max;
        message = ''
          Autoscaler min instances (${toString cfg.instances.min}) must be
          less than or equal to max instances (${toString cfg.instances.max}).
        '';
      }
      {
        assertion =
          cfg.instances.initial >= cfg.instances.min && cfg.instances.initial <= cfg.instances.max;
        message = ''
          Autoscaler initial instances (${toString cfg.instances.initial}) must be
          between min (${toString cfg.instances.min}) and max (${toString cfg.instances.max}).
        '';
      }
      {
        assertion = cfg.scaling.scaleDownThreshold.cpuPercent < cfg.scaling.scaleUpThreshold.cpuPercent;
        message = ''
          Scale-down CPU threshold (${toString cfg.scaling.scaleDownThreshold.cpuPercent}%)
          must be less than scale-up threshold (${toString cfg.scaling.scaleUpThreshold.cpuPercent}%).
        '';
      }
      {
        assertion =
          cfg.scaling.scaleDownThreshold.memoryPercent < cfg.scaling.scaleUpThreshold.memoryPercent;
        message = ''
          Scale-down memory threshold (${toString cfg.scaling.scaleDownThreshold.memoryPercent}%)
          must be less than scale-up threshold (${toString cfg.scaling.scaleUpThreshold.memoryPercent}%).
        '';
      }
      {
        assertion =
          cfg.scaling.scaleDownThreshold.requestsPerSecond < cfg.scaling.scaleUpThreshold.requestsPerSecond;
        message = ''
          Scale-down request rate threshold (${toString cfg.scaling.scaleDownThreshold.requestsPerSecond})
          must be less than scale-up threshold (${toString cfg.scaling.scaleUpThreshold.requestsPerSecond}).
        '';
      }
      {
        assertion = cfg.backend.type == "systemd";
        message = ''
          Only systemd backend is currently implemented.
          Set backend.type = "systemd".
        '';
      }
    ];

    # State directories for autoscaler
    systemd.tmpfiles.rules = [
      "d /var/lib/agent-harbor/autoscaler 0750 ${cfg.user} ${cfg.group} -"
      "d /var/log/agent-harbor 0750 ${cfg.user} ${cfg.group} -"
    ];

    # Systemd services configuration
    systemd.services = {
      # Autoscaler controller service
      agent-harbor-autoscaler = {
        description = "Agent Harbor Auto-Scaler Controller";
        documentation = [ "https://github.com/blocksense-network/agent-harbor" ];

        # Start after Prometheus is available (if running locally)
        after = [ "network-online.target" ];
        wants = [ "network-online.target" ];

        # Don't start automatically - use timer instead
        # This prevents the service from running continuously
        wantedBy = [ ];

        serviceConfig = {
          Type = "oneshot";
          User = cfg.user;
          Group = cfg.group;

          # Command to run
          ExecStart = controllerScript;

          # Working directory
          WorkingDirectory = "/var/lib/agent-harbor/autoscaler";

          # Logging
          StandardOutput = "journal";
          StandardError = "journal";
          SyslogIdentifier = "agent-harbor-autoscaler";

          # Restart policy for oneshot service (don't restart)
          Restart = "no";

          # Security hardening
          # See: https://www.freedesktop.org/software/systemd/man/systemd.exec.html
          NoNewPrivileges = true;
          PrivateTmp = true;
          ProtectSystem = "strict";
          ProtectHome = true;
          ReadWritePaths = [
            "/var/lib/agent-harbor"
            "/var/log/agent-harbor"
          ];

          # Additional hardening directives (M11-SEC security review)
          ProtectKernelTunables = true;
          ProtectKernelModules = true;
          ProtectControlGroups = true;
          RestrictNamespaces = true;
          RestrictRealtime = true;
          MemoryDenyWriteExecute = true;
          LockPersonality = true;

          # Timeout for draining connections
          TimeoutStopSec = "${toString (cfg.draining.timeout + 30)}s";
        };
      };
    };

    # Systemd timer for periodic autoscaler execution
    systemd.timers.agent-harbor-autoscaler = {
      description = "Timer for Agent Harbor Auto-Scaler";
      wantedBy = [ "timers.target" ];

      timerConfig = {
        # Run every checkInterval seconds
        OnBootSec = "30s"; # Wait 30 seconds after boot before first run
        OnUnitActiveSec = "${toString cfg.checkInterval}s";
        Unit = "agent-harbor-autoscaler.service";
        Persistent = true; # Catch up if system was down
      };
    };

    # Prometheus alerting rules (if enabled)
    # Note: This file needs to be loaded by Prometheus via rule_files configuration
    # Example Prometheus config:
    #   rule_files:
    #     - /etc/prometheus/rules/ah-autoscaler-rules.yml
    #
    # Users should either:
    # 1. Symlink ${prometheusRules} to Prometheus rules directory
    # 2. Configure Prometheus rule_files to include this file
    # 3. Use NixOS Prometheus module to automatically load rules
    environment.etc."prometheus/rules/ah-autoscaler-rules.yml" = lib.mkIf cfg.alerting.prometheusRules {
      source = prometheusRules;
      mode = "0644";
    };

    # Log rotation for autoscaler logs
    services.logrotate = lib.mkIf (lib.hasAttr "logrotate" config.services) {
      settings = {
        "/var/log/agent-harbor/autoscaler.log" = {
          rotate = 7;
          daily = true;
          compress = true;
          delaycompress = true;
          missingok = true;
          notifempty = true;
          create = "0640 ${cfg.user} ${cfg.group}";
        };
      };
    };
  };
}
