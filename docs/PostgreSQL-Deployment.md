# PostgreSQL Production Deployment Guide

This document describes the configuration and deployment requirements for running Agent Harbor
with PostgreSQL as the backend database in production environments.

## Overview

Agent Harbor supports both SQLite (for development and single-user deployments) and PostgreSQL
(for production multi-tenant deployments). PostgreSQL provides:

- Better concurrent access handling
- Native connection pooling support
- JSONB for efficient JSON storage
- Native UUID type for tenant IDs
- Robust backup and recovery options
- Horizontal scaling via read replicas

## Requirements

### PostgreSQL Version

- **Minimum:** PostgreSQL 14
- **Recommended:** PostgreSQL 15 or 16

PostgreSQL 14+ is required for:

- Improved partitioning performance
- Better query planning
- Enhanced security features

### Hardware Recommendations

| Deployment Size                    | vCPU | Memory | Storage    | IOPS   |
| ---------------------------------- | ---- | ------ | ---------- | ------ |
| Small (<100 concurrent users)      | 2    | 4GB    | 50GB SSD   | 3000   |
| Medium (100-1000 concurrent users) | 4    | 16GB   | 200GB SSD  | 6000   |
| Large (1000+ concurrent users)     | 8+   | 32GB+  | 500GB+ SSD | 10000+ |

## Configuration

### Environment Variables

| Variable                     | Description                                        | Default | Required                  |
| ---------------------------- | -------------------------------------------------- | ------- | ------------------------- |
| `DATABASE_URL`               | PostgreSQL connection URL                          | -       | Yes                       |
| `DATABASE_SSL_MODE`          | SSL mode (prefer, require, verify-ca, verify-full) | prefer  | No                        |
| `DATABASE_SSL_ROOT_CERT`     | Path to SSL CA certificate                         | -       | For verify-ca/verify-full |
| `DATABASE_MAX_CONNECTIONS`   | Maximum pool connections                           | 50      | No                        |
| `DATABASE_MIN_CONNECTIONS`   | Minimum pool connections                           | 5       | No                        |
| `DATABASE_CONNECT_TIMEOUT`   | Connection timeout (seconds)                       | 10      | No                        |
| `DATABASE_STATEMENT_TIMEOUT` | Statement timeout (seconds)                        | 30      | No                        |

### Connection URL Format

```
postgres://username:password@hostname:5432/database_name?sslmode=require
```

Example:

```
postgres://agent_harbor:secret@db.example.com:5432/agent_harbor_prod?sslmode=require
```

### SSL Configuration

For production deployments, SSL is **required**. Configure SSL mode based on your security requirements:

| SSL Mode      | Description                       | Use Case                 |
| ------------- | --------------------------------- | ------------------------ |
| `disable`     | No SSL (NOT RECOMMENDED)          | Local development only   |
| `prefer`      | Use SSL if available              | Development              |
| `require`     | Require SSL, don't verify cert    | Internal networks        |
| `verify-ca`   | Require SSL, verify CA            | Production               |
| `verify-full` | Require SSL, verify CA + hostname | High-security production |

Example configuration in Rust:

```rust
use ah_local_db::{Database, PostgresConfig, SslMode};

let config = PostgresConfig::production()
    .with_ssl_mode(SslMode::VerifyFull)
    .with_ssl_root_cert("/etc/ssl/certs/ca-bundle.crt");

let db = Database::open_postgres(&database_url, &config).await?;
```

## Connection Pooling

Agent Harbor uses sqlx's native connection pooling. The default production configuration:

```rust
PoolConfig {
    min_connections: 5,      // Keep 5 connections warm
    max_connections: 50,     // Maximum 50 concurrent connections
    connect_timeout: 10,     // 10 second connection timeout
    max_lifetime: 1800,      // Recycle connections after 30 minutes
    idle_timeout: 600,       // Close idle connections after 10 minutes
}
```

### Pool Sizing Guidelines

- **max_connections** should be less than PostgreSQL's `max_connections` minus connections for
  other clients (monitoring, backups, etc.)
- Formula: `max_connections = (PostgreSQL max_connections - reserved) / num_app_instances`
- For most deployments, 20-50 connections per application instance is sufficient

### PostgreSQL Server Configuration

Add these settings to `postgresql.conf`:

```ini
# Connection limits
max_connections = 200
superuser_reserved_connections = 3

# Timeouts (match application settings)
statement_timeout = '30s'
idle_in_transaction_session_timeout = '60s'

# Performance tuning
shared_buffers = 256MB              # 25% of RAM for dedicated DB servers
effective_cache_size = 768MB        # 75% of RAM
work_mem = 16MB
maintenance_work_mem = 128MB

# WAL and checkpoints
wal_level = replica
max_wal_size = 2GB
min_wal_size = 512MB

# Logging (for debugging, adjust for production)
log_statement = 'none'              # or 'ddl' for schema changes only
log_min_duration_statement = 1000   # Log queries > 1 second
```

## Database Schema

Agent Harbor automatically runs migrations on startup. The PostgreSQL-specific migrations
are located in `crates/ah-local-db/migrations/postgres/`.

### Key Differences from SQLite

| Feature      | SQLite                  | PostgreSQL    |
| ------------ | ----------------------- | ------------- |
| Primary keys | `INTEGER AUTOINCREMENT` | `SERIAL`      |
| Timestamps   | `TEXT` (ISO 8601)       | `TIMESTAMPTZ` |
| JSON storage | `TEXT`                  | `JSONB`       |
| UUID columns | `TEXT`                  | `UUID`        |
| Boolean      | `INTEGER` (0/1)         | `BOOLEAN`     |

