# PostgreSQL Production Deployment Guide

<!-- cspell:words ahpr libpq LUKS Patroni KMIP -->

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

| Process                      | Required variables                                                                                                                                                      |
| ---------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `ah-migrate` one-shot        | `AH_MIGRATION_DATABASE_URL` and `AH_ORG_CONTEXT_HMAC_KEY`                                                                                                               |
| `ah-rest-server` serving     | `AH_SERVING_DATABASE_URL`, `AH_WORKER_DATABASE_URL`, `AH_MAINTENANCE_DATABASE_URL`, `AH_ORG_CONTEXT_HMAC_KEY`, `AH_SDK_TOKEN_HMAC_KEY` and `AH_EXECUTOR_CREDENTIAL_KEY` |
| `ah-admin-api` serving       | `AH_SERVING_DATABASE_URL`, `AH_ORG_CONTEXT_HMAC_KEY`, `ADMIN_API_BEARER_TOKENS`, and optional `PORTAL_API_SESSION_TOKENS`                                               |
| `ah server executor-gateway` | `AH_GATEWAY_DATABASE_URL` (the `ah_executor_gateway` login), `AH_EXECUTOR_CREDENTIAL_KEY` and, recommended, a stable `AH_NODE_ID`                                       |

`DATABASE_URL`, `AH_DATABASE_URL`, and every migration/owner alias are forbidden
in the real-hosted serving process. The serving URL authenticates directly as
the request role, the worker URL as the product-owned
`ah_session_delivery_worker` login, and the maintenance URL as a distinct
non-owner JIT login. The delivery login inherits the audited `ah_worker` role
so existing platform schedulers remain compatible, while the platform role is
not granted membership in the delivery role and therefore gains no authority
over the product journal. The platform's hosted cell opens the same worker URL
a second time, with `SET ROLE ah_worker` on every connection, for the
organization-deletion sweeper: it reads the open deletion jobs of every
organization there (and nothing else, through a SELECT-only policy), then
drives each job on the request login signed for that job's organization. The
boot refuses a worker URL that is the request or maintenance login, or that
cannot become `ah_worker`. Migration creates the LOGIN role with every privileged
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
place that direct credential in `AH_WORKER_DATABASE_URL`.

The executor-gateway pool (`ah server executor-gateway`, Durable-Execution-State-and-HA.md
§4) runs as a third product-owned login, `ah_executor_gateway`, named by
`AH_GATEWAY_DATABASE_URL`. Migration creates it the same way (LOGIN, every
privileged bit disabled, no password, at most the one inert creator edge) but
with NOINHERIT and no parent role at all: unlike the delivery login it does not
inherit `ah_worker`, whose cross-organization authority spans sessions, tasks,
channel secrets and tenant data keys. It holds exactly the gateway's control
plane — `server_nodes` (SELECT/INSERT/UPDATE), `executor_gateways`
(SELECT/INSERT/UPDATE: its ownership leases, one per executor id and
organization, a relation the request role cannot touch at all), read-only
by-serial `issued_svids` lookups, `commands` SELECT/DELETE plus UPDATE of the
claim and result columns only, and `executor_features` SELECT/INSERT/DELETE
plus UPDATE of the `health`, `health_detail` and `updated_at` columns only;
on the relations under row-level security it reads and
writes through constant `true` policies scoped to it. The gateway refuses to
start on any other login (its startup probe checks every one of these
privileges), and the hosted REST server refuses to start when the login or its
privileges drift. Provision its credential out of band exactly like the
delivery login's.

The serving process also needs two deployment-shared keys, each exactly 32
bytes as hex or base64, the same on every replica, read only from the
environment and never logged; it refuses to start without either:

- `AH_SDK_TOKEN_HMAC_KEY` signs the task-scoped SDK tokens a manager harness
  presents (`Authorization: AhSdkToken`), so a token any replica minted
  verifies on every replica and after a restart. Changing it invalidates the
  outstanding tokens.
