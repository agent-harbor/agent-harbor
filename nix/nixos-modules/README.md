# Agent Harbor NixOS Modules

This directory contains NixOS modules for deploying Agent Harbor services in production.

## Available Modules

### `ah-postgresql` - PostgreSQL Database Service

Production-ready PostgreSQL database with connection pooling, backups, and monitoring for Agent Harbor.

**Features:**

- PostgreSQL 16 with production-optimized settings
- PgBouncer connection pooling (transaction mode)
- pgBackRest automated backups with PITR support
- postgres_exporter for Prometheus metrics
- Automated schema initialization via sqlx migrations
- Support for tenant-scoped data partitioning
- SSL/TLS configuration for secure connections
- Comprehensive backup retention policies

### `ah-access-point` - Access Point Service

Production-ready systemd service for the Agent Harbor REST API server with multi-tenant support.

**Features:**

- Multi-tenant or single-user deployment modes
- PostgreSQL or SQLite database backends
- TLS/ACME integration for HTTPS endpoints
- Security hardening with systemd sandboxing
- Health check endpoints
- Secrets management via sops-nix
- Agent Client Protocol (ACP) gateway support

### `ah-load-balancer` - Load Balancer (nginx Reverse Proxy)

Production-ready nginx reverse proxy with load balancing across multiple access point instances.

**Features:**

- HTTP/HTTPS load balancing with health checks
- Sticky sessions for SSE/WebSocket connections (ip_hash)
- Rate limiting at proxy level
- ACME/Let's Encrypt TLS automation
- Security headers (HSTS, X-Frame-Options, etc.)
- Prometheus metrics via nginx-prometheus-exporter
- TLS 1.2+ only (rejects older versions)
- Strong cipher suites with forward secrecy
- Backend connection pooling and keepalive

## Quick Start

### 1. Add to your NixOS configuration

```nix
# In your configuration.nix or flake.nix
{
  inputs.agent-harbor.url = "github:agent-harbor/agent-harbor";

  # ... in your NixOS configuration:
  imports = [
    agent-harbor.nixosModules.default
  ];
}
```

### 2. Basic single-user configuration (SQLite)

```nix
services.agent-harbor.access-point = {
  enable = true;
  settings = {
    port = 3000;
    databaseUrl = "/var/lib/agent-harbor/db.sqlite";
    deploymentMode = "single-user";

    execution = {
      allowedWorkspacePrefixes = [ "/tmp/" "/var/lib/agent-harbor/workspaces/" ];
      sandboxEnabled = true;
      fsSnapshotsEnabled = true;
    };
  };
};

# Optional: Open firewall port
networking.firewall.allowedTCPPorts = [ 3000 ];
```

### 3. Production configuration (PostgreSQL + PgBouncer + Backups)

```nix
# Enable PostgreSQL with production features
services.agent-harbor.postgresql = {
  enable = true;

  database = {
    maxConnections = 200;
    sharedBuffers = "4GB";
    effectiveCacheSize = "12GB";
    workMem = "64MB";
    maintenanceWorkMem = "512MB";
  };

  # Connection pooling for better performance
  pgbouncer = {
    enable = true;
    poolMode = "transaction";
    maxClientConn = 1000;
    defaultPoolSize = 20;
  };

  # Automated backups with retention
  backup = {
    enable = true;
    retentionFull = 2;  # Keep 2 weekly full backups
    retentionDiff = 7;  # Keep 7 daily differential backups
  };

  # Prometheus monitoring
  monitoring = {
    enable = true;
    port = 9187;
  };
};

# Configure secrets with sops-nix
sops.secrets."agent-harbor/secrets" = {
  format = "dotenv";
  owner = "agent-harbor";
  group = "agent-harbor";
  mode = "0400";
};

# Enable access point service
services.agent-harbor.access-point = {
  enable = true;
  settings = {
    port = 3000;
    # Connect via PgBouncer for connection pooling
    databaseUrl = "postgresql://agent-harbor@/agent_harbor?host=/run/pgbouncer";
    deploymentMode = "multi-tenant";

    execution = {
      allowedWorkspacePrefixes = [ "/var/lib/agent-harbor/workspaces/" ];
      sandboxEnabled = true;
    };

    acp = {
      enable = true;
      port = 8081;
    };
  };

  secretsFile = config.sops.secrets."agent-harbor/secrets".path;
};

# Set up load balancer with TLS (recommended for production)
services.agent-harbor.load-balancer = {
  enable = true;
  domain = "api.example.com";

  # Multiple access point backends for load balancing
  backends = [
    { address = "127.0.0.1"; port = 3000; }
    { address = "127.0.0.1"; port = 3001; }
  ];

  # Health checks to remove unhealthy backends
  healthCheck = {
    enable = true;
    timeout = "2s";
    unhealthyThreshold = 3;
  };

  # Sticky sessions for SSE/WebSocket connections
  stickySession.enable = true;

  # Rate limiting at proxy level
  rateLimit = {
    enable = true;
    requestsPerSecond = 100;
    burst = 200;
  };

  # TLS with Let's Encrypt
  tls = {
    enable = true;
    acmeEmail = "admin@example.com";
    minVersion = "TLSv1.2";
  };

  # Security headers
  securityHeaders = {
    enable = true;
    hsts = true;
  };

  # Prometheus metrics
  monitoring = {
    enable = true;
    port = 9113;
  };
};
```