### Recommended Indexes

The migrations include performance indexes recommended in the M6 specification:

```sql
-- High-traffic query indexes
CREATE INDEX idx_tasks_tenant_created ON tasks(tenant_id, created_at DESC);
CREATE INDEX idx_sessions_tenant_started ON sessions(tenant_id, started_at DESC);
CREATE INDEX idx_audit_events_tenant_timestamp ON audit_events(tenant_id, timestamp DESC);
```

## Health Checks

Agent Harbor provides a database health check API for monitoring:

```rust
let health = db.health_check().await?;
if !health.is_healthy() {
    eprintln!("Database unhealthy: {:?}", health.error);
}
```

The health check returns:

- Connection status (healthy/unhealthy)
- Query latency
- Pool statistics (total connections, idle connections)

Use this for Kubernetes liveness/readiness probes:

```yaml
livenessProbe:
  httpGet:
    path: /healthz/db
    port: 8080
  initialDelaySeconds: 10
  periodSeconds: 30
readinessProbe:
  httpGet:
    path: /healthz/db
    port: 8080
  initialDelaySeconds: 5
  periodSeconds: 10
```

## Backup and Recovery

### Backup Strategy

1. **Continuous Archiving (WAL)**
   - Enable WAL archiving for point-in-time recovery
   - Configure `archive_mode = on` and set up archive destination

2. **Regular Backups**
   - Use `pg_dump` for logical backups
   - Use `pg_basebackup` for physical backups

### Backup Commands

```bash
# Logical backup (recommended for smaller databases)
pg_dump -Fc -d agent_harbor_prod > backup_$(date +%Y%m%d_%H%M%S).dump

# Restore from logical backup
pg_restore -d agent_harbor_prod backup_20260208_120000.dump

# Physical backup (for larger databases)
pg_basebackup -D /backup/path -Ft -z -P
```

### Backup Schedule

| Backup Type    | Frequency  | Retention |
| -------------- | ---------- | --------- |
| WAL archives   | Continuous | 7 days    |
| Full backup    | Daily      | 30 days   |
| Weekly backup  | Weekly     | 90 days   |
| Monthly backup | Monthly    | 1 year    |

### Encryption

- Enable SSL/TLS for all backup transfers
- Encrypt backup files at rest using AES-256
- Store encryption keys in a secure key management system

## Monitoring

### Key Metrics to Monitor

1. **Connection Pool**
   - Active connections
   - Idle connections
   - Connection wait time

2. **Query Performance**
   - Query latency (p50, p95, p99)
   - Slow query count
   - Statement timeout count

3. **Database Health**
   - Transaction rate
   - Locks and deadlocks
   - Disk usage and growth rate

### PostgreSQL Monitoring Queries

```sql
-- Active connections by application
SELECT application_name, count(*)
FROM pg_stat_activity
WHERE state = 'active'
GROUP BY application_name;

-- Long-running queries
SELECT pid, now() - pg_stat_activity.query_start AS duration, query
FROM pg_stat_activity
WHERE (now() - pg_stat_activity.query_start) > interval '1 minute'
  AND state != 'idle';

-- Table sizes
SELECT relname, pg_size_pretty(pg_total_relation_size(relid))
FROM pg_catalog.pg_statio_user_tables
ORDER BY pg_total_relation_size(relid) DESC;
```

## Troubleshooting

### Common Issues

1. **Connection Pool Exhaustion**
   - Symptom: "connection pool exhausted" errors
   - Solution: Increase `max_connections` or reduce connection hold time

2. **SSL Connection Failures**
   - Symptom: "SSL error" or "certificate verify failed"
   - Solution: Verify SSL mode and certificate paths

3. **Statement Timeout**
   - Symptom: "statement timeout" errors
   - Solution: Optimize slow queries or increase timeout

4. **Migration Failures**
   - Symptom: "migration failed" on startup
   - Solution: Check PostgreSQL logs, ensure schema permissions

### Diagnostic Commands

```bash
# Check PostgreSQL status
pg_isready -h hostname -p 5432

# View active connections
psql -c "SELECT * FROM pg_stat_activity WHERE datname = 'agent_harbor_prod';"

# Check migration status
psql -c "SELECT * FROM _sqlx_migrations ORDER BY installed_on DESC LIMIT 5;"
```

## Security Considerations

1. **Credentials**
   - Never store database passwords in code or version control
   - Use environment variables or secret management systems
   - Rotate credentials regularly

2. **Network Security**
   - Use private networks or VPN for database access
   - Configure `pg_hba.conf` to restrict access by IP
   - Enable SSL for all connections

3. **Privileges**
   - Create a dedicated database user for the application
   - Grant only necessary privileges (avoid SUPERUSER)
   - Use separate users for migrations and runtime

4. **Audit Logging**
   - Enable pgAudit for comprehensive logging
   - Log authentication failures
   - Monitor for unusual query patterns

## Further Reading

- [PostgreSQL Documentation](https://www.postgresql.org/docs/)
- [sqlx Connection Pool Documentation](https://docs.rs/sqlx/latest/sqlx/pool/struct.Pool.html)
- [PostgreSQL SSL Documentation](https://www.postgresql.org/docs/current/libpq-ssl.html)
- [PostgreSQL Backup Documentation](https://www.postgresql.org/docs/current/backup.html)