- `AH_EXECUTOR_CREDENTIAL_KEY` seals the credentials of an executor command
  into the single-use grant the command references
  (Durable-Execution-State-and-HA.md §4, "No long-lived secrets in durable
  payloads"). Every executor gateway needs the same key to open a grant its
  executor redeems, and `ah server executor-gateway` refuses to start without
  it. The database never holds it. Changing it makes the grants of commands
  still in flight unredeemable, so those runs fail rather than start without
  their credentials. The hosted NixOS module provisions it for the REST
  units only: no current deployment definition runs the dedicated gateway,
  so whatever starts `ah server executor-gateway` must supply the same value
  in the gateway's environment
  (`issues/2026-10-15-no-current-deployment-definition-provisions-the-executor-gateways-credential-key.org`).

Neither key, nor `AH_ORG_CONTEXT_HMAC_KEY`, can be rotated in place yet: each
process accepts exactly one value per key
(`issues/2026-10-15-the-hosted-deployment-keys-cannot-be-rotated-in-place.org`).

The gateway login's control plane also covers `executor_credential_grants`:
SELECT, and UPDATE of the `sealed_bundle` and `redeemed_at` columns only (the
burn), through a constant `true` policy scoped to it. The delivery login
installs and deletes grants; the request login holds nothing on them.

No database DSN is accepted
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
`crates/ah-local-db/migrations/postgres/`; their policy (immutable, forward-only,
pinned) is in [Database-Migrations.md](Database-Migrations.md). The migrator
requires an explicit phase with no default, and `full-current` is the only
phase:

- `full-current` drops and recreates a database that was migrated by the
  retired pre-genesis migration chain (recognizable by its `_sqlx_migrations`
  table), applies the complete current product migration set, then runs the
  platform's authoritative migration. It is idempotent on a current database.

The former `legacy-signed-context` and `schema-only-expansion` phases, the
`ahpr-m01-legacy-signed-context-bridge` artifact, the rollout
authorization/evidence documents and the tenants/orgs mixed-version
compatibility schema existed to upgrade pre-release hosted databases in place
across a rolling deployment. They were removed together with the incremental
migration chain: such databases are recreated from the genesis migration
instead, so there is no mixed-version window to bridge.

When the migration role may not drop the legacy database (it is not the
database owner or a superuser), the one-shot fails closed and its log carries
the exact statements to run as a superuser while connected to the maintenance
database:

```sql
SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '<db>' AND pid <> pg_backend_pid();
DROP DATABASE "<db>" WITH (FORCE);
CREATE DATABASE "<db>" WITH OWNER "<owner>" TEMPLATE template0 ENCODING '<enc>' LC_COLLATE '<collate>' LC_CTYPE '<character-type>';
```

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

## Moving a hub from SQLite to PostgreSQL

A hub that runs on SQLite (`daemon.sqlite`, SQLCipher-encrypted) moves to
PostgreSQL with `ah server db migrate`
([specs/CLI/server.md](../specs/CLI/server.md#ah-server-db-migrate)). The
cutover is one planned stop. Its length is the deployment's own bound, set by
a rehearsal on a copy (FHA-AREQ5): if the rehearsal exceeds the bound, the
cutover does not run.

### What the tool guarantees

- It opens the SQLite file the way the server does, with the daemon key from
  the keychain or the key file beside the database. A wrong or missing key
  stops it before PostgreSQL is touched.
- It refuses before writing anything, naming each problem: a table or column
  it has no rule for, a type it cannot convert, rows in a table PostgreSQL
  does not have, rows that reference missing parents. `--accept-unmigrated`
  names tables whose rows are left behind knowingly.
- It copies by primary key and content hash, deletes what the source no longer
  has, moves serial sequences past the copied ids, and with `--verify`
  compares every table's count and content hash on both sides.
- A run that stops is resumed by running it again.

### What the devices send while the hub is stopped

The cutover stops the hub; the devices keep working. What each device sends
its hub waits on the device and goes when the hub is back. `ah server db
migrate` opens the new hub's cutover window before that hub serves any device
([specs/Durable-Execution-State-and-HA.md](../specs/Durable-Execution-State-and-HA.md)
§ 10, "The cutover window"): until the copy is verified, the new hub answers
an upload whose session it does not hold yet `503` `hub_cutover`, which the
devices retry, instead of a refusal they would give up on. For a cutover done
by hand, open it with `ah server cutover open --until <time>` and close it
with `ah server cutover close`. Set `[hub] cutover-buffer`
([specs/Configuration.md](../specs/Configuration.md)) on the devices to at
least the cutover bound.

| Stream                                                                                           | Where it waits while the hub is stopped                                                                                                                                                    | Its bound, and past it                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     | Class          |
| ------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------- |
| Recording frames to each `[servers.<name>]` server (`direct_upstream`; how fleet devices upload) | the session's `events.ahr` on the device; what each server acknowledged is kept beside it (`upstream/<server>.json`), so nothing is held in memory and a daemon restart resumes            | none: network errors, `5xx` (the hub's `503` `hub_cutover` during the cutover window included) and `401` (the device's own credential) are retried without a limit; a `404` re-registers the session and re-sends it from the first record, for `cutover-buffer`; past it, the session's upload stops (reason `cutover`) until the daemon restarts, which resumes it from the acknowledged record; a `403` and the other refusals give it up (reason `permanent` or `bounded`, not retried at a restart); each shows as an `upload-stopped` marker                                                                                                                                                                         | (a) durable    |
| Recording frames from a `--remote-server` daemon (`AhrUploader`)                                 | the session's upload spool on the device (`events.ahr.upload.*`, the exact frames, with the last acknowledged one in `events.ahr.uploaded`); at most 4096 frames or 16 MiB of it in memory | none: network errors and `5xx` (`503` `hub_cutover` included) are retried without a limit; a `404`, and a `401` its token's renewal does not cure, are retried for `cutover-buffer`, then the session's upload stops (reason `cutover`, an `upload-stopped` marker naming the spool) and a daemon restart sends what the spool holds; a `403` gives it up; with the spool full (a full disk) and the queue at its bound, the newest frames are dropped, counted in `events.ahr.upload-dropped` and an error log. A device under a third-party grant keeps no spool: its queue has the same bound, past which the newest frames are dropped and counted the same way, and a restart during the stop loses its unsent frames | (a) durable    |
| Session import (`ah session import --upload`)                                                    | the agents' native session files and the import's per-file state                                                                                                                           | none: the next run uploads what the stopped one did not                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    | (a) durable    |
| Account limits from the device's daemon                                                          | the daemon's database, sent past an acknowledged cursor                                                                                                                                    | none: re-sent when the hub is back                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         | (a) durable    |
| Account-limit observations from an LLM proxy                                                     | a bounded buffer in the proxy's memory                                                                                                                                                     | snapshots of limit windows: the next response observes them again                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          | (c) refreshing |
| Usage records from an LLM proxy                                                                  | the proxy's backlog, kept in a file across restarts                                                                                                                                        | 32,768 records or 32 MiB (about seven hours at a measured rate); past it the oldest are dropped and counted, and the device falls back to the agent's transcript, marked partial                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           | (b) bounded    |

Class (c) streams carry the latest state of something the sender observes
again on its own, so a stop delays their freshness and loses nothing that
matters after it. A device daemon restarted while the hub is stopped loses
nothing in class (a), with one exception: a `--remote-server` daemon under a
third-party grant keeps its unsent frames in memory only (their payloads may
not be kept on disk), so avoid restarting such a daemon during the cutover.

If the cutover outlasted `cutover-buffer`, some devices' uploads stopped: each
such session has an `events.ahr.upload-stopped` file beside its recording on
the device, naming the hub's answer, with the reason `cutover`. Once the hub is serving again, restart
the `ah` daemon on those devices (through the service that runs it, or by
stopping it and letting the next `ah` command start it): it sends each
stopped session from the hub's last acknowledged record and removes the file
once the hub accepts it. Nothing needs deleting by hand.

Breakage reports go to the maintainers' ingest endpoint, not the hub, and a
cutover does not touch them.

### The rehearsal (on a copy, never on the production database)

Each deployment runs this on a copy of its own database, on a bench host it
has agreed for the purpose, before its cutover.

1. **Copy a backup to the bench host.** Use the hub's latest consistent backup
   (`ah server backup-database` output, or the hourly snapshot). An encrypted
   backup needs the production daemon key: copy the key file beside the copy,
   mode 0600, owned by the account that runs the tool, to the agreed bench host
   only, and delete it together with the copy when the rehearsal ends. Nothing
   else of production goes to the bench host.
2. **Full copy, while the source "serves".** Into an empty PostgreSQL database
   on the bench:

   ```bash
   PGPASSWORD=... ah server db migrate --from /bench/daemon.sqlite \
     --to 'postgres://hub@bench-db:5432/hub?sslmode=verify-full&sslrootcert=/bench/ca.crt' \
     --verify --json > full-copy.json
   ```

   Record the per-table times (`tables[].elapsed_ms`).

3. **An hour of synthetic writes.** Start a hub on the bench copy (SQLite) and
   drive it with the hot-path harness (`bench/hub-hot-paths/`) for an hour, so
   the copy diverges as production would between the backup and the cutover.
4. **The cutover, measured.** Note the watermark (the instant the full copy's
   source was taken), stop the bench hub, and time the step from the stop to a
   healthy hub on PostgreSQL:

   ```bash
   ah server db migrate --from /bench/daemon.sqlite --to '<url>' \
     --delta-since <watermark> --verify --json > delta.json
   # then start the hub with AH_HUB_POSTGRES_URL and wait for /api/v1/healthz
   ```

   The stop-to-healthy time, with the per-table times of `delta.json`, is the
   measured cutover length. With the default rule (a full comparison) every
   table is read on both sides, so the delta scales with the database's size,
   not with the hour's writes. FHA-M2 drops the legacy history tables first,
   which shrinks a production database by about 41 GB.

5. **The rollback.** Write to the PostgreSQL hub for a few minutes, stop it,
   then copy back into a copy of the SQLite file kept from step 4 and start
   the hub on SQLite:

   ```bash
   ah server db migrate --reverse --from /bench/daemon.sqlite.rollback --to '<url>' --verify
   ```

6. **Clean up.** Delete the database copies, the key file and the bench
   PostgreSQL database.

The deployment's cutover runs steps 2 and 4 against production, with the
bound the rehearsal measured. It keeps the SQLite files, read-only, for the
rollback window it has chosen.

## Encryption at rest

**Recommended for high-availability setups: PostgreSQL without
database-level encryption, on dedicated hosts.** In an HA setup, the hub
replicas and the database run on dedicated hosts where no user runs other
software. The threat that database-level encryption addresses, other
software on the same machine reading the hub's data, is absent there, so
the database is not encrypted at the database level, and search uses
PostgreSQL's own full-text search. What such a deployment still needs:

- disk encryption (LUKS2) under the data directory, the WAL and the backup
  staging, unlocked at boot from a key the host holds;
- backups encrypted by the backup tool (pgBackRest `repo-cipher`) with a
  separate key;
- TLS with `verify-full` between the hub and the database, for replication
  and for backups.

**Single-host setups keep SQLCipher.** A self-hosted, single-node hub on
SQLite shares its machine with the user's other software. There SQLCipher
encrypts the database pages, so other software that can read the file still
cannot read the data without the hub's key.

**Optional: storage-level encryption, for HA deployments that cannot
dedicate their database hosts.** Percona Server for PostgreSQL with the
`pg_tde` extension is the SQLCipher analogue on PostgreSQL. Tables using the
`tde_heap` access method, their indexes and the WAL are encrypted on disk,
and the keyed server reads plaintext. It works with Patroni streaming
replication, with pgBackRest (using Percona's `pg_tde_archive_decrypt` and
`pg_tde_restore_encrypt` wrappers, plus repository encryption) and with
PostgreSQL's full-text search. Its limits: the system catalogs and the
temporary files that spill past `work_mem` stay unencrypted, it needs
Percona's patched server, and Percona recommends an external key manager
(Vault, OpenBao or KMIP) over its key-file provider for production.

The requirements are FHA-AREQ6 and FHA-AREQ15 in
[`specs/Durable-Execution-State-and-HA.md` § 10](../specs/Durable-Execution-State-and-HA.md#10-hub-high-availability-on-postgresql).

## High availability: the NixOS database pair

The hub's highly available database (FHA-AREQ2, FHA-AREQ6, FHA-AREQ12) is
three NixOS modules. Placing them on hosts, and naming those hosts, is the
deployment's work.

| Host                       | Module                                                                           | Runs                                                                                                  |
| -------------------------- | -------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------- |
| each of two database hosts | `services.agent-harbor.hub-database` and `services.agent-harbor.hub-etcd`        | PostgreSQL 17 under Patroni, an etcd member, pgBackRest                                               |
| a witness host             | `services.agent-harbor.hub-etcd`                                                 | the third etcd member, so the store keeps a quorum when a database host is lost                       |
| each hub replica host      | `services.agent-harbor.fleet-hub` with `database.backend = "postgresql-cluster"` | the hub, and HAProxy on loopback routing to the primary (`services.agent-harbor.hub-database-router`) |

What the modules fix:

- **Replication** is synchronous while the standby is connected and
  asynchronous while it is not (Patroni `synchronous_mode` on,
  `synchronous_mode_strict` off). Patroni promotes only the synchronous
  standby, so a failover loses no transaction a client saw committed. With
  the default timings (`ttl` 20 s, `loop_wait` 5 s), the standby is promoted
  within 30 s of losing the primary.
- **TLS everywhere.** `pg_hba` has only `hostssl` lines: the hub's role from
  `hub.clientNetworks`, and replication and `pg_rewind` from the members.
  Nodes connect to each other with `sslmode=verify-full`. The Patroni REST
  API and etcd use TLS, and etcd requires client certificates. The local
  socket serves only `postgres` (peer authentication).
- **The router.** sqlx does not accept libpq's multi-host URLs, so each hub
  host runs HAProxy on loopback. It polls `GET /primary` on every node's
  REST API, with the certificate verified, and cuts the sessions of a node
  that stops being the primary. The hub connects to the router's
  `serviceName`, which resolves to 127.0.0.1, with `sslmode=verify-full`.
  The TLS session runs end to end to PostgreSQL.
- **Volumes.** The data directory, the WAL (`initdb --waldir`) and the
  backup staging (the archive spool and the restore drill's scratch copy)
  are options. By default Patroni does not start unless each one is a
  separate mount on dm-crypt/LUKS or an encrypted ZFS dataset.
  `ah-hub-db-check-volumes` performs the check and can be run by hand.
- **Backups.** WAL is archived continuously (`archive_timeout` 60 s) and
  backups follow a schedule (full weekly, differential daily, incremental
  every six hours), on the primary only, into an off-host repository the
  deployment names (`backup.repository`, for example SFTP or S3).
  pgBackRest always encrypts the repository (`aes-256-cbc`) with
  `backup.cipherPassFile`, a key separate from the volume keys.
  `ah-hub-pgbackrest` is the operator's pgBackRest with the configuration
  and secrets applied.
- **Restore drill.** A monthly unit restores the latest backup into a
  scratch copy on the staging volume, recovers it on a private socket, runs
  a check query and discards the copy. By default it runs on a replica.

What the deployment provides:

- **Certificates, from its own CA.** Each database node's certificate names
  the node's address and the router's `serviceName`. It serves PostgreSQL,
  the REST API, the etcd listeners and Patroni's etcd client, so it carries
  both serverAuth and clientAuth. Keys are owned by `postgres` (and by
  `etcd` for the etcd copy), mode 0600. The certificates must be complete
  by RFC 5280: Patroni runs on Python 3.13, which verifies strictly by
  default and refuses a CA certificate without `keyUsage` (keyCertSign) and a
  leaf without an authority key identifier. Give the router's members a
  `tlsName` the certificate carries as a DNS name: HAProxy's `verifyhost`
  does not match IP address entries.
- **Secrets as files:** the replication, rewind, REST API and hub role
  passwords, the repository passphrase, and the repository's credentials
  (`backup.environmentFile`, `PGBACKREST_*` variables). None of them goes
  into the Nix store.
- **The encrypted volumes**, mounted before the database units start.

**Alerts.** `services.agent-harbor.hub-database.monitoring.rulesFile` is a
Prometheus rule file. Import it into the deployment's Prometheus
(`services.prometheus.ruleFiles`), and scrape each node's Patroni
`/metrics` over TLS and each node's node exporter. The module points the
node exporter's textfile collector at its metrics directory when the
exporter is enabled. The rules cover a missing primary, a member down,
replication lag, a lost synchronous standby, a failover, volume use, backup
age (and no backup at all), WAL archive failures and staleness, and failed
or stale restore drills. `nix/nixos-modules/hub-database/alert-rules.nix`
lists the thresholds; override them with `monitoring.thresholds`.

**Restoring to a point in time.** A restore creates a new cluster from the
repository. The old cluster must be stopped: it archives into the same
stanza.

1. Stop every hub replica and the old cluster's Patroni.
2. On one database host, set `restore.fromBackup.enable = true` with a new
   `scope` (or empty the old scope's keys in etcd), and either
   `restore.fromBackup.targetTime` or `targetTimeFile`. The restore refuses
   to start while the target file is missing or empty, so a forgotten target
   never becomes "the end of the archive". Leave both unset to restore to
   the end of the archive.
3. Patroni restores with pgBackRest, recovers to the target and promotes.
   Then it runs the restore-barrier hook (`restore.fromBackup.barrierCommand`,
   default `ah server restore-barrier raise`). It takes the leader key only
   if the hook exits 0. The routers send hubs only to the leader, so no hub
   reaches the restored database before the barrier is raised, and a failing
   hook keeps the node out of service. Until the product implements the
   command (Durable-Execution-State-and-HA M20), the default fails, and the
   restore fails closed with it.
4. Turn `restore.fromBackup` off again, and let the other host join as a
   replica.

The restore-barrier contract: the hook is called as
`<command> --restore-id <uuid> --horizon <target|latest>`, with `PGHOST`,
`PGPORT`, `PGUSER=postgres`, `PGDATABASE` (the hub's database),
`AH_HUB_POSTGRES_URL`, `AH_RESTORE_ID` and `AH_RESTORE_HORIZON` set.

**Tests.** `just test-nixos-hub-pg-failover` (`t_hub_pg_failover`: the
primary is powered off; the standby is promoted, and a client through the
router writes again, within 30 s, with nothing committed lost),
`just test-nixos-hub-pg-backup-restore` (`t_hub_pg_backup_restore`: LUKS
volumes, an encrypted SFTP repository, the restore drill, and a
point-in-time restore behind the barrier hook), and the evaluation and
alert-rule checks `ah-hub-database-eval-test` and
`ah-hub-database-alerts-test`.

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
