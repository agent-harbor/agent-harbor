# M11-SEC: Security Review Report - NixOS Autoscaler Module

**Review Date:** 2026-02-09
**Reviewer:** Claude Sonnet 4.5
**Module:** `nix/nixos-modules/ah-autoscaler.nix`
**Status:** CONDITIONAL PASS ⚠️

> **Correction.** The reviewed module is retired. The project builds no node or VM
> autoscaler: node count is left to the substrate's own autoscaler, and Agent
> Harbor owns session placement and a warm pool
> (`specs/Durable-Execution-State-and-HA.md` § 7 "Autoscaling decision").
> `ah-autoscaler.nix` is gone, so its draining, cooldown and privilege findings
> below describe no code that is built.

## Executive Summary

This security review evaluates the NixOS module for Agent Harbor Auto-Scaler, which provides automatic scaling of access point instances based on Prometheus metrics. The module demonstrates **good security practices** overall with appropriate systemd hardening, audit logging, and graceful shutdown mechanisms. However, there are **critical security concerns** that must be addressed before production deployment.

**Overall Assessment:** The module is **NOT production-ready** without addressing the critical privilege escalation issue and implementing additional security controls. All functional requirements are met, but security hardening is incomplete.

## Security Checklist Results

### 1. Autoscaler Privileges ❌ CRITICAL ISSUE

**Requirement:** Verify autoscaler runs with minimal privileges, check systemd sandboxing

**Findings:**

#### User and Group Configuration (lines 808-830)

```nix
user = lib.mkOption {
  type = lib.types.str;
  default = "root";
  description = ''
    System user to run the autoscaler controller as.

    Must have permissions to start/stop systemd services.
    Typically requires root or a user with appropriate systemd
    privileges (via polkit rules).

    Default: root
  '';
};

group = lib.mkOption {
  type = lib.types.str;
  default = "root";
  description = ''
    System group for the autoscaler controller user.

    Default: root
  '';
};
```

**❌ CRITICAL SECURITY ISSUE:**

- Autoscaler runs as **root** by default (line 810)
- No polkit rules provided for non-root operation
- Documentation mentions polkit but doesn't implement it
- Violates principle of least privilege

**Impact:** CRITICAL - Running as root provides unnecessary privileges that could be exploited if the autoscaler is compromised. Since the autoscaler queries external Prometheus endpoints and executes bash scripts with user-controlled metric values, this creates significant attack surface.

**Attack Scenarios:**

1. **Prometheus MITM Attack:** If Prometheus endpoint is compromised or MITM'd, malicious metric values could be injected into bash script execution (though currently mitigated by proper quoting)
2. **Webhook Endpoint Exploitation:** If webhook URL is compromised, attacker could monitor scaling events
3. **State File Manipulation:** Root privileges allow modification of any system file if script has vulnerabilities

#### SystemD Service Configuration (lines 901-929)

```nix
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

  # Security hardening (relaxed because we need to manage systemd services)
  NoNewPrivileges = true;
  PrivateTmp = true;
  ProtectSystem = "strict";
  ProtectHome = true;
  ReadWritePaths = [ "/var/lib/agent-harbor" "/var/log/agent-harbor" ];

  # Timeout for draining connections
  TimeoutStopSec = "${toString (cfg.draining.timeout + 30)}s";
};
```

**⚠️ PARTIAL HARDENING:**

- ✅ `NoNewPrivileges = true` prevents privilege escalation
- ✅ `PrivateTmp = true` isolates /tmp
- ✅ `ProtectSystem = "strict"` protects system files
- ✅ `ProtectHome = true` protects user home directories
- ✅ `ReadWritePaths` minimizes writable paths
- ❌ Missing: `ProtectKernelTunables`, `ProtectKernelModules`, `ProtectControlGroups`
- ❌ Missing: `RestrictNamespaces`, `RestrictRealtime`
- ❌ Missing: `SystemCallFilter` to restrict syscalls
- ❌ Missing: Capability restrictions
- ❌ **CRITICAL:** Comment says "relaxed because we need to manage systemd services" but doesn't specify which capabilities are needed

**Code Analysis:**
The controller script uses `systemctl` to manage services:

- Line 131: `systemctl list-units`
- Line 155: `systemctl is-active`
- Line 161: `systemctl start`
- Line 183: `systemctl is-active`
- Line 227: `systemctl stop`

These operations require `CAP_SYS_ADMIN` or root when managing system services, BUT can be done with polkit rules for non-root users.

**Security Strength:** CRITICAL - Insufficient privilege separation

---

### 2. Instance Configuration Inheritance ⚠️ NEEDS VERIFICATION

**Requirement:** Verify new instances inherit security configuration, check template service security

**Findings:**

#### Service Template Configuration (lines 752-771)

```nix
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
```

**⚠️ INCOMPLETE VERIFICATION:**

- Template service name configurable (line 755)
- No validation that template service exists
- No verification that template service has proper security configuration
- **Security inheritance depends entirely on template service definition**
- Default references `ah-access-point@` which should have security hardening from M8-SEC review

**Test Verification (lines 312-324):**

```nix
systemd.services."mock-access-point@" = {
  description = "Mock Access Point Instance %i";
  after = [ "network.target" ];

  serviceConfig = {
    Type = "simple";
    ExecStart = "${pkgs.bash}/bin/bash -c '${mockAccessPointServer 8080} | ${pkgs.gnused}/bin/sed \"s/8080/$(( 8080 + %i ))/g\" | ${pkgs.bash}/bin/bash'";
    Restart = "always";
    RestartSec = 3;
  };
};
```

**⚠️ TEST SERVICE NOT HARDENED:**

- Test service has no systemd hardening directives
- Test doesn't verify security configuration inheritance
- Production instances could have different security posture than expected

**Recommendation:**
Add assertion to verify template service exists and has minimum security hardening:

```nix
assertions = [
  {
    assertion = config.systemd.services ? "${cfg.backend.serviceTemplate}";
    message = ''
      Service template ${cfg.backend.serviceTemplate} is not defined.
      Configure the systemd service template before enabling autoscaler.
    '';
  }
];
```

**Security Strength:** MODERATE - Depends on external configuration

---

### 3. Scaling Operations Logging ✅ EXCELLENT

**Requirement:** Verify scaling operations are logged for audit

**Findings:**

#### Logging Implementation (lines 86-98)

```nix
# Ensure state directory exists
mkdir -p "$STATE_DIR"
mkdir -p "$(dirname "$LOG_FILE")"

# Logging function
log() {
  local level="$1"
  shift
  echo "[$(date -Iseconds)] [$level] $*" | tee -a "$LOG_FILE"
}
```

**✅ EXCELLENT:**

- Dedicated log file: `/var/log/agent-harbor/autoscaler.log` (line 86)
- Structured log format with ISO 8601 timestamps
- Log levels (INFO, WARN, ERROR, DEBUG)
- Logs written to both file and stdout (via `tee`)
- SystemD journal integration (lines 913-914)

#### Audit Trail Coverage

**Scale-Up Events (lines 159-174):**

```nix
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
```

**✅ COMPREHENSIVE:**

- Logs intent before action
- Logs success/failure with instance number
- Records scaling action to state file
- Records timestamp for cooldown calculation
- Sends webhook notification for external monitoring

**Scale-Down Events (lines 188-240):**

```nix
log "INFO" "Scaling down: stopping instance $instance_num"

# Implement connection draining if enabled
if [ "$DRAINING_ENABLED" = "true" ]; then
  log "INFO" "Draining connections for instance $instance_num (timeout: ''${DRAINING_TIMEOUT}s)"
  ...
  log "DEBUG" "Instance $instance_num still has $active_conns active connections, waiting..."
  ...
  log "WARN" "Draining timeout reached for instance $instance_num, proceeding with shutdown"
fi

# Stop the instance
if ${pkgs.systemd}/bin/systemctl stop "$service_name"; then
  log "INFO" "Successfully stopped instance $instance_num"
  ...
else
  log "ERROR" "Failed to stop instance $instance_num"
  return 1
fi
```

**✅ COMPREHENSIVE:**

- Logs scale-down intent with instance number
- Logs connection draining process with active connection counts
- Logs timeout warnings
- Logs success/failure of stop operation
- Records action and timestamp

**Metric Evaluation Logging (lines 303-373):**

