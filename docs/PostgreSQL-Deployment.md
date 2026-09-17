# PostgreSQL Production Deployment Guide

<!-- cspell:words ahpr libpq -->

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

The managed real-hosted migration/serving split requires PostgreSQL 16+ so its
one-shot cleanup can synchronously prove every privileged database backend has
terminated before the migration process exits.

### Hardware Recommendations

| Deployment Size                    | vCPU | Memory | Storage    | IOPS   |
| ---------------------------------- | ---- | ------ | ---------- | ------ |
| Small (<100 concurrent users)      | 2    | 4GB    | 50GB SSD   | 3000   |
| Medium (100-1000 concurrent users) | 4    | 16GB   | 200GB SSD  | 6000   |
| Large (1000+ concurrent users)     | 8+   | 32GB+  | 500GB+ SSD | 10000+ |

## Configuration

### Self-Hosted Environment Variables

| Variable                     | Description                                        | Default | Required                  |
| ---------------------------- | -------------------------------------------------- | ------- | ------------------------- |
| `DATABASE_URL`               | PostgreSQL connection URL                          | -       | Yes                       |
| `DATABASE_SSL_MODE`          | SSL mode (prefer, require, verify-ca, verify-full) | prefer  | No                        |
| `DATABASE_SSL_ROOT_CERT`     | Path to SSL CA certificate                         | -       | For verify-ca/verify-full |
| `DATABASE_MAX_CONNECTIONS`   | Maximum pool connections                           | 50      | No                        |
| `DATABASE_MIN_CONNECTIONS`   | Minimum pool connections                           | 5       | No                        |
| `DATABASE_CONNECT_TIMEOUT`   | Connection timeout (seconds)                       | 10      | No                        |
| `DATABASE_STATEMENT_TIMEOUT` | Statement timeout (seconds)                        | 30      | No                        |

The combined `DATABASE_URL` path is retained for ordinary self-hosted
deployments. The managed real-hosted plane uses a stricter process boundary:

| Process                  | Required variables                                                                                                                                             |
| ------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `ah-migrate` one-shot    | `AH_MIGRATION_DATABASE_URL`, `AH_ORG_CONTEXT_HMAC_KEY`, and, only for `legacy-signed-context`, `AH_ROLLOUT_AUTHORIZATION_FILE` plus `AH_ROLLOUT_EVIDENCE_FILE` |
| `ah-rest-server` serving | `AH_SERVING_DATABASE_URL`, `AH_WORKER_DATABASE_URL`, `AH_MAINTENANCE_DATABASE_URL`, and `AH_ORG_CONTEXT_HMAC_KEY`                                              |
| `ah-admin-api` serving   | `AH_SERVING_DATABASE_URL`, `AH_ORG_CONTEXT_HMAC_KEY`, `ADMIN_API_BEARER_TOKENS`, and optional `PORTAL_API_SESSION_TOKENS`                                      |

`DATABASE_URL`, `AH_DATABASE_URL`, and every migration/owner alias are forbidden
in the real-hosted serving process. The serving URL authenticates directly as
the request role, the worker URL as the product-owned
`ah_session_delivery_worker` login, and the maintenance URL as a distinct
non-owner JIT login. The delivery login inherits the audited `ah_worker` role
so existing platform schedulers remain compatible, while the platform role is
not granted membership in the delivery role and therefore gains no authority
over the product journal. Migration creates the LOGIN role with every privileged
bit disabled, rejects an existing role with any elevated bit, and converges its
LOGIN/INHERIT attributes and exact operational membership without requiring the
constrained migration principal to administer superuser-only role attributes.
PostgreSQL 16 may retain at most one implicit creator edge on the delivery role:
it must be `ADMIN TRUE, INHERIT FALSE, SET FALSE` and granted by a superuser, so
it permits migration administration but conveys no serving authority. Zero such
edges remains valid for superuser-created roles and older PostgreSQL versions;
every other member edge is removed or rejected.
It never sets a password; operators must provision
its password, client certificate, or managed-database identity out of band and
place that direct credential in `AH_WORKER_DATABASE_URL`. No database DSN is accepted
in `ah-migrate` command-line arguments or rendered by the hosted NixOS module
into the Nix store. Both disjoint environment files must carry the same exactly
32-byte organization-context HMAC key (hex or base64). Migration installs the
database verifier for that key; prepared serving rejects a different key before
binding. The key is never read from TOML or logged through configuration debug
output. The Admin API consumes its request-role identity and keys from its own
runtime `servingSecretsFile`; its NixOS module does not accept or render a DSN.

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