### 4. Secrets file format

Create a secrets file at `/etc/secrets/agent-harbor.env` (encrypted with sops):

```bash
AH_JWT_SECRET=your-secret-key-here
AH_API_KEY=your-api-key-here
# Optional: Override database URL with credentials
AH_DATABASE_URL=postgresql://user:pass@host:port/dbname
```

## Configuration Options

### `services.agent-harbor.postgresql`

| Option                        | Type    | Default              | Description                          |
| ----------------------------- | ------- | -------------------- | ------------------------------------ |
| `enable`                      | bool    | false                | Enable the PostgreSQL service        |
| `package`                     | package | `pkgs.postgresql_16` | PostgreSQL package to use            |
| `database.name`               | string  | "agent_harbor"       | Database name                        |
| `database.user`               | string  | "agent-harbor"       | PostgreSQL user                      |
| `database.port`               | port    | 5432                 | PostgreSQL port                      |
| `database.maxConnections`     | int     | 200                  | Maximum connections                  |
| `database.sharedBuffers`      | string  | "4GB"                | Shared buffers (25% of RAM)          |
| `database.effectiveCacheSize` | string  | "12GB"               | Effective cache size (50-75% of RAM) |
| `database.workMem`            | string  | "64MB"               | Work memory per operation            |
| `database.maintenanceWorkMem` | string  | "512MB"              | Maintenance work memory              |
| `database.enableSSL`          | bool    | false                | Enable SSL/TLS                       |
| `database.sslCert`            | path    | null                 | SSL certificate path                 |
| `database.sslKey`             | path    | null                 | SSL private key path                 |

#### PgBouncer Options

| Option                      | Type | Default       | Description                               |
| --------------------------- | ---- | ------------- | ----------------------------------------- |
| `pgbouncer.enable`          | bool | false         | Enable PgBouncer connection pooling       |
| `pgbouncer.port`            | port | 6432          | PgBouncer port                            |
| `pgbouncer.poolMode`        | enum | "transaction" | Pool mode (session/transaction/statement) |
| `pgbouncer.maxClientConn`   | int  | 1000          | Maximum client connections                |
| `pgbouncer.defaultPoolSize` | int  | 20            | Connections per database                  |
| `pgbouncer.reservePoolSize` | int  | 5             | Reserved connections                      |

#### Backup Options

| Option                         | Type   | Default                 | Description                    |
| ------------------------------ | ------ | ----------------------- | ------------------------------ |
| `backup.enable`                | bool   | false                   | Enable pgBackRest backups      |
| `backup.repositoryPath`        | string | "/var/lib/pgbackrest"   | Backup repository path         |
| `backup.retentionFull`         | int    | 2                       | Full backups to retain         |
| `backup.retentionDiff`         | int    | 7                       | Differential backups to retain |
| `backup.schedule.full`         | string | "Sun 02:00"             | Full backup schedule           |
| `backup.schedule.differential` | string | "Mon-Sat 02:00"         | Differential backup schedule   |
| `backup.schedule.incremental`  | string | "_-_-\* 02,08,14,20:00" | Incremental backup schedule    |

#### Monitoring Options

| Option                     | Type   | Default     | Description              |
| -------------------------- | ------ | ----------- | ------------------------ |
| `monitoring.enable`        | bool   | false       | Enable postgres_exporter |
| `monitoring.port`          | port   | 9187        | Metrics endpoint port    |
| `monitoring.listenAddress` | string | "127.0.0.1" | Metrics listen address   |

### `services.agent-harbor.access-point`