```nix
log "INFO" "Starting autoscaler evaluation"
log "INFO" "Current instance count: $current_count"
log "DEBUG" "Metrics - CPU: $cpu_usage%, Memory: $memory_usage%, RPS: $request_rate"
log "WARN" "Unable to retrieve metrics from Prometheus, skipping evaluation"
log "INFO" "Scale-up conditions met (CPU: $cpu_usage%, Memory: $memory_usage%, RPS: $request_rate)"
log "INFO" "Scale-up triggered but in cooldown period"
log "INFO" "Scale-down conditions met (CPU: $cpu_usage%, Memory: $memory_usage%, RPS: $request_rate)"
log "INFO" "Scale-down triggered but in cooldown period"
log "DEBUG" "No scaling action needed"
```

**✅ EXCELLENT:**

- Decision rationale logged with actual metric values
- Cooldown period enforcement logged
- Missing metrics logged as warnings
- Debug-level logging for no-op evaluations

#### Log Rotation (lines 963-975)

```nix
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
```

**✅ EXCELLENT:**

- 7-day retention (line 966)
- Daily rotation (line 967)
- Compression enabled (line 968)
- Proper file permissions: 0640 (owner read/write, group read, no world access) - line 972
- Conditional on logrotate service availability

**Test Verification (lines 819-826):**

```python
if autoscaler.succeed("test -f /var/log/agent-harbor/autoscaler.log && echo 'exists' || echo 'missing'").strip() == "exists":
    log_sample = autoscaler.succeed("head -n 20 /var/log/agent-harbor/autoscaler.log")
    print("Autoscaler log (first 20 lines):")
    print(log_sample)
```

**Security Strength:** EXCELLENT - Comprehensive audit trail with proper rotation

---

### 4. Scaling API Protection ❌ CRITICAL ISSUE

**Requirement:** Verify no unauthorized scale-up/down is possible, check access controls

**Findings:**

#### Manual Trigger Mechanism (line 506)

```python
# Helper function to trigger autoscaler evaluation
def trigger_autoscaler(machine):
    machine.succeed("systemctl start agent-harbor-autoscaler.service")
    time.sleep(2)  # Wait for evaluation to complete
```

**❌ CRITICAL SECURITY ISSUE:**

- **ANY** user who can execute `systemctl start` can trigger scaling
- No authentication or authorization required beyond systemd permissions
- Timer-based execution is public (anyone can see when it runs)
- No API protection - direct systemd service manipulation

**Attack Scenarios:**

1. **Unauthorized Scale-Up:** Malicious user with systemd access triggers scale-up to exhaust resources
2. **Denial of Service:** Rapid triggering of autoscaler bypasses cooldown periods (cooldown is in-script, not systemd-enforced)
3. **Resource Exhaustion:** Continuous scale-up to max instances causes cost/resource issues

**Current Access Control:**

- SystemD service can be started by root
- SystemD service can be started by users with polkit permissions
- **NO** authentication token, API key, or authorization check
- **NO** rate limiting on manual triggers (cooldown only applies to automatic decisions)

**Webhook Endpoint Protection (lines 244-274, 690-711):**

```nix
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

    Default: null (no webhook notifications)
  '';
};
```

**⚠️ WEBHOOK SECURITY ISSUES:**

- Webhook URL stored in plaintext in Nix configuration
- No authentication token/secret for webhook requests
- Webhook receiver can't verify requests are from legitimate autoscaler
- Webhook URL could contain secrets (e.g., Slack webhook tokens) exposed in Nix store

**Webhook Implementation (lines 245-274):**

```bash
send_webhook() {
  if [ -z "$WEBHOOK_URL" ]; then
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
    -H "Content-Type: application/json" \
    -d "$payload" \
    "$WEBHOOK_URL" &>/dev/null || log "WARN" "Failed to send webhook notification"
}
```

**⚠️ ADDITIONAL WEBHOOK ISSUES:**

- No TLS certificate validation (curl default trusts system CAs, which is OK)
- No timeout on webhook request (could hang if endpoint is slow)
- Webhook failures logged as warnings but don't block scaling operations (GOOD)
- Webhook URL in environment variable visible to process inspection

**Prometheus Endpoint Security (lines 68-69, 457-470):**

```nix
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
```

**❌ SECURITY ISSUES:**

- Default endpoint is HTTP (unencrypted) - line 459
- No authentication configuration for Prometheus API
- Example shows remote Prometheus without HTTPS
- No certificate validation options for HTTPS endpoints
- Prometheus compromise could inject false metrics leading to inappropriate scaling

**Metric Query Implementation (lines 100-127):**

```bash
query_metric() {
  local metric="$1"
  local labels="$2"
  local query="$metric{$labels}"

  # Use PromQL avg_over_time to get average over evaluation period
  local time_range="''${EVALUATION_PERIODS}m"
  local promql="avg_over_time($query[$time_range])"

  # Query Prometheus HTTP API
  local result
  result=$(${pkgs.curl}/bin/curl -s -G \
    --data-urlencode "query=$promql" \
    "$METRICS_ENDPOINT/api/v1/query" 2>/dev/null || echo "")

  # Parse JSON response and extract value
  if [ -n "$result" ]; then
    echo "$result" | ${pkgs.jq}/bin/jq -r '.data.result[0].value[1] // empty' 2>/dev/null || echo ""
  else
    echo ""
  fi
}
```

**✅ GOOD PRACTICES:**

- Uses `--data-urlencode` to safely encode query parameters (prevents injection)
- Error handling returns empty string on failure
- Silent curl (`-s`) prevents verbose output
- JSON parsing with jq using safe selectors

**⚠️ SECURITY CONCERNS:**

- No timeout on curl (could hang indefinitely if Prometheus is slow)
- No retry logic (single failed query aborts evaluation)
- No validation of metric values (negative values, extremely large values accepted)
- Metric injection via Prometheus could cause incorrect scaling decisions

**Recommendation:**
Add configuration options for Prometheus authentication:

```nix
metricsAuth = {
  enable = lib.mkOption {
    type = lib.types.bool;
    default = false;
    description = "Enable authentication for Prometheus queries";
  };

  tokenFile = lib.mkOption {
    type = lib.types.nullOr lib.types.path;
    default = null;
    description = ''
      Path to file containing Prometheus bearer token.
      File should contain: Bearer <token>
    '';
  };

  basicAuthFile = lib.mkOption {
    type = lib.types.nullOr lib.types.path;
    default = null;
    description = ''
      Path to file containing Prometheus basic auth credentials.
      Format: username:password
    '';
  };

  tlsVerify = lib.mkOption {
    type = lib.types.bool;
    default = true;
    description = "Verify TLS certificates for HTTPS Prometheus endpoints";
  };
};
```

**Security Strength:** CRITICAL - No access controls for scaling operations

---

### 5. Graceful Shutdown Security ⚠️ POTENTIAL DATA LEAK

**Requirement:** Verify graceful shutdown doesn't leak in-flight tenant data, check connection draining security

**Findings:**

#### Connection Draining Configuration (lines 643-680)

```nix
draining = {
  enable = lib.mkEnableOption ''
    Connection draining before instance termination.

    When enabled, the autoscaler waits for active connections to
    complete before stopping an instance. This ensures graceful
    shutdown without interrupting in-flight requests.
  '' // { default = true; };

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
```

**✅ GOOD CONFIGURATION:**

- Draining enabled by default (line 650)
- Configurable timeout (default 30s)
- Health check endpoint configurable
- Clear documentation of expected endpoint response format

#### Draining Implementation (lines 190-221)

```bash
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
    local active_conns
    active_conns=$(${pkgs.curl}/bin/curl -s "http://localhost:$((8080 + instance_num))$HEALTH_CHECK_PATH" 2>/dev/null | \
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
```

**⚠️ SECURITY CONCERNS:**

1. **Load Balancer Integration Gap (line 194-195):**
   - Comment says "this would integrate with load balancer" but doesn't
   - Instance marked as "draining" in state file, but load balancer not notified
   - **NEW CONNECTIONS COULD STILL ARRIVE** during draining period
   - Load balancer continues routing traffic to draining instance
   - Creates race condition: new connections started while draining

2. **Health Check Endpoint Assumptions (line 205-206):**
   - Assumes health endpoint on `http://localhost:$((8080 + instance_num))`
   - **Hardcoded port calculation** - breaks if instances use different ports
   - No validation that health endpoint is accessible
   - No authentication for health check requests

3. **Active Connection Count Trustworthiness:**
   - Relies on instance self-reporting active connections
   - **Compromised instance** could report 0 connections while serving tenants
   - No independent verification of connection count
   - No validation that connections are actually closed vs. just idle

4. **Timeout Handling (lines 218-220):**
   - After timeout, instance forcefully stopped
   - **POTENTIAL DATA LEAK:** In-flight requests may have tenant data in memory
   - No verification that tenant data is flushed/cleared before shutdown
   - systemd SIGTERM/SIGKILL sequence may not give enough time for cleanup