Ordinary self-hosted `Database::open_postgres` callers continue to run migrations
on startup. Real-hosted production does not: a hardened `ah-migrate` systemd
one-shot prepares the product schema first and then calls the platform
migration-only API; the serving process uses `connect_existing_postgres` plus
the prepared-serving platform API and performs no DDL.

The PostgreSQL-specific product migrations are located in
`crates/ah-local-db/migrations/postgres/`. The migrator requires an explicit OT8
phase with no default:

- `legacy-signed-context` is the policy-only first bridge for the exact released
  product `61d73a7ae69438890930731ffc0bfa55bd196d15` and platform
  `3536c2efdbb97a6530ec2e6a2b127303c17a6bd3` catalogs. It installs signed
  organization context without running product migrations or recording new
  SQLx metadata. It is accepted only after the independently authorized rollout
  ledger described below validates.
- `schema-only-expansion` adds the tenants/orgs compatibility schema while
  leaving rename metadata absent, preserving restart/rollback for the exact old
  embedded migration manifest.
- `full-current` records the authorized rename and applies later migrations;
  select it only after old rollback targets are retired, or for a fresh install
  with no old fleet.

### Exact-legacy bridge artifact

The Linux flake output
`ahpr-m01-legacy-signed-context-bridge` is the reproducible outer artifact for
the first rollout stage. It evaluates the exact product flake at
`61d73a7ae69438890930731ffc0bfa55bd196d15` with that flake's historical locked
dependency graph. The historical flake's platform input is independently
cross-checked against the outer lock's exact
`3536c2efdbb97a6530ec2e6a2b127303c17a6bd3` source and NAR hash. The installed
`share/agent-harbor/ahpr-m01-bridge-artifact.json` is the machine-readable
source, command, topology, and later evidence contract.

The artifact exposes two fixed historical serving entry points:
`ah-legacy-access-point` invokes the product fleet/access-point role with a
fixed `--no-rest` before caller arguments, and
`ah-legacy-executor-gateway` invokes the dedicated executor-gateway role. Both
require `AH_GATEWAY_DATABASE_URL` to name PostgreSQL, require an explicit
`--fleet-listen`, exactly one explicit `--server-identity files|spiffe`, and a
syntax-constrained nonempty `AH_NODE_ID`. Files mode requires exactly one
certificate, key, and verification CA; SPIFFE mode requires exactly one socket
and server ID. Cross-mode material, duplicate identity arguments, and the
historical in-process CA-signing-key path are rejected. The wrappers also
reject development identity, REST/database selection on the command line, the
optional HTTP CONNECT proxy surface, REST override variables, known
database-owner aliases, and libpq credential variables. They reach the shared
production catalog only through the historical
`Database::connect_existing_postgres` path. The historical access-point also
retains its local SQLite control-plane database and may migrate that local
file; the bridge prohibition is specifically against any startup migration or
schema expansion of the production PostgreSQL catalog.

The exact binary validates the selected files/SPIFFE mode's paths, PEM
contents, SPIFFE ID, and Workload API response when it starts; the outer wrapper
does not read the secret material. `AH_NODE_ID` is supplied by deployment, not
derived or attested by the wrapper, so rollout evidence must bind that value to
the expected node, process, and artifact identity.

Neither exact historical serving role implements signed organization-context
generation. Their environment must not contain `AH_ORG_CONTEXT_HMAC_KEY`, and
they must not be assumed functional after `legacy-signed-context` commits. That
cutover is therefore the rollback limit for this artifact unless a separate,
reviewed compatibility mechanism is proven first.