| Option                    | Type    | Default                           | Description                                      |
| ------------------------- | ------- | --------------------------------- | ------------------------------------------------ |
| `enable`                  | bool    | false                             | Enable the service                               |
| `package`                 | package | `pkgs.ah-rest-server`             | Package to use                                   |
| `settings.port`           | port    | 3000                              | HTTP port                                        |
| `settings.bindAddress`    | string  | null                              | Full bind address (overrides port)               |
| `settings.databaseUrl`    | string  | `/var/lib/agent-harbor/db.sqlite` | Database URL                                     |
| `settings.deploymentMode` | enum    | auto-detected                     | "single-user" or "multi-tenant"                  |
| `settings.enableCors`     | bool    | false                             | Enable CORS headers                              |
| `secretsFile`             | path    | null                              | Path to secrets file (required for multi-tenant) |
| `tls.enable`              | bool    | false                             | Enable TLS/ACME                                  |
| `tls.acmeHost`            | string  | null                              | Domain for ACME certificate                      |

### Execution Settings

| Option                                        | Type   | Default | Description                 |
| --------------------------------------------- | ------ | ------- | --------------------------- |
| `settings.execution.allowedWorkspacePrefixes` | list   | []      | Allowed workspace paths     |
| `settings.execution.defaultAgent`             | string | null    | Default agent name          |
| `settings.execution.defaultModel`             | string | null    | Default model name          |
| `settings.execution.sandboxEnabled`           | bool   | true    | Enable sandbox execution    |
| `settings.execution.fsSnapshotsEnabled`       | bool   | true    | Enable filesystem snapshots |

### ACP Gateway Settings

| Option                | Type | Default | Description        |
| --------------------- | ---- | ------- | ------------------ |
| `settings.acp.enable` | bool | false   | Enable ACP gateway |
| `settings.acp.port`   | port | 8081    | ACP WebSocket port |

### Rate Limiting

| Option                                 | Type | Default | Description                |
| -------------------------------------- | ---- | ------- | -------------------------- |
| `settings.rateLimit.requestsPerSecond` | int  | 1       | Requests per second per IP |
| `settings.rateLimit.burstSize`         | int  | 10      | Burst size                 |

### `services.agent-harbor.load-balancer`

| Option              | Type   | Default | Description                |
| ------------------- | ------ | ------- | -------------------------- |
| `enable`            | bool   | false   | Enable the load balancer   |
| `domain`            | string | -       | Domain name (required)     |
| `backends`          | list   | []      | Backend servers (required) |
| `clientMaxBodySize` | string | "10m"   | Maximum request body size  |

#### Health Check Options

| Option                           | Type   | Default   | Description                       |
| -------------------------------- | ------ | --------- | --------------------------------- |
| `healthCheck.enable`             | bool   | true      | Enable health checks              |
| `healthCheck.timeout`            | string | "2s"      | Fail timeout (time before retry)  |
| `healthCheck.unhealthyThreshold` | int    | 3         | Failures before marking unhealthy |
| `healthCheck.path`               | string | "/health" | Health check endpoint path        |

#### Sticky Session Options

| Option                     | Type   | Default      | Description                      |
| -------------------------- | ------ | ------------ | -------------------------------- |
| `stickySession.enable`     | bool   | true         | Enable sticky sessions (ip_hash) |
| `stickySession.cookieName` | string | "ah_backend" | Cookie name (for future use)     |
| `stickySession.ttl`        | int    | 3600         | Cookie TTL in seconds            |

#### Rate Limiting Options

| Option                        | Type   | Default              | Description                |
| ----------------------------- | ------ | -------------------- | -------------------------- |
| `rateLimit.enable`            | bool   | true                 | Enable rate limiting       |
| `rateLimit.requestsPerSecond` | int    | 100                  | Requests per second per IP |
| `rateLimit.burst`             | int    | 200                  | Burst size                 |
| `rateLimit.zoneName`          | string | "agent_harbor_limit" | Rate limit zone name       |
| `rateLimit.zoneSize`          | string | "10m"                | Rate limit zone size       |

#### TLS Options

| Option           | Type   | Default        | Description                                       |
| ---------------- | ------ | -------------- | ------------------------------------------------- |
| `tls.enable`     | bool   | true           | Enable TLS/HTTPS                                  |
| `tls.acmeEmail`  | string | null           | Email for Let's Encrypt (required if TLS enabled) |
| `tls.minVersion` | enum   | "TLSv1.2"      | Minimum TLS version (TLSv1.2 or TLSv1.3)          |
| `tls.ciphers`    | string | strong-default | TLS cipher suite configuration                    |