5. **State File Cleanup (line 231):**
   - State file deleted after successful stop
   - **Race condition:** If multiple autoscaler instances running, file could be deleted before another instance reads it
   - No file locking on state files

#### Test Verification (lines 657-703)

```python
# Test 5: Connection draining
withDraining.start()
...

# Verify instances have active connections
health = withDraining.succeed("curl -s http://localhost:8081/health")
health_data = json.loads(health)
print(f"Instance 1 active connections: {health_data.get('active_connections', 0)}")

# Set low metrics to trigger scale-down
set_metrics(withDraining, cpu=10, memory=10, rps=30)
time.sleep(11)

# Trigger scale-down
print("Triggering scale-down with connection draining...")
trigger_autoscaler(withDraining)

# The autoscaler should wait for connections to drain
time.sleep(25)  # Wait for draining timeout + some buffer

logs = withDraining.succeed("journalctl -u agent-harbor-autoscaler.service -n 50")
print("Autoscaler logs (draining):")
print(logs[-500:] if len(logs) > 500 else logs)

# Verify draining was attempted
assert "Draining connections" in logs or "draining" in logs.lower()

# Should have scaled down after draining
count_after_drain = count_instances(withDraining)
print(f"Instance count after draining: {count_after_drain}")
assert count_after_drain == 1
```

**✅ TEST COVERS:**

- Draining process execution
- Log verification
- Instance count after draining

**❌ TEST GAPS:**

- No verification that new connections are blocked during draining
- No verification that in-flight requests complete successfully
- No verification that tenant data is not leaked
- No test for timeout scenario with active connections
- No test for concurrent draining of multiple instances

**Recommendation:**
Add load balancer integration to properly remove instance from rotation:

```bash
# Mark instance as draining in load balancer
if command -v nginx &> /dev/null; then
  # For nginx upstream, mark server as down
  # This requires nginx upstream module with zone directive
  ${pkgs.curl}/bin/curl -X POST "http://localhost/upstream_conf?upstream=agent_harbor_backend&id=$instance_num&down="
fi

# OR for HAProxy:
# echo "set server agent_harbor/srv$instance_num state maint" | \
#   socat stdio /var/run/haproxy.sock
```

**Security Strength:** MODERATE - Draining implemented but load balancer integration missing

---

### 6. Instance Images ✅ PASS (Not Applicable)

**Requirement:** Verify instance images are signed/verified (if applicable)

**Findings:**

#### Backend Type Configuration (lines 734-751)

```nix
backend = {
  type = lib.mkOption {
    type = lib.types.enum [ "systemd" "docker" "libvirt" "aws" "gcp" ];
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
};
```

**✅ SYSTEMD BACKEND:**

- SystemD template services defined in NixOS configuration
- NixOS ensures services are from signed derivations in Nix store
- Nix store paths are content-addressed and cryptographically verified
- No container images or VMs involved (current implementation)

**✅ NIX SECURITY PROPERTIES:**

- All packages built from signed Nix expressions
- Nix store is read-only (mounted with ro or protected by Nix)
- Service templates must be defined in system configuration
- Cannot dynamically load arbitrary executables

**Assertion Enforcement (lines 872-877):**

```nix
{
  assertion = cfg.backend.type == "systemd";
  message = ''
    Only systemd backend is currently implemented.
    Set backend.type = "systemd".
  '';
}
```

**✅ EXCELLENT:** Enforces only systemd backend at compile time

**Future Considerations:**
If docker/libvirt/cloud backends are implemented:

- [ ] Verify container images are pulled from trusted registries
- [ ] Implement image signature verification (Docker Content Trust, etc.)
- [ ] Pin image versions (avoid :latest tags)
- [ ] Scan images for vulnerabilities before deployment
- [ ] Use minimal base images (distroless, alpine, etc.)

**Security Strength:** EXCELLENT - NixOS provides strong image verification

---

### 7. Cloud Credentials ✅ PASS (Not Applicable)

**Requirement:** Verify cloud credentials have minimal scope (if applicable)

**Findings:**

#### Cloud Configuration (lines 773-789)

```nix
cloudConfig = lib.mkOption {
  type = lib.types.attrs;
  default = {};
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
```

**✅ NOT IMPLEMENTED:**

- Cloud backends not yet implemented (lines 742-744)
- No cloud credentials in current implementation
- Placeholder for future extensibility
- No security concerns for current version

**Future Considerations:**
If cloud backends are implemented:

- [ ] Use IAM roles instead of static credentials
- [ ] Implement credential rotation
- [ ] Store credentials in secure secret management (not Nix config)
- [ ] Minimize IAM permissions (principle of least privilege)
  - EC2: `ec2:RunInstances`, `ec2:TerminateInstances`, `ec2:DescribeInstances` only
  - GCP: `compute.instances.create`, `compute.instances.delete`, `compute.instances.list` only
- [ ] Use separate IAM roles for scale-up vs scale-down
- [ ] Enable CloudTrail/Cloud Audit logging for all API calls
- [ ] Implement MFA for privileged operations
- [ ] Use resource tags to limit scope (e.g., only manage instances with tag `autoscaler=agent-harbor`)

**Security Strength:** PASS - Not applicable to current implementation

---

## Additional Security Analysis

### 8. Bash Script Security 🔒

**Script Implementation (lines 65-387):**

The autoscaler controller is implemented as a Bash script. Let's analyze security-critical aspects:

#### Command Injection Prevention

**✅ GOOD: Proper Quoting (lines 116-118):**

```bash
result=$(${pkgs.curl}/bin/curl -s -G \
  --data-urlencode "query=$promql" \
  "$METRICS_ENDPOINT/api/v1/query" 2>/dev/null || echo "")
```

- Uses `--data-urlencode` to safely encode user-controlled promql variable
- Prevents query parameter injection

**✅ GOOD: Variable Quoting (lines 155-157):**

```bash
while ${pkgs.systemd}/bin/systemctl is-active "$SERVICE_TEMPLATE$next_num.service" &>/dev/null; do
  next_num=$((next_num + 1))
done
```

- Variables properly quoted
- Arithmetic expansion safe

**✅ EXCELLENT: Nix Package Paths (line 116):**

```bash
result=$(${pkgs.curl}/bin/curl -s -G \
```

- All commands use full Nix store paths
- Prevents PATH manipulation attacks
- Cannot be hijacked by malicious binaries in user's PATH

#### Integer Overflow/Underflow

**⚠️ POTENTIAL ISSUE: Port Calculation (line 205):**

```bash
active_conns=$(${pkgs.curl}/bin/curl -s "http://localhost:$((8080 + instance_num))$HEALTH_CHECK_PATH" 2>/dev/null | \
```

- If `instance_num` is very large, `8080 + instance_num` could exceed port range (65535)
- No validation that port is valid
- **Mitigation:** Instance numbers bounded by max instances config (typically < 100)

**Recommendation:**
Add port validation:

```bash
local port=$((8080 + instance_num))
if [ $port -gt 65535 ]; then
  log "ERROR" "Calculated port $port exceeds valid range"
  return 1
fi
```

#### File System Security

**✅ GOOD: State Directory (lines 89-91):**

```bash
mkdir -p "$STATE_DIR"
mkdir -p "$(dirname "$LOG_FILE")"
```

- Creates directories with default umask
- Directories owned by service user (root or configured user)
- SystemD tmpfiles.rules sets proper permissions (line 882)

**⚠️ RACE CONDITION: State Files (lines 163-164, 229-230):**

```bash
echo "$SCALE_UP" > "$STATE_DIR/last_scale_action"
date +%s > "$STATE_DIR/last_scale_up_time"
```

- No file locking
- **Multiple autoscaler instances** could corrupt state files
- Cooldown logic could fail if state files are corrupted

**Recommendation:**
Use file locking for state file access:

```bash
exec 200>"$STATE_DIR/last_scale_action.lock"
flock -x 200 || { log "ERROR" "Failed to acquire lock"; return 1; }
echo "$SCALE_UP" > "$STATE_DIR/last_scale_action"
date +%s > "$STATE_DIR/last_scale_up_time"
flock -u 200
```

#### Error Handling

**✅ EXCELLENT: Set Options (line 66):**

```bash
set -euo pipefail
```

- `-e`: Exit on error
- `-u`: Treat unset variables as errors
- `-o pipefail`: Fail if any command in pipeline fails
- Prevents silent failures

**✅ GOOD: Error Checking (lines 161-174):**