This artifact is not the commercial HTTP/WebUI plane. In particular it does
not expose the legacy `ah-platform-access-point`, whose startup is migration
capable. The access-point wrapper forces its otherwise-default REST listener
off; the dedicated gateway also disables REST internally. The access-point
still runs its historical local ACP/control/recording services, but it cannot
serve the WebUI and does not prove that the current Admin API or WebUI is
available. Its drop-in `ah-migrate` wrapper permits only value-free two-file
credential preflight and `run --phase legacy-signed-context`;
`schema-only-expansion` and `full-current` are unavailable from this artifact.

The pre-cutover rollout ledger requires artifact identity, connect-existing
startup, and health for every process. Each executor gateway additionally
requires successful authorized QUIC and cross-organization-denial probes.
`signed-org-context` is forbidden in this input ledger because the old
processes cannot produce it before the policy exists. After the policy-only
cutover commits, use an external restricted-role PostgreSQL policy probe: a
valid HMAC-signed organization context must work, while an unsigned or altered
context must remain invisible. Bind one result to each of the four
already-authorized node/process/artifact observations, its NAR digest, the
exact refs, and a new observation window. The old processes cannot supply this
probe. This is retained production outcome evidence; it must not be fed back as
evidence that self-authorizes the already completed cutover.

### Legacy signed-context authorization and evidence

`legacy-signed-context` must receive two distinct canonical JSON documents. The
authorization document is the operator decision; the evidence document is only
an observation and cannot authorize itself. Their paths are supplied through
`AH_ROLLOUT_AUTHORIZATION_FILE` and `AH_ROLLOUT_EVIDENCE_FILE`. Both files must
be regular, nonempty, at most one MiB, single-link, non-executable, not writable
by group/other, and owned by root or the migration process's effective UID.
Symlinks are refused, and the same opened handle is checked before and after its
contents are read. Common safe modes are `0400`, `0440`, `0444`, `0600`, `0640`,
and `0644`.

Both documents use unique-key RFC 8785 canonical JSON restricted to ASCII
strings, exactly interoperable I-JSON integers (absolute value at most
2^53−1), booleans, arrays, objects, and null. The authorization pins the
SHA-256 digest of the canonical evidence payload, an observation window, the
exact product/platform refs, and each required process identity, artifact
digest, and probe set. The evidence must report zero unsigned legacy processes
and exactly this topology, with no missing, duplicate, or additional process:

| Node                            | Role             |
| ------------------------------- | ---------------- |
| `agent-harbor-prod-001`         | access point     |
| `agent-harbor-prod-002`         | access point     |
| `agent-harbor-prod-gateway-001` | executor gateway |
| `agent-harbor-prod-gateway-002` | executor gateway |

Every observed artifact and ref must match its authorization, and its probe set
must match the binary's exact pre-cutover role set with every result true:
access points require `artifact-identity`, `connect-existing`, and `health`;
executor gateways additionally require `quic-authorized` and
`quic-cross-org-denied`. `signed-org-context` is deliberately not admissible in
either input document. Validate and protect the final documents as deployment
inputs; do not derive authorization from the observed fleet or place either
document in an application release artifact. Collect the signed-context result
only after commit through the external restricted-role policy probe described
above.

Only after that validation succeeds does the one-shot open a single-connection
owner pool, acquire the SQLx migration advisory lock, and begin one
repeatable-read transaction. The product admission authenticates the complete
shared catalog (including the exact byte-sealed legacy platform SQL) before the
platform API installs and independently authenticates the HMAC-verifying
signed-context layer. Commit occurs only if both halves succeed; any error is
immediately rolled back, and the privileged backend must be synchronously gone
before the process exits. A same-key retry is supported. A different key,
catalog drift, or unsafe/non-canonical rollout document fails closed.

This implementation and its tests are not production evidence. The production
authorization/evidence documents, exact artifact observations, and completed
cutover must be collected and retained by the deployment workflow.