#### Security Header Options

| Option                                | Type   | Default  | Description                   |
| ------------------------------------- | ------ | -------- | ----------------------------- |
| `securityHeaders.enable`              | bool   | true     | Enable security headers       |
| `securityHeaders.hsts`                | bool   | true     | Enable HSTS header            |
| `securityHeaders.hstsMaxAge`          | int    | 31536000 | HSTS max-age (1 year)         |
| `securityHeaders.xFrameOptions`       | string | "DENY"   | X-Frame-Options value         |
| `securityHeaders.xContentTypeOptions` | bool   | true     | Enable X-Content-Type-Options |
| `securityHeaders.xXssProtection`      | bool   | true     | Enable X-XSS-Protection       |

#### Monitoring Options

| Option                     | Type   | Default     | Description                      |
| -------------------------- | ------ | ----------- | -------------------------------- |
| `monitoring.enable`        | bool   | true        | Enable nginx-prometheus-exporter |
| `monitoring.port`          | port   | 9113        | Metrics endpoint port            |
| `monitoring.listenAddress` | string | "127.0.0.1" | Metrics listen address           |

## Security Considerations

### Single-User Mode

- No JWT authentication required for default tenant
- All requests scoped to tenant zero
- Suitable for personal/development use
- Should not be exposed to public internet

### Multi-Tenant Mode

- Requires JWT authentication for all endpoints
- Tenant ID extracted from JWT claims
- Must configure `secretsFile` with `AH_JWT_SECRET`
- Recommended for production deployments

### Hardening

The service runs with extensive systemd security hardening:

- DynamicUser disabled (uses dedicated service user)
- NoNewPrivileges enabled
- ProtectSystem=strict
- Private /tmp and /dev
- Restricted system calls
- No capabilities
- Read-only root filesystem (except state directory)

## PostgreSQL Backup and Recovery

### Backup Types

The module configures three types of backups:

- **Full backup**: Complete database backup (weekly on Sunday)
- **Differential backup**: Changes since last full backup (daily Mon-Sat)
- **Incremental backup**: Changes since last backup (every 6 hours)

### Recovery Procedures

#### Point-in-Time Recovery (PITR)

Restore database to a specific timestamp:

```bash
# Stop PostgreSQL service
sudo systemctl stop postgresql.service

# Restore to specific point in time
sudo -u postgres pgbackrest --stanza=agent-harbor --delta \
  --type=time --target="2026-02-09 12:30:00" restore

# Start PostgreSQL
sudo systemctl start postgresql.service
```

#### Latest Backup Restore

Restore from the most recent backup:

```bash
# Stop PostgreSQL
sudo systemctl stop postgresql.service

# Restore latest backup
sudo -u postgres pgbackrest --stanza=agent-harbor --delta restore

# Start PostgreSQL
sudo systemctl start postgresql.service
```

#### Verify Backup Integrity

Check backup status and history:

```bash
# Show backup information
sudo -u postgres pgbackrest --stanza=agent-harbor info

# Verify backup can be restored (without actually restoring)
sudo -u postgres pgbackrest --stanza=agent-harbor check
```

#### Manual Backup

Trigger a manual backup:

```bash
# Full backup
sudo -u postgres pgbackrest --stanza=agent-harbor --type=full backup

# Differential backup
sudo -u postgres pgbackrest --stanza=agent-harbor --type=diff backup

# Incremental backup
sudo -u postgres pgbackrest --stanza=agent-harbor --type=incr backup
```

### Monitoring Backups

Check backup timers:

```bash
# List backup timers
systemctl list-timers | grep pgbackrest

# Check specific timer status
systemctl status pgbackrest-full.timer
systemctl status pgbackrest-diff.timer
systemctl status pgbackrest-incr.timer
```

View backup logs:

```bash
# View backup service logs
journalctl -u pgbackrest-full.service
journalctl -u pgbackrest-diff.service
journalctl -u pgbackrest-incr.service
```

## Testing

### NixOS VM Test - PostgreSQL Module

Run the PostgreSQL module test:

```bash
# Build the test
nix build .#checks.x86_64-linux.ah-postgresql-test

# Run interactively
nix run .#checks.x86_64-linux.ah-postgresql-test.driverInteractive
```

The PostgreSQL test verifies:

- PostgreSQL installation and configuration
- Database and user creation
- Schema migrations
- Production performance settings
- PgBouncer connection pooling
- pgBackRest automated backups
- postgres_exporter monitoring
- SSL/TLS configuration
- WAL archiving and PITR support
- Data persistence across restarts