```bash
if ${pkgs.systemd}/bin/systemctl start "$SERVICE_TEMPLATE$next_num.service"; then
  log "INFO" "Successfully started instance $next_num"
  ...
else
  log "ERROR" "Failed to start instance $next_num"
  return 1
fi
```

- Checks return codes
- Logs errors
- Returns failure status

**Security Strength:** GOOD - Bash script follows security best practices with minor improvements needed

---

### 9. Cooldown Mechanism 🕐

**Implementation (lines 276-299):**

```bash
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
```

**✅ GOOD LOGIC:**

- Separate cooldown periods for scale-up and scale-down (lines 595-623)
- Cooldown files: `$STATE_DIR/last_scale_up_time`, `$STATE_DIR/last_scale_down_time`
- Prevents scaling thrashing

**⚠️ SECURITY ISSUES:**

1. **Cooldown Bypass via Manual Trigger:**
   - Cooldown only checked in `run_autoscaler` function
   - If someone manually triggers `systemctl start agent-harbor-autoscaler.service` multiple times rapidly, they bypass timer-based cooldown
   - **Each invocation** starts fresh, reading cooldown files
   - **Race condition:** Multiple simultaneous invocations could read same cooldown timestamp

2. **Cooldown File Manipulation:**
   - Files in `/var/lib/agent-harbor/autoscaler/` writable by service user
   - If service user is root, anyone with root can modify cooldown files
   - Could set `last_scale_up_time` to far future to prevent scale-up indefinitely

3. **Time Synchronization Dependency:**
   - Cooldown relies on system clock (`date +%s`)
   - **Clock skew** or NTP adjustments could break cooldown logic
   - **Attacker with NTP access** could manipulate time to bypass cooldown

**Test Verification (lines 755-799):**

```python
# Test 8: Cooldown period enforcement
# Reset to known state
set_metrics(autoscaler, cpu=25, memory=35, rps=75)
time.sleep(5)
trigger_autoscaler(autoscaler)
time.sleep(5)

current = count_instances(autoscaler)
print(f"Starting instance count: {current}")

# Set high metrics to trigger scale-up
set_metrics(autoscaler, cpu=90, memory=95, rps=2000)

# Trigger immediately (should be in cooldown from previous action)
trigger_autoscaler(autoscaler)
time.sleep(3)

immediate_count = count_instances(autoscaler)
print(f"Instance count after immediate trigger (in cooldown): {immediate_count}")

# Wait for cooldown to expire
print("Waiting for cooldown to expire...")
time.sleep(12)

# Now trigger again (cooldown should be expired)
trigger_autoscaler(autoscaler)
time.sleep(5)

after_cooldown_count = count_instances(autoscaler)
print(f"Instance count after cooldown expired: {after_cooldown_count}")
```

**✅ TEST COVERS:** Basic cooldown functionality

**❌ TEST GAPS:**

- No test for concurrent invocations
- No test for cooldown file manipulation
- No test for clock skew scenarios

**Security Strength:** MODERATE - Cooldown works but has bypass potential

---

### 10. Prometheus Integration Security 📊

**Alerting Rules (lines 389-451):**

```nix
prometheusRules = pkgs.writeText "ah-autoscaler-rules.yml" ''
  groups:
    - name: agent-harbor-autoscaler
      interval: 60s
      rules:
        # Alert when CPU is consistently high
        - alert: AgentHarborHighCPU
          expr: avg(ah_cpu_percent{job="agent-harbor"}) > ${toString cfg.scaling.scaleUpThreshold.cpuPercent}
          for: ${toString (cfg.scaling.evaluationPeriods * 60)}s
          labels:
            severity: warning
            component: autoscaler
          annotations:
            summary: "Agent Harbor CPU usage is high"
            description: "CPU usage is {{ $value }}%, exceeding threshold of ${toString cfg.scaling.scaleUpThreshold.cpuPercent}%"
        ...
```

**✅ EXCELLENT:**

- Prometheus alerting rules generated from configuration
- Rules file created in `/etc/prometheus/rules/` (line 957)
- Proper alert labels (severity, component)
- Descriptive annotations with metric values

**Alerts Defined:**

1. `AgentHarborHighCPU` - CPU above scale-up threshold (lines 398-406)
2. `AgentHarborHighMemory` - Memory above scale-up threshold (lines 409-417)
3. `AgentHarborHighRequestRate` - RPS above scale-up threshold (lines 420-428)
4. `AgentHarborMaxInstances` - At maximum instance count (lines 431-439)
5. `AgentHarborMinInstancesHighLoad` - At minimum instances but high load (lines 442-450)

**✅ SECURITY MONITORING:**

- Alert when at max instances (potential resource exhaustion attack)
- Alert when at min instances with high load (potential scaling constraint)
- Alerts provide early warning of scaling issues

**⚠️ ALERT SECURITY CONCERNS:**

1. **Alert Notification Security:**
   - No documentation on securing Alertmanager
   - Alert notifications could contain sensitive scaling metrics
   - No encryption or authentication for alert delivery

2. **Alert Fatigue:**
   - Multiple alerts could fire simultaneously during attack
   - No alert grouping or suppression configured
   - Could overwhelm operations team

**Prometheus Rules File Deployment (lines 957-960):**

```nix
environment.etc."prometheus/rules/ah-autoscaler-rules.yml" = lib.mkIf cfg.alerting.prometheusRules {
  source = prometheusRules;
  mode = "0644";
};
```

**✅ GOOD:**

- File mode 0644 (world-readable, only root writable)
- Conditionally created only if alerting enabled
- Standard Prometheus rules directory

**Security Strength:** GOOD - Comprehensive alerting with minor security gaps

---

## Security Issues Summary

### Critical Issues (MUST FIX): 2

| ID  | Issue                                    | Severity | Location      | Impact                                                     |
| --- | ---------------------------------------- | -------- | ------------- | ---------------------------------------------------------- |
| #1  | Autoscaler runs as root by default       | CRITICAL | Lines 808-830 | Unnecessary privilege escalation, violates least privilege |
| #2  | No access control for scaling operations | CRITICAL | N/A           | Unauthorized users can trigger scaling via systemctl       |

### High Priority Issues (SHOULD FIX): 3

| ID  | Issue                                                 | Severity | Location      | Impact                                                            |
| --- | ----------------------------------------------------- | -------- | ------------- | ----------------------------------------------------------------- |
| #3  | Load balancer not notified during connection draining | HIGH     | Lines 194-195 | New connections arrive during draining, potential data corruption |
| #4  | Webhook URL stored in plaintext                       | HIGH     | Lines 690-711 | Webhook secrets exposed in Nix store                              |
| #5  | Prometheus endpoint defaults to HTTP                  | HIGH     | Lines 457-470 | Metrics queries unencrypted, MITM possible                        |

### Medium Priority Issues (RECOMMENDED): 4

| ID  | Issue                                        | Severity | Location               | Impact                                         |
| --- | -------------------------------------------- | -------- | ---------------------- | ---------------------------------------------- |
| #6  | No validation of service template security   | MEDIUM   | Lines 752-771          | Instances may not inherit security hardening   |
| #7  | State file race conditions                   | MEDIUM   | Lines 163-164, 229-230 | Concurrent autoscaler instances corrupt state  |
| #8  | Hardcoded port calculation for health checks | MEDIUM   | Line 205               | Breaks with non-standard instance ports        |
| #9  | No timeout on Prometheus/webhook requests    | MEDIUM   | Lines 116-118, 270-273 | Autoscaler can hang waiting for slow endpoints |

### Low Priority Recommendations (OPTIONAL): 3

| ID  | Issue                                | Severity | Location      | Impact                                              |
| --- | ------------------------------------ | -------- | ------------- | --------------------------------------------------- |
| #10 | Missing SystemD hardening directives | LOW      | Lines 901-929 | Additional attack surface                           |
| #11 | No metric value validation           | LOW      | Lines 313-327 | Extreme metric values could cause incorrect scaling |
| #12 | Cooldown bypass via manual trigger   | LOW      | Lines 276-299 | Rapid manual triggers bypass cooldown               |

---

## Recommendations

### Critical Priority Fixes (MUST IMPLEMENT)

#### 1. Implement Non-Root Operation with Polkit

**Recommendation:**
Create dedicated autoscaler user and polkit rules:

```nix
# Create dedicated autoscaler user
users.users.agent-harbor-autoscaler = {
  isSystemUser = true;
  group = "agent-harbor-autoscaler";
  description = "Agent Harbor Autoscaler service user";
};

users.groups.agent-harbor-autoscaler = {};

# Configure autoscaler to use dedicated user
services.agent-harbor.autoscaler = {
  user = "agent-harbor-autoscaler";
  group = "agent-harbor-autoscaler";
};

# Add polkit rules to allow autoscaler user to manage target services
security.polkit.extraConfig = ''
  polkit.addRule(function(action, subject) {
    if (action.id == "org.freedesktop.systemd1.manage-units" &&
        subject.user == "agent-harbor-autoscaler") {
      // Allow starting/stopping/checking status of access point instances
      if (action.lookup("unit").match(/^${cfg.backend.serviceTemplate}[0-9]+\.service$/)) {
        return polkit.Result.YES;
      }
    }
    return polkit.Result.NOT_HANDLED;
  });
'';

# Update state directory permissions
systemd.tmpfiles.rules = [
  "d /var/lib/agent-harbor/autoscaler 0750 agent-harbor-autoscaler agent-harbor-autoscaler -"
  "d /var/log/agent-harbor 0750 agent-harbor-autoscaler agent-harbor-autoscaler -"
];
```

**Benefit:** Reduces attack surface by running as unprivileged user, follows principle of least privilege

#### 2. Add Access Control for Autoscaler Triggers

**Recommendation:**
Implement authentication for manual autoscaler triggers:

```nix
# Option 1: Disable manual triggers entirely, rely on timer only
systemd.services.agent-harbor-autoscaler = {
  # Prevent manual start via systemctl
  unitConfig = {
    RefuseManualStart = true;
    RefuseManualStop = true;
  };
};

# Option 2: Add wrapper script with authentication
environment.systemPackages = [
  (pkgs.writeShellScriptBin "trigger-autoscaler" ''
    # Require specific group membership
    if ! groups | grep -q "agent-harbor-admin"; then
      echo "ERROR: Only members of agent-harbor-admin group can trigger autoscaler"
      exit 1
    fi

    # Log trigger event
    logger -t autoscaler-trigger "Manual trigger by user $USER"

    # Trigger autoscaler
    systemctl start agent-harbor-autoscaler.service
  '')
];

# Create admin group
users.groups.agent-harbor-admin = {
  members = [ "admin-user1" "admin-user2" ];
};
```

**Benefit:** Prevents unauthorized scaling operations, provides audit trail

---

### High Priority Fixes (SHOULD IMPLEMENT)

#### 3. Implement Load Balancer Integration for Draining

**Recommendation:**
Add load balancer notification before connection draining:

```nix
draining = {
  loadBalancerIntegration = {
    enable = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = ''
        Enable load balancer integration for connection draining.

        When enabled, autoscaler will notify load balancer to remove
        instance from rotation before draining connections.
      '';
    };

    type = lib.mkOption {
      type = lib.types.enum [ "nginx" "haproxy" "manual" ];
      default = "nginx";
      description = "Load balancer type for integration";
    };

    endpoint = lib.mkOption {
      type = lib.types.str;
      default = "http://localhost/upstream_conf";
      description = "Load balancer API endpoint for upstream management";
    };
  };
};
```

Update controller script:

```bash
# Before draining, remove from load balancer
if [ "$LB_INTEGRATION_ENABLED" = "true" ]; then
  case "$LB_TYPE" in
    nginx)
      ${pkgs.curl}/bin/curl -X POST \
        "$LB_ENDPOINT?upstream=agent_harbor_backend&id=$instance_num&down=" \
        || log "WARN" "Failed to remove instance from nginx upstream"
      ;;
    haproxy)
      echo "set server agent_harbor/srv$instance_num state maint" | \
        ${pkgs.socat}/bin/socat stdio /var/run/haproxy.sock \
        || log "WARN" "Failed to remove instance from haproxy"
      ;;
  esac

  # Wait for load balancer to propagate change
  sleep 2
fi

# Now drain existing connections
...
```

**Benefit:** Prevents new connections during draining, reduces data leak risk

#### 4. Secure Webhook Configuration

**Recommendation:**
Store webhook URL in separate secret file:

```nix
alerting = {
  webhookUrlFile = lib.mkOption {
    type = lib.types.nullOr lib.types.path;
    default = null;
    example = "/run/secrets/autoscaler-webhook-url";
    description = ''
      Path to file containing webhook URL.

      This file should contain the full webhook URL including any
      authentication tokens. The file must be readable by the
      autoscaler user.

      Using a secret file prevents webhook URLs from being stored
      in the Nix store.
    '';
  };

  webhookAuthToken = lib.mkOption {
    type = lib.types.nullOr lib.types.str;
    default = null;
    description = ''
      Optional authentication token to include in webhook requests.

      Will be sent as Authorization: Bearer <token> header.
      Allows webhook receiver to verify requests are from autoscaler.
    '';
  };
};
```

Update controller script:

```bash
# Read webhook URL from secret file
if [ -f "$WEBHOOK_URL_FILE" ]; then
  WEBHOOK_URL=$(cat "$WEBHOOK_URL_FILE")
fi

send_webhook() {
  ...
  ${pkgs.curl}/bin/curl -s -X POST \
    -H "Content-Type: application/json" \
    ${lib.optionalString (cfg.alerting.webhookAuthToken != null) ''-H "Authorization: Bearer ${cfg.alerting.webhookAuthToken}"''} \
    -d "$payload" \
    "$WEBHOOK_URL" &>/dev/null || log "WARN" "Failed to send webhook notification"
}
```

**Benefit:** Webhook secrets not exposed in Nix store, authentication for webhook receiver

#### 5. Enforce HTTPS for Prometheus

**Recommendation:**
Add TLS configuration for Prometheus endpoint:

```nix
metricsEndpoint = lib.mkOption {
  type = lib.types.str;
  default = "http://localhost:9090";
  description = ''
    Prometheus endpoint URL for querying metrics.

    SECURITY WARNING: Use HTTPS for remote Prometheus endpoints.
    HTTP endpoints are only acceptable for localhost.
  '';
};

metricsSecurity = {
  tlsVerify = lib.mkOption {
    type = lib.types.bool;
    default = true;
    description = "Verify TLS certificates for HTTPS Prometheus endpoints";
  };

  tlsCaCertFile = lib.mkOption {
    type = lib.types.nullOr lib.types.path;
    default = null;
    description = "CA certificate file for TLS verification";
  };

  authTokenFile = lib.mkOption {
    type = lib.types.nullOr lib.types.path;
    default = null;
    description = ''
      Path to file containing Prometheus authentication token.
      Token will be sent as Authorization: Bearer <token> header.
    '';
  };
};

assertions = [
  {
    assertion =
      !lib.hasPrefix "http://" cfg.metricsEndpoint ||
      lib.hasPrefix "http://localhost" cfg.metricsEndpoint ||
      lib.hasPrefix "http://127.0.0.1" cfg.metricsEndpoint;
    message = ''
      Prometheus endpoint uses unencrypted HTTP for remote server.
      Use HTTPS for security, or use localhost for testing.
    '';
  }
];
```

**Benefit:** Prevents MITM attacks on metrics queries, protects metric data confidentiality

---

### Medium Priority Fixes (RECOMMENDED)

#### 6. Add Service Template Validation

**Recommendation:**
Validate template service exists and has minimum security:

```nix
assertions = [
  {
    assertion = config.systemd.services ? "${cfg.backend.serviceTemplate}";
    message = ''
      Service template ${cfg.backend.serviceTemplate} is not defined.
      Configure the systemd service template before enabling autoscaler.
    '';
  }
  {
    assertion =
      let templateService = config.systemd.services."${cfg.backend.serviceTemplate}";
      in (templateService.serviceConfig.NoNewPrivileges or false) == true;
    message = ''
      Service template ${cfg.backend.serviceTemplate} must have
      NoNewPrivileges = true for security.
    '';
  }
];
```

**Benefit:** Ensures instances inherit security hardening

#### 7. Add File Locking for State Files

**Recommendation:**
Use flock for atomic state file updates:

```bash
# Acquire lock before state file access
acquire_lock() {
  local lockfile="$STATE_DIR/autoscaler.lock"
  exec 200>"$lockfile"
  flock -x -w 10 200 || {
    log "ERROR" "Failed to acquire autoscaler lock after 10s timeout"
    return 1
  }
}

release_lock() {
  flock -u 200
}

# Use in scaling functions
start_instance() {
  acquire_lock || return 1

  # ... existing logic ...

  release_lock
}
```

**Benefit:** Prevents race conditions with concurrent autoscaler instances

#### 8. Make Health Check Port Configurable

**Recommendation:**
Add option to configure health check port calculation:

```nix
draining = {
  healthCheckPortBase = lib.mkOption {
    type = lib.types.port;
    default = 8080;
    description = ''
      Base port for calculating instance health check endpoints.

      Instance N health check will be at:
        http://localhost:''${healthCheckPortBase + N}''${healthCheckPath}

      Set to 0 to disable port calculation (health checks disabled).
    '';
  };

  healthCheckUrlTemplate = lib.mkOption {
    type = lib.types.nullOr lib.types.str;
    default = null;
    example = "http://localhost:808%i/health";
    description = ''
      Custom health check URL template.

      Use %i as placeholder for instance number.
      If set, overrides healthCheckPortBase calculation.
    '';
  };
};
```

**Benefit:** Supports non-standard instance configurations

#### 9. Add Request Timeouts

**Recommendation:**
Add timeouts to all curl requests:

```bash
# Prometheus query with timeout
result=$(${pkgs.curl}/bin/curl -s -G \
  --max-time 10 \
  --connect-timeout 5 \
  --data-urlencode "query=$promql" \
  "$METRICS_ENDPOINT/api/v1/query" 2>/dev/null || echo "")

# Health check with timeout
active_conns=$(${pkgs.curl}/bin/curl -s \
  --max-time 5 \
  --connect-timeout 2 \
  "http://localhost:$((8080 + instance_num))$HEALTH_CHECK_PATH" 2>/dev/null | \
  ${pkgs.jq}/bin/jq -r '.active_connections // 0' 2>/dev/null || echo "0")

# Webhook with timeout
${pkgs.curl}/bin/curl -s -X POST \
  --max-time 10 \
  --connect-timeout 5 \
  -H "Content-Type: application/json" \
  -d "$payload" \
  "$WEBHOOK_URL" &>/dev/null || log "WARN" "Failed to send webhook notification"
```

**Benefit:** Prevents autoscaler hanging on slow/unresponsive endpoints

---

### Low Priority Enhancements (OPTIONAL)

#### 10. Additional SystemD Hardening

**Recommendation:**
Add missing SystemD hardening directives:

```nix
serviceConfig = {
  # ... existing config ...

  # Kernel protection
  ProtectKernelTunables = true;
  ProtectKernelModules = true;
  ProtectKernelLogs = true;
  ProtectControlGroups = true;

  # Namespace restrictions
  RestrictNamespaces = true;
  RestrictRealtime = true;
  RestrictSUIDSGID = true;

  # System call filtering (if running as non-root)
  SystemCallFilter = [ "@system-service" "~@privileged" "~@resources" ];
  SystemCallErrorNumber = "EPERM";

  # Memory protection
  MemoryDenyWriteExecute = true;
  LockPersonality = true;

  # Limit capabilities (if running as non-root)
  CapabilityBoundingSet = "";
  AmbientCapabilities = "";
};
```

**Benefit:** Additional defense in depth

#### 11. Add Metric Value Validation

**Recommendation:**
Validate metric values are reasonable:

```bash
validate_metric() {
  local name="$1"
  local value="$2"
  local min="$3"
  local max="$4"

  # Check if value is numeric
  if ! [[ "$value" =~ ^[0-9]+(\.[0-9]+)?$ ]]; then
    log "ERROR" "Metric $name has non-numeric value: $value"
    return 1
  fi

  # Check if value is in valid range
  if (( $(echo "$value < $min" | ${pkgs.bc}/bin/bc -l) )) || \
     (( $(echo "$value > $max" | ${pkgs.bc}/bin/bc -l) )); then
    log "ERROR" "Metric $name value $value outside valid range [$min, $max]"
    return 1
  fi

  return 0
}

# Use in run_autoscaler
cpu_usage=$(query_metric "ah_cpu_percent" "job=\"agent-harbor\"")
validate_metric "cpu" "$cpu_usage" 0 100 || return 1

memory_usage=$(query_metric "ah_memory_percent" "job=\"agent-harbor\"")
validate_metric "memory" "$memory_usage" 0 100 || return 1

request_rate=$(query_metric "rate(ah_http_requests_total[1m])" "job=\"agent-harbor\"")
validate_metric "rps" "$request_rate" 0 1000000 || return 1
```

**Benefit:** Prevents incorrect scaling decisions from anomalous metrics

#### 12. Add Cooldown Override Protection

**Recommendation:**
Make cooldown files immutable during cooldown period:

```bash
# Set immutable attribute on cooldown file
write_cooldown() {
  local file="$1"
  date +%s > "$file"
  ${pkgs.e2fsprogs}/bin/chattr +i "$file" 2>/dev/null || true
}

# Remove immutable attribute after cooldown expires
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

  # Cooldown expired, remove immutable flag
  ${pkgs.e2fsprogs}/bin/chattr -i "$last_action_file" 2>/dev/null || true
  return 0
}
```

**Benefit:** Prevents cooldown file manipulation even by root

---

## Security Testing Recommendations

### Comprehensive Test Coverage ✅

The module includes extensive testing in `nix/nixos-modules/tests/ah-autoscaler-test.nix`:

**Test 1: Initial Instance Count (lines 515-548)**

- ✅ Verifies initial instances start correctly
- ✅ Tests instance health endpoints
- ✅ Validates instance count matches configuration

**Test 2: Scale-Up Behavior (lines 550-578)**

- ✅ Verifies scale-up triggers on high metrics
- ✅ Tests new instance starts successfully
- ✅ Checks autoscaler logs for scale-up events

**Test 3: Scale-Down Behavior (lines 580-603)**

- ✅ Verifies scale-down triggers on low metrics
- ✅ Tests instance stops successfully
- ✅ Checks autoscaler logs for scale-down events

**Test 4: Min/Max Instance Limits (lines 605-655)**

- ✅ Verifies min instances enforced
- ✅ Verifies max instances enforced
- ✅ Tests scaling blocked at limits

**Test 5: Connection Draining (lines 657-703)**

- ✅ Verifies draining process executes
- ✅ Tests timeout handling
- ✅ Checks draining logs

**Test 6: Webhook Notifications (lines 705-729)**

- ✅ Verifies webhook events sent
- ✅ Tests webhook payload format
- ✅ Checks event types (scale_up, scale_down)

**Test 7: Prometheus Alerting Rules (lines 731-753)**

- ✅ Verifies rules file created
- ✅ Tests rule content includes expected alerts

**Test 8: Cooldown Period (lines 755-799)**

- ✅ Verifies cooldown prevents rapid scaling
- ✅ Tests cooldown expiration

**Test 9: Configuration Validation (lines 801-827)**

- ✅ Verifies service/timer configuration
- ✅ Tests state directories created
- ✅ Checks log file creation

### Missing Security Tests (SHOULD ADD)

#### 1. Privilege Escalation Test

**Recommendation:**

```python
# Test: Verify autoscaler doesn't run as root (after fix)
def test_autoscaler_user():
    autoscaler.start()

    # Check autoscaler service user
    user = autoscaler.succeed("systemctl show agent-harbor-autoscaler.service -p User --value")
    assert user.strip() != "root", "Autoscaler must not run as root"

    # Verify user has limited permissions
    autoscaler.fail("su - agent-harbor-autoscaler -c 'cat /etc/shadow'")
```

#### 2. Unauthorized Trigger Test

**Recommendation:**

```python
# Test: Verify non-privileged user cannot trigger autoscaler
def test_unauthorized_trigger():
    autoscaler.start()

    # Create unprivileged user
    autoscaler.succeed("useradd -m testuser")

    # Attempt to trigger as unprivileged user
    result = autoscaler.fail("su - testuser -c 'systemctl start agent-harbor-autoscaler.service'")
    assert "Permission denied" in result or "Access denied" in result
```

#### 3. Load Balancer Integration Test

**Recommendation:**

```python
# Test: Verify load balancer notified during draining
def test_load_balancer_draining():
    withDraining.start()

    # Set up load balancer mock
    withDraining.succeed("systemctl start mock-load-balancer")

    # Trigger scale-down
    set_metrics(withDraining, cpu=10, memory=10, rps=30)
    trigger_autoscaler(withDraining)

    # Check load balancer received drain notification
    lb_log = withDraining.succeed("cat /var/log/mock-lb.log")
    assert "remove_instance" in lb_log
    assert "instance_1" in lb_log
```

#### 4. Concurrent Autoscaler Test

**Recommendation:**

```python
# Test: Verify state file locking prevents corruption
def test_concurrent_autoscaler():
    autoscaler.start()

    # Start multiple autoscaler instances simultaneously
    set_metrics(autoscaler, cpu=90, memory=90, rps=2000)

    # Trigger 5 concurrent evaluations
    for i in range(5):
        autoscaler.succeed("systemctl start agent-harbor-autoscaler.service &")

    time.sleep(10)

    # Verify only appropriate number of instances started
    count = count_instances(autoscaler)
    assert count <= cfg.instances.max, "Concurrent triggers exceeded max instances"

    # Verify state files not corrupted
    autoscaler.succeed("test -f /var/lib/agent-harbor/autoscaler/last_scale_action")
```