> **Current rollout blockers:** reviewed current platform revision
> `dea67a128b95cb5b891a6b27c7d654e1d66c33b6` includes pre-rename `users`
> compatibility and now owns the exact product security registries: 21 optional
> tenant-scoped relations, 19 explicit cross-org worker RLS relations, and three
> justified direct non-RLS worker relations. The product one-shot applies and
> attests that authoritative policy/grant layer, and migration plus prepared
> serving consume the same explicit HMAC key. Prepared boot fails closed on a
> wrong key. Normal server exit and post-composition bind failures also close the
> product pools, invoke the platform cell's structured shutdown, and join its
> sweepers.
>
> Signed transaction propagation is complete for that exact 21/19/3 registry.
> Registered request stores derive organization authority from authenticated or
> resource-parent context, open one transaction, and install context only through
> the typed platform signer and HMAC-verifying `SECURITY DEFINER` setter.
> Registered supervisors use explicitly separate background stores; request
> stores cannot invoke their cross-org operations. PostgreSQL without a signer
> fails closed, and no store rediscovers authority from process globals, payload
> tenant identifiers, raw `SET LOCAL`, or unsigned custom GUCs.
>
> Deployment is still blocked on the next catalog/authority slice. The Admin
> portal's required `audit_events` write and its tenant/quota/usage reads, plus
> global admin operations, still use raw-pool tables that have not been ported.
> The mandatory
> `hosted_admin_portal_lifecycle_is_postgres_native_and_cross_org_closed` test is
> owner-backed SQL-portability evidence, not proof of the production
> `AdminApiState::for_database` constructor. A separate mandatory request-role
> test proves only the two registered Admin relations (`api_keys` and
> `support_tickets`) and deliberately stops before the audit write that has not
> been ported.
> Broader product stores and the disabled GitHub, WhatsApp, auto-approval, and
> optional-install supervisors also remain unavailable until their schema,
> signed-transaction, policy, dialect, and restricted-role contracts land.
> After those changes, rerun the complete restricted-role boot/runtime suite
> with no permission, missing-relation, or detached-task errors.
>
> Rollout order is strict: deploy and observe the exact signed-context bridge
> artifacts; independently authorize the final four-process ledger; run
> `legacy-signed-context`; then run `schema-only-expansion`. Execute the exact
> pinned pre-rename and current serving binaries against that same expanded
> catalog before choosing `full-current`. Select `full-current` only after old
> rollback targets are retired, and remove the dual schema only in a later
> forward migration.
>
> Mixed-version evidence remains separate: execute the exact pinned pre-rename
> and current serving binaries against the same expanded catalog before
> choosing `full-current`.
> Library tests using exact embedded migration manifests prove catalog
> compatibility, but are not substitutes for that serial fleet exercise.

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
   - Symptom: `agent-harbor-migrate.service` fails and serving remains stopped
   - Solution: Check the one-shot unit and PostgreSQL logs; verify the explicit
     OT8 phase and migration-role schema permissions. Do not bypass the serving
     unit's `Requires` dependency.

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
   - Keep the schema-owner credential only in the one-shot migration file
   - Use a direct non-owner request login for HTTP serving
   - Use a distinct non-owner worker login for tenant-global background work
   - Use a third non-owner maintenance/JIT login; never reuse request or worker
   - Run the credential-file preflight as a release blocker before migration and serving

4. **Audit Logging**
   - Enable pgAudit for comprehensive logging
   - Log authentication failures
   - Monitor for unusual query patterns

## Further Reading

- [PostgreSQL Documentation](https://www.postgresql.org/docs/)
- [sqlx Connection Pool Documentation](https://docs.rs/sqlx/latest/sqlx/pool/struct.Pool.html)
- [PostgreSQL SSL Documentation](https://www.postgresql.org/docs/current/libpq-ssl.html)
- [PostgreSQL Backup Documentation](https://www.postgresql.org/docs/current/backup.html)