### NixOS VM Test - Access Point Module

Run the access point module test:

```bash
# Build the test
nix build .#checks.x86_64-linux.ah-access-point-test

# Run interactively
nix run .#checks.x86_64-linux.ah-access-point-test.driverInteractive
```

The access point test verifies:

- Service starts in both single-user and multi-tenant modes
- Database files are created correctly
- Health check endpoints respond
- JWT authentication is enforced in multi-tenant mode
- PostgreSQL backend works correctly
- PostgreSQL 16's administrator-owned pgcrypto foundation stays separate from
  the restricted application login that creates the product delivery worker;
  the VM requires its exact inert creator edge and only one worker-parent edge
- ACP gateway is accessible when enabled

### NixOS VM Test - Load Balancer Module

Run the load balancer module test:

```bash
# Build the test
nix build .#checks.x86_64-linux.ah-load-balancer-test

# Run interactively
nix run .#checks.x86_64-linux.ah-load-balancer-test.driverInteractive
```

The load balancer test verifies:

- nginx installation and configuration
- Load balancing across multiple backends
- Health checks remove unhealthy backends
- Sticky sessions (ip_hash) for stateful connections
- TLS termination with self-signed certificates
- TLS 1.2+ only (older versions rejected)
- HTTP to HTTPS redirect
- Security headers (HSTS, X-Frame-Options, etc.)
- Rate limiting configuration
- Prometheus metrics via nginx-prometheus-exporter
- WebSocket/SSE proxy configuration
- Backend connection keepalive

### Manual Testing

Start the service:

```bash
sudo systemctl start agent-harbor-access-point.service
```

Check status:

```bash
sudo systemctl status agent-harbor-access-point.service
```

View logs:

```bash
sudo journalctl -u agent-harbor-access-point.service -f
```

Test health endpoint:

```bash
curl http://localhost:3000/healthz
```

## Building the Package

Build the ah-rest-server binary:

```bash
nix build .#ah-rest-server
```

Run directly:

```bash
nix run .#ah-rest-server -- --help
```

## Deployment Examples

### Single Server Deployment

```nix
{
  services.agent-harbor.access-point = {
    enable = true;
    settings = {
      port = 3000;
      deploymentMode = "multi-tenant";
      execution.allowedWorkspacePrefixes = [ "/var/lib/agent-harbor/workspaces/" ];
    };
    secretsFile = config.sops.secrets."agent-harbor/secrets".path;
  };

  # Automatic workspace cleanup
  systemd.tmpfiles.rules = [
    "d /var/lib/agent-harbor/workspaces 0750 agent-harbor agent-harbor - -"
    "Z /var/lib/agent-harbor/workspaces 0750 agent-harbor agent-harbor - -"
  ];
}
```

### With Monitoring

```nix
{
  services.agent-harbor.access-point.enable = true;

  # Prometheus metrics (if implemented)
  services.prometheus.scrapeConfigs = [{
    job_name = "agent-harbor";
    static_configs = [{
      targets = [ "localhost:3000" ];
    }];
  }];
}
```

## Troubleshooting

### Service won't start

Check logs:

```bash
sudo journalctl -u agent-harbor-access-point.service -n 100
```

Verify configuration:

```bash
nix eval .#nixosConfigurations.yourhost.config.services.agent-harbor.access-point
```

### Database connection errors

Check database permissions:

```bash
ls -la /var/lib/agent-harbor/
sudo -u agent-harbor psql -d agent_harbor -c '\dt'
```

### JWT authentication errors

Verify secrets file is loaded:

```bash
sudo systemctl show agent-harbor-access-point.service --property=EnvironmentFile
```

Check if secret is accessible:

```bash
sudo -u agent-harbor cat /path/to/secrets/file
```

## References

- [Multi-Tenant Access Point Specification](../../../specs/Public/Multi-Tenant-Access-Point.status.org)
- [Database Schema Documentation](../../../specs/Public/Proposed-Database-Schema.md)
- [Agent Harbor Documentation](../../../README.md)
- [NixOS Module Options](https://search.nixos.org/options)

## Contributing

When modifying the NixOS module:

1. Update the module code in `ah-access-point.nix`
2. Add/update tests in `tests/ah-access-point-test.nix`
3. Update this README with new options/examples
4. Run the VM test to verify changes
5. Test deployment on a real NixOS system

## License

Copyright 2025 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