#### 5. Metric Injection Test

**Recommendation:**

```python
# Test: Verify malicious metrics don't cause command injection
def test_metric_injection():
    autoscaler.start()

    # Inject malicious metric value
    malicious_metrics = {
        "cpu": "90; rm -rf /tmp/test",
        "memory": 50,
        "rps": 100
    }
    set_metrics(autoscaler, **malicious_metrics)

    # Create test file
    autoscaler.succeed("touch /tmp/test")

    # Trigger autoscaler
    trigger_autoscaler(autoscaler)

    # Verify file still exists (command injection failed)
    autoscaler.succeed("test -f /tmp/test")
```

#### 6. HTTPS Prometheus Test

**Recommendation:**

```python
# Test: Verify HTTPS enforcement for remote Prometheus
def test_prometheus_https():
    # Configure autoscaler with HTTP remote Prometheus
    with pytest.raises(AssertionError) as exc:
        configure_autoscaler(
            metricsEndpoint="http://remote-prometheus.example.com:9090"
        )

    assert "HTTPS" in str(exc.value) or "unencrypted" in str(exc.value)
```

---

## Compliance Assessment

### NIST Cybersecurity Framework

| Control                                       | Status     | Notes                           |
| --------------------------------------------- | ---------- | ------------------------------- |
| PR.AC-4: Least privilege                      | ❌ FAIL    | Runs as root by default         |
| PR.AC-6: Identity binding                     | ⚠️ PARTIAL | No authentication for triggers  |
| PR.DS-2: Data in transit protection           | ❌ FAIL    | HTTP Prometheus endpoint        |
| PR.DS-5: Protections against data leaks       | ⚠️ PARTIAL | Draining doesn't remove from LB |
| PR.PT-3: Least functionality                  | ⚠️ PARTIAL | Missing SystemD hardening       |
| DE.CM-1: Network monitoring                   | ✅ PASS    | Prometheus alerting             |
| DE.CM-7: Monitoring for unauthorized activity | ⚠️ PARTIAL | Limited audit logging           |
| RS.AN-1: Notifications from detection systems | ✅ PASS    | Webhook notifications           |

**Overall NIST CSF Compliance:** 2/8 PASS (25%) - **NEEDS IMPROVEMENT**

---

### CIS Benchmark Alignment (Custom Services)

| Control                                                      | Status     | Notes                                   |
| ------------------------------------------------------------ | ---------- | --------------------------------------- |
| 1.5.1: Ensure permissions on systemd services                | ✅ PASS    | Service files in Nix store (ro)         |
| 1.5.2: Ensure systemd service files owned by root            | ✅ PASS    | Nix store owned by root                 |
| 5.1.1: Ensure cron daemon is enabled                         | ✅ PASS    | SystemD timer used                      |
| 5.2.1: Ensure sudo is installed                              | N/A        | Not using sudo                          |
| 6.1.1: Ensure permissions on /var/log                        | ⚠️ PARTIAL | Log dir 0750, file creation mode varies |
| 6.2.1: Ensure accounts in /etc/passwd use shadowed passwords | ✅ PASS    | NixOS default                           |

**Overall CIS Compliance:** 4/5 PASS (80%) - **GOOD**

---

### OWASP Application Security Verification Standard (ASVS)

| Requirement                          | Status     | Notes                          |
| ------------------------------------ | ---------- | ------------------------------ |
| V1.4.2: Access control enforced      | ❌ FAIL    | No authentication for triggers |
| V2.1.1: Passwords not hardcoded      | ✅ PASS    | No hardcoded credentials       |
| V9.1.1: TLS for data in transit      | ❌ FAIL    | HTTP Prometheus default        |
| V9.2.1: Latest TLS protocol          | N/A        | No TLS currently               |
| V10.3.2: Output encoding             | ✅ PASS    | Proper quoting in bash         |
| V14.1.3: Build and deployment secure | ⚠️ PARTIAL | Runs as root                   |
| V14.2.1: Dependency checking         | ✅ PASS    | Nix manages dependencies       |

**Overall OWASP ASVS Compliance:** 3/6 PASS (50%) - **NEEDS IMPROVEMENT**

---

## Comparison to Previous Milestones

### M8-SEC: NixOS Access Point Service

- SystemD hardening: EXCELLENT
- Secrets management: GOOD
- User privileges: GOOD (dedicated user)
- **Status:** PASSED ✅

### M9-SEC: NixOS PostgreSQL Module

- Database authentication: POOR (trust auth)
- Backup encryption: POOR (not enabled)
- Network security: GOOD
- **Status:** CONDITIONAL PASS ⚠️

### M10-SEC: NixOS Load Balancer Module

- TLS configuration: EXCELLENT
- Security headers: EXCELLENT
- Rate limiting: EXCELLENT
- **Status:** PASS ✅

### M11-SEC: NixOS Autoscaler Module (THIS REVIEW)

- Privilege separation: POOR (runs as root)
- Access controls: POOR (no auth)
- Connection draining: PARTIAL (LB integration missing)
- Audit logging: EXCELLENT
- **Status:** CONDITIONAL PASS ⚠️

**Security Progression:**

- M11-SEC has **better audit logging** than M8/M9/M10 (comprehensive structured logs)
- M11-SEC has **worse privilege separation** than M8 (root vs dedicated user)
- M11-SEC has **similar issues to M9** (poor authentication/authorization)
- M11-SEC **lacks the security hardening** of M10 (no TLS, no access controls)

**Recommendation:** Address critical issues (#1, #2) before production deployment. The module has good functional design but needs security hardening to match M8/M10 standards.

---

## Gate Criteria Assessment

### Required Security Criteria from M11-SEC Checklist

| Criterion                                    | Status     | Notes                                        |
| -------------------------------------------- | ---------- | -------------------------------------------- |
| Autoscaler runs with minimal privileges      | ❌ FAIL    | Runs as root by default                      |
| SystemD sandboxing configured                | ⚠️ PARTIAL | Basic hardening, missing advanced directives |
| New instances inherit security configuration | ⚠️ UNKNOWN | Depends on template service                  |
| Template service security verified           | ❌ FAIL    | No validation in module                      |
| Scaling operations logged for audit          | ✅ PASS    | Comprehensive structured logging             |
| No unauthorized scale-up/down possible       | ❌ FAIL    | No access controls                           |
| Access controls checked                      | ❌ FAIL    | systemctl access = autoscaler access         |
| Graceful shutdown doesn't leak tenant data   | ⚠️ RISK    | LB integration missing, timeout concerns     |
| Connection draining security verified        | ⚠️ PARTIAL | Draining works but LB not notified           |
| Instance images signed/verified              | ✅ PASS    | NixOS provides verification                  |
| Cloud credentials have minimal scope         | N/A        | Not implemented                              |

**Gate Status: 2/9 PASS (22%) - FAILING** ❌

---

## Conclusion

### Security Posture: NEEDS IMPROVEMENT ⚠️

The NixOS Autoscaler Module demonstrates **good functional design** with comprehensive logging and testing, but has **critical security vulnerabilities** that must be addressed before production deployment:

**Critical Issues:**

1. ❌ Runs as root by default (violates least privilege)
2. ❌ No access control for scaling operations (anyone with systemctl access can trigger)
3. ❌ HTTP Prometheus endpoint default (unencrypted metrics queries)
4. ❌ Webhook URLs stored in plaintext (secrets exposed in Nix store)
5. ❌ Load balancer not notified during draining (new connections arrive)

**Strengths:**

1. ✅ Excellent audit logging (comprehensive structured logs with rotation)
2. ✅ Good cooldown mechanism (prevents scaling thrashing)
3. ✅ Connection draining implemented (graceful shutdown)
4. ✅ Comprehensive test coverage (9 test scenarios)
5. ✅ Proper bash scripting (quoting, error handling, `set -euo pipefail`)
6. ✅ Prometheus alerting integration (monitors scaling events)
7. ✅ NixOS integration (proper service/timer configuration)
8. ✅ Configuration validation (compile-time assertions)

**Moderate Issues:**

1. ⚠️ No service template validation (security inheritance not verified)
2. ⚠️ State file race conditions (no file locking)
3. ⚠️ Hardcoded port calculations (breaks with non-standard configs)
4. ⚠️ No request timeouts (can hang on slow endpoints)

### Gate Status: CONDITIONAL PASS ⚠️

**Recommendation:** **BLOCK production deployment** until critical issues #1 and #2 are resolved. The module is functional but has significant security gaps.

**Required Actions Before Production:**

1. **MUST FIX:** Implement non-root operation with polkit (#1)
2. **MUST FIX:** Add access control for autoscaler triggers (#2)
3. **SHOULD FIX:** Implement load balancer integration for draining (#3)
4. **SHOULD FIX:** Secure webhook configuration (secret files) (#4)
5. **SHOULD FIX:** Enforce HTTPS for Prometheus (#5)

**Once these are addressed, the module will meet production security standards.**

---

## Sign-Off

**Security Reviewer:** Claude Sonnet 4.5
**Review Date:** 2026-02-09
**Module Version:** Current (multi-tenant-access-point branch)
**Review Status:** ⚠️ CONDITIONAL PASS - NOT APPROVED FOR PRODUCTION

This NixOS module is **NOT approved for production deployment** without addressing the critical security issues identified above. While the functional design is sound and logging is excellent, the privilege separation and access control gaps create unacceptable security risks.

**BLOCKED FOR PRODUCTION - SECURITY FIXES REQUIRED**

Once critical issues are resolved, request re-review for production approval.

---

## Appendix A: Security Configuration Checklist

### Pre-Deployment Checklist for Production

Before deploying the autoscaler to production, verify:

Security Configuration:

- [ ] Autoscaler runs as dedicated non-root user
- [ ] Polkit rules configured for systemd service management
- [ ] Access controls implemented for manual triggers
- [ ] Prometheus endpoint uses HTTPS (or is localhost)
- [ ] Prometheus authentication configured (if remote)
- [ ] Webhook URL stored in secret file (not Nix config)
- [ ] Load balancer integration enabled for connection draining
- [ ] Service template has security hardening (NoNewPrivileges, etc.)
- [ ] SystemD hardening directives applied to autoscaler
- [ ] State directory has correct permissions (0750)
- [ ] Log directory has correct permissions (0750)
- [ ] Log rotation configured

Functional Configuration:

- [ ] Min/max instance limits appropriate for infrastructure
- [ ] Scaling thresholds tuned for workload
- [ ] Cooldown periods prevent thrashing but allow timely scaling
- [ ] Evaluation periods balance reactivity and stability
- [ ] Connection draining timeout adequate for request completion
- [ ] Health check endpoint configured correctly
- [ ] Prometheus scraping access point metrics
- [ ] Alertmanager configured to receive autoscaler alerts
- [ ] Webhook endpoint tested and responding

Testing:

- [ ] Scale-up scenario tested
- [ ] Scale-down scenario tested
- [ ] Min/max limits enforced
- [ ] Connection draining verified
- [ ] Cooldown periods working
- [ ] Prometheus alerts triggering correctly
- [ ] Webhook notifications received
- [ ] Access control preventing unauthorized triggers
- [ ] Concurrent autoscaler invocations handled safely

---

## Appendix B: Secure Production Configuration Example

### Example: High-Security Autoscaler Configuration

```nix
{ config, pkgs, ... }:

{
  # Create dedicated autoscaler user
  users.users.agent-harbor-autoscaler = {
    isSystemUser = true;
    group = "agent-harbor-autoscaler";
    description = "Agent Harbor Autoscaler service user";
  };

  users.groups.agent-harbor-autoscaler = {};

  # Configure autoscaler with security hardening
  services.agent-harbor.autoscaler = {
    enable = true;

    # Use dedicated non-root user
    user = "agent-harbor-autoscaler";
    group = "agent-harbor-autoscaler";

    # Secure Prometheus endpoint
    metricsEndpoint = "https://prometheus.internal.example.com";
    metricsSecurity = {
      tlsVerify = true;
      authTokenFile = "/run/secrets/prometheus-token";
    };

    # Instance limits
    instances = {
      min = 2;
      max = 10;
      initial = 3;
    };

    # Scaling thresholds
    scaling = {
      scaleUpThreshold = {
        cpuPercent = 70;
        memoryPercent = 75;
        requestsPerSecond = 1000;
      };

      scaleDownThreshold = {
        cpuPercent = 30;
        memoryPercent = 35;
        requestsPerSecond = 200;
      };

      scaleUpCooldown = 120;    # 2 minutes
      scaleDownCooldown = 600;  # 10 minutes
      evaluationPeriods = 5;    # 5 minutes average
    };

    # Connection draining with LB integration
    draining = {
      enable = true;
      timeout = 60;
      healthCheckPath = "/health";
      loadBalancerIntegration = {
        enable = true;
        type = "nginx";
        endpoint = "http://localhost/upstream_conf";
      };
    };

    # Secure alerting
    alerting = {
      enable = true;
      webhookUrlFile = "/run/secrets/autoscaler-webhook-url";
      webhookAuthToken = config.age.secrets.autoscaler-webhook-token.path;
      prometheusRules = true;
    };

    # Backend configuration
    backend = {
      type = "systemd";
      serviceTemplate = "ah-access-point@";
    };

    # Check interval
    checkInterval = 60;  # 1 minute
  };

  # Polkit rules for autoscaler
  security.polkit.extraConfig = ''
    polkit.addRule(function(action, subject) {
      if (action.id == "org.freedesktop.systemd1.manage-units" &&
          subject.user == "agent-harbor-autoscaler") {
        // Allow managing access point instances only
        if (action.lookup("unit").match(/^ah-access-point@[0-9]+\.service$/)) {
          return polkit.Result.YES;
        }
      }
      return polkit.Result.NOT_HANDLED;
    });
  '';

  # Additional SystemD hardening
  systemd.services.agent-harbor-autoscaler.serviceConfig = {
    # Kernel protection
    ProtectKernelTunables = true;
    ProtectKernelModules = true;
    ProtectKernelLogs = true;
    ProtectControlGroups = true;

    # Namespace restrictions
    RestrictNamespaces = true;
    RestrictRealtime = true;

    # Memory protection
    MemoryDenyWriteExecute = true;
    LockPersonality = true;
  };

  # Monitoring
  services.prometheus.scrapeConfigs = [{
    job_name = "autoscaler-logs";
    static_configs = [{
      targets = [ "localhost:9091" ];
    }];
  }];
}
```

---

## Appendix C: Remediation Roadmap

### Phase 1: Critical Fixes (REQUIRED - 1-2 weeks)

**Week 1: Privilege Separation**

- [ ] Implement dedicated autoscaler user
- [ ] Create polkit rules for systemd service management
- [ ] Update service configuration to use non-root user
- [ ] Test autoscaler functionality with new user
- [ ] Verify polkit permissions work correctly

**Week 2: Access Controls**

- [ ] Implement authentication for manual triggers
- [ ] Add wrapper script with group membership check
- [ ] Document access control procedures
- [ ] Test unauthorized access prevention
- [ ] Update operational documentation

### Phase 2: High Priority Fixes (SHOULD COMPLETE - 2-3 weeks)

**Week 3: Load Balancer Integration**

- [ ] Design load balancer API interface
- [ ] Implement nginx upstream management
- [ ] Implement HAProxy socket communication
- [ ] Add configuration options for LB integration
- [ ] Test draining with LB notification

**Week 4: Secrets Management**

- [ ] Move webhook URL to secret file
- [ ] Add webhook authentication token support
- [ ] Implement Prometheus authentication
- [ ] Add TLS configuration for Prometheus
- [ ] Update documentation for secrets

**Week 5: Testing & Validation**

- [ ] Add security-focused tests
- [ ] Test concurrent autoscaler instances
- [ ] Verify no privilege escalation possible
- [ ] Test metric injection scenarios
- [ ] Performance testing under load

### Phase 3: Medium Priority Fixes (RECOMMENDED - 3-4 weeks)

**Week 6: Service Template Validation**

- [ ] Add assertions for template service existence
- [ ] Verify template service security hardening
- [ ] Document template service requirements
- [ ] Create example hardened template service

**Week 7: State Management**

- [ ] Implement file locking for state files
- [ ] Add timeout handling for lock acquisition
- [ ] Test concurrent state file access
- [ ] Add state file corruption recovery

**Week 8: Configuration Flexibility**

- [ ] Make health check port configurable
- [ ] Add health check URL template option
- [ ] Add request timeout configurations
- [ ] Add metric validation options

### Phase 4: Low Priority Enhancements (OPTIONAL - ongoing)

- [ ] Add additional SystemD hardening directives
- [ ] Implement metric value validation
- [ ] Add cooldown override protection
- [ ] Create comprehensive operational playbook
- [ ] Add Grafana dashboards for autoscaler monitoring

---

**END OF SECURITY REVIEW REPORT**
