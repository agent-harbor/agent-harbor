# PostgreSQL Backup and Recovery Guide

**Agent Harbor Multi-Tenant Production Deployment**

This guide provides comprehensive procedures for backing up and recovering PostgreSQL databases in Agent Harbor's multi-tenant environment.

## Table of Contents

- [Overview](#overview)
- [Backup Strategy](#backup-strategy)
- [Prerequisites](#prerequisites)
- [Backup Procedures](#backup-procedures)
  - [Full Database Backup](#full-database-backup)
  - [Tenant-Specific Backup](#tenant-specific-backup)
  - [WAL Archiving Configuration](#wal-archiving-configuration)
- [Recovery Procedures](#recovery-procedures)
  - [Full Database Recovery](#full-database-recovery)
  - [Tenant Data Recovery](#tenant-data-recovery)
  - [Point-in-Time Recovery (PITR)](#point-in-time-recovery-pitr)
- [Kubernetes Deployment](#kubernetes-deployment)
- [Storage and Retention](#storage-and-retention)
- [Multi-Tenant Considerations](#multi-tenant-considerations)
- [Disaster Recovery Runbook](#disaster-recovery-runbook)
- [Testing and Verification](#testing-and-verification)
- [Troubleshooting](#troubleshooting)

---

## Overview

Agent Harbor uses PostgreSQL for persistent storage with a multi-tenant architecture. Each tenant's data is isolated using `tenant_id` columns across all tables. This architecture requires careful consideration when backing up and restoring data to maintain tenant isolation and data integrity.

### Key Features

- **Full Database Backups**: SQL exports of all data (`pg_dump`)
- **Base Backups**: Physical copies of the cluster (`pg_basebackup`) that archived WAL is replayed onto (☐ not built, see [BACKUP-SETUP.md → Base Backups and WAL](../deploy/postgres/BACKUP-SETUP.md#base-backups-and-wal))
- **Tenant-Scoped Backups**: Isolated backups of individual tenant data
- **Point-in-Time Recovery (PITR)**: Restore to any point in time using WAL archives (☐ not built, as base backups)
- **Compression**: zstd or gzip compression to reduce storage costs
- **Encryption**: GPG encryption for sensitive data
- **Cloud Storage**: S3 or rclone integration for offsite storage
- **Automated Scheduling**: Kubernetes CronJobs for hands-free operation

### Database Schema

Agent Harbor maintains the following tables with tenant isolation:

**Tenant-Scoped Tables** (have `tenant_id` column):

- `tenants` - Root tenant table
- `repos`, `workspaces`, `agents`, `runtimes`
- `tasks`, `sessions`, `task_launch_params`
- `drafts`, `events`, `fs_snapshots`
- `feedback_requests`, `audit_events`

**Global Tables** (no tenant isolation):

- `kv` - Key-value store for system-wide state

---

## Backup Strategy

### Recommended Backup Schedule

| Backup Type   | Frequency     | Retention                            | Purpose                            |
| ------------- | ------------- | ------------------------------------ | ---------------------------------- |
| Full Backup   | Daily at 2 AM | 30 days                              | SQL export (not a PITR base)       |
| Base Backup   | Daily         | 30 days                              | The base of Point-in-Time Recovery |
| WAL Archives  | Continuous    | From the oldest retained base backup | Point-in-Time Recovery             |
| Tenant Backup | On-demand     | 90 days                              | Tenant-specific exports            |

### Retention Policy

**Production Environment:**

- Daily full backups: Keep for 30 days
- Weekly full backups: Keep for 90 days (first Sunday of each week)
- Monthly full backups: Keep for 1 year (first Sunday of each month)
- Base backups: Keep for 30 days
- WAL archives: Retained by chain, from the oldest retained base backup onward ([BACKUP-SETUP.md → Base Backups and WAL](../deploy/postgres/BACKUP-SETUP.md#base-backups-and-wal))

**Development/Staging:**

- Daily full backups: Keep for 7 days
- Base backups: Keep for 7 days, with the WAL from the oldest one onward

### Storage Requirements

Estimate storage needs based on database size:

```
Backup Storage = DB_SIZE × COMPRESSION_RATIO × RETENTION_DAYS

Example:
  Database size: 100 GB
  Compression ratio: 0.3 (zstd)
  Retention: 30 days

  Storage needed = 100 GB × 0.3 × 30 = 900 GB
```

Add 20% overhead for WAL archives:

```
Total Storage = 900 GB × 1.2 = 1080 GB
```

---

## Prerequisites

### Required Tools

**On the backup/restore host:**

- PostgreSQL client tools (`pg_dump`, `pg_restore`, `psql`)
- Compression tools: `zstd` (recommended) or `gzip`
- Encryption: `gpg` (optional)
- Cloud storage: `aws` CLI or `rclone`
- Utilities: `jq`, `curl`

**Install on Ubuntu/Debian:**

```bash
sudo apt-get update
sudo apt-get install -y postgresql-client-16 zstd gzip gnupg2 jq curl awscli
```

**Install on Alpine (Docker):**

```bash
apk add --no-cache postgresql-client zstd gzip gnupg jq curl aws-cli
```

### PostgreSQL Permissions

The backup user needs the following permissions:

```sql
-- Create backup user (if needed)
CREATE USER backup_user WITH PASSWORD 'secure_password';

-- Grant necessary permissions
GRANT CONNECT ON DATABASE agent_harbor TO backup_user;
GRANT USAGE ON SCHEMA public TO backup_user;
GRANT SELECT ON ALL TABLES IN SCHEMA public TO backup_user;
GRANT SELECT ON ALL SEQUENCES IN SCHEMA public TO backup_user;

-- For future tables
ALTER DEFAULT PRIVILEGES IN SCHEMA public
    GRANT SELECT ON TABLES TO backup_user;
```

### Cloud Storage Setup

**AWS S3:**

```bash
# Configure AWS CLI
aws configure

# Create S3 bucket
aws s3 mb s3://agent-harbor-backups

# Enable versioning (optional but recommended)
aws s3api put-bucket-versioning \
    --bucket agent-harbor-backups \
    --versioning-configuration Status=Enabled
```

**Alternative: MinIO (S3-compatible):**

```bash
# Configure MinIO client
mc alias set myminio https://minio.example.com ACCESS_KEY SECRET_KEY

# Create bucket
mc mb myminio/agent-harbor-backups

# Expire SQL dumps only (see below)
mc ilm rule add --prefix dumps/ --expire-days 30 myminio/agent-harbor-backups
```

The lifecycle rule, the bucket's prefixes and what may expire by age are
defined in [`deploy/postgres/BACKUP-SETUP.md`](../deploy/postgres/BACKUP-SETUP.md)
§ "Base Backups and WAL": only `dumps/` expires by age; base backups and WAL are
retained by chain.

### Encryption Setup (Optional)

Generate GPG key for backup encryption:

```bash
# Generate key
gpg --gen-key

# Export public key
gpg --armor --export backup@example.com > backup-public-key.asc

# List keys to get key ID
gpg --list-keys
```

---

## Backup Procedures

### Full Database Backup

Perform a complete backup of the entire database:

```bash
# Basic full backup
./scripts/pg-backup.sh \
    --type=full \
    --output-dir=/var/backups/postgres

# Full backup with compression and upload
./scripts/pg-backup.sh \
    --type=full \
    --compression=zstd \
    --upload \
    --storage-backend=s3 \
    --verify

# Full backup with encryption
export GPG_RECIPIENT="backup@example.com"
./scripts/pg-backup.sh \
    --type=full \
    --compression=zstd \
    --encrypt \
    --upload \
    --storage-backend=s3
```

**Environment Variables:**

```bash
# Required
export PGHOST="postgres.example.com"
export PGPORT="5432"
export PGDATABASE="agent_harbor"
export PGUSER="backup_user"
export PGPASSWORD="secure_password"

# For S3 upload
export AWS_S3_BUCKET="s3://agent-harbor-backups/dumps"
export AWS_PROFILE="production"  # Optional

# For encryption
export GPG_RECIPIENT="backup@example.com"

# Optional
export BACKUP_NOTIFICATION_URL="https://hooks.slack.com/services/YOUR/WEBHOOK/URL"
```

### Tenant-Specific Backup

Export data for a specific tenant:

```bash
# Backup single tenant
./scripts/pg-backup.sh \
    --type=tenant \
    --tenant-id="550e8400-e29b-41d4-a716-446655440000" \
    --compression=zstd \
    --output-dir=/var/backups/postgres

# Backup all active tenants
./scripts/pg-backup.sh \
    --type=tenant \
    --compression=zstd \
    --upload \
    --storage-backend=s3
```

**Use Cases:**

- **Tenant Migration**: Moving tenant to different database
- **Tenant Isolation**: Providing tenant with their data for export
- **Compliance**: GDPR data portability requests
- **Tenant Deletion**: Archiving before deletion (GDPR right to erasure)

### WAL Archiving Configuration

Enable continuous WAL archiving for Point-in-Time Recovery:

#### 1. Update PostgreSQL Configuration

Add to `postgresql.conf` (or ConfigMap in Kubernetes):

```ini
# WAL Settings for PITR
wal_level = replica
archive_mode = on
archive_command = '/usr/local/bin/archive-wal.sh %p %f'
archive_timeout = 300  # Force WAL switch every 5 minutes

# Increase WAL retention for safety
max_wal_size = 2GB
min_wal_size = 512MB
wal_keep_size = 1GB  # Keep at least 1GB of WAL for streaming replication
```

#### 2. Create WAL Archive Script

Create `/usr/local/bin/archive-wal.sh`:

```bash
#!/bin/bash
# WAL Archive Script for Agent Harbor
#
# Called by PostgreSQL with:
#   %p = full path of WAL file to archive
#   %f = WAL file name

set -euo pipefail

WAL_PATH="$1"
WAL_FILE="$2"
ARCHIVE_DIR="${WAL_ARCHIVE_DIR:-/var/lib/postgresql/wal_archive}"
S3_BUCKET="${AWS_S3_BUCKET}"

# Create archive directory if it doesn't exist
mkdir -p "$ARCHIVE_DIR"

# Copy to local archive
cp "$WAL_PATH" "$ARCHIVE_DIR/$WAL_FILE" || exit 1

# Upload to S3 (optional but recommended)
if [[ -n "${S3_BUCKET}" ]]; then
    aws s3 cp "$ARCHIVE_DIR/$WAL_FILE" \
        "${S3_BUCKET}/wal_archive/$WAL_FILE" \
        ${AWS_PROFILE:+--profile "$AWS_PROFILE"} \
        || exit 1
fi

# WAL is never deleted here by age: it is released with the base backup
# that needs it (see Retention Policy)

exit 0
```

Make executable:

```bash
chmod +x /usr/local/bin/archive-wal.sh
```

#### 3. Test WAL Archiving

```bash
# Force a WAL switch to test archiving
psql -U postgres -d agent_harbor -c "SELECT pg_switch_wal();"

# Check archive status
psql -U postgres -d agent_harbor -c "SELECT * FROM pg_stat_archiver;"

# Verify WAL files in archive
ls -lh /var/lib/postgresql/wal_archive/
aws s3 ls s3://agent-harbor-backups/wal_archive/
```

---

## Recovery Procedures

### Full Database Recovery

Restore the complete database from a full backup:

#### 1. Stop Application

```bash
# Kubernetes
kubectl scale deployment agent-harbor --replicas=0 -n agent-harbor

# Docker Compose
docker-compose down
```

#### 2. Prepare Target Database

```bash
# Connect to PostgreSQL as superuser
psql -U postgres -d postgres

# Drop and recreate database
DROP DATABASE IF EXISTS agent_harbor;
CREATE DATABASE agent_harbor OWNER agent_harbor;
```

#### 3. Restore from Backup

**From local file:**

```bash
./scripts/pg-restore.sh \
    --type=full \
    --backup-file=/var/backups/postgres/agent_harbor_full_20260209_020000.sql.zst \
    --decompress=zstd \
    --target-db=agent_harbor \
    --verify-after
```

**From S3:**

```bash
./scripts/pg-restore.sh \
    --type=full \
    --download \
    --storage-backend=s3 \
    --remote-path="2026-02-09/agent_harbor_full_20260209_020000.sql.zst" \
    --decompress=auto \
    --target-db=agent_harbor \
    --verify-after
```

**With encryption:**

```bash
export GPG_PASSPHRASE="your_passphrase"
./scripts/pg-restore.sh \
    --type=full \
    --backup-file=/var/backups/postgres/agent_harbor_full_20260209_020000.sql.zst.gpg \
    --decrypt \
    --decompress=zstd \
    --target-db=agent_harbor \
    --verify-after
```

#### 4. Restart Application

```bash
# Kubernetes
kubectl scale deployment agent-harbor --replicas=3 -n agent-harbor

# Docker Compose
docker-compose up -d
```

### Tenant Data Recovery

Restore data for a specific tenant without affecting other tenants:

#### 1. Verify Tenant Isolation

```bash
# Check if tenant already exists (should not exist)
psql -U agent_harbor -d agent_harbor \
    -c "SELECT * FROM tenants WHERE id = '550e8400-e29b-41d4-a716-446655440000';"
```

#### 2. Restore Tenant Data

```bash
./scripts/pg-restore.sh \
    --type=tenant \
    --tenant-id="550e8400-e29b-41d4-a716-446655440000" \
    --backup-file=/var/backups/postgres/agent_harbor_tenant_550e8400_20260209.sql.zst \
    --decompress=zstd \
    --verify-after
```

#### 3. Handle Existing Tenant

If the tenant already exists, you have several options:

**Option A: Delete existing tenant first (DANGEROUS):**

```sql
-- Delete all tenant data (cascades to all related tables)
BEGIN;
DELETE FROM tenants WHERE id = '550e8400-e29b-41d4-a716-446655440000'::UUID;
COMMIT;
```

**Option B: Restore to different tenant ID:**

```bash
# Restore backup and then update tenant_id
./scripts/pg-restore.sh \
    --type=tenant \
    --tenant-id="original-tenant-id" \
    --skip-tenant-check

# Then update tenant_id in all tables (use with caution!)
```

**Option C: Merge data (advanced):**
This requires careful manual intervention and is not recommended.

### Point-in-Time Recovery (PITR)

☐ Not built: the base backup it starts from is not built ([BACKUP-SETUP.md → Base Backups and WAL](../deploy/postgres/BACKUP-SETUP.md#base-backups-and-wal)).

Restore database to a specific point in time using WAL archives.

**Important**: PITR requires WAL archiving and a physical base backup taken before the target time ([BACKUP-SETUP.md → Base Backups and WAL](../deploy/postgres/BACKUP-SETUP.md#base-backups-and-wal)). A SQL dump cannot be the base for WAL replay.

#### 1. Identify Target Recovery Time

```bash
# Example: Restore to just before a problematic migration
TARGET_TIME="2026-02-09 14:30:00+00"
```

#### 2. Stop PostgreSQL

```bash
# Kubernetes
kubectl scale statefulset postgres --replicas=0 -n agent-harbor

# Docker
docker-compose stop postgres
```

#### 3. Prepare for Recovery

```bash
# Backup current data directory (just in case)
PGDATA="/var/lib/postgresql/data/pgdata"
tar -czf /tmp/pgdata-backup-$(date +%s).tar.gz "$PGDATA"

# Clear data directory
rm -rf "$PGDATA"/*
```

#### 4. Restore Base Backup

Restore the newest base backup taken before the target time (`tar -xf` into the empty `PGDATA`); never a SQL dump.

```bash
tar -xf /var/backups/postgres/base/agent_harbor_base_20260209_020000.tar -C "$PGDATA"
```

#### 5. Configure Recovery

Create `$PGDATA/recovery.conf` (PostgreSQL 11 and earlier) or `$PGDATA/postgresql.auto.conf` (PostgreSQL 12+):

**PostgreSQL 12+:**

```bash
cat >> $PGDATA/postgresql.auto.conf <<EOF
# Point-in-Time Recovery Configuration
restore_command = '/usr/local/bin/restore-wal.sh %f %p'
recovery_target_time = '$TARGET_TIME'
recovery_target_action = 'promote'
EOF

# Create recovery.signal to start targeted recovery
touch $PGDATA/recovery.signal
```

**PostgreSQL 11:**

```bash
cat > $PGDATA/recovery.conf <<EOF
# Point-in-Time Recovery Configuration
restore_command = '/usr/local/bin/restore-wal.sh %f %p'
recovery_target_time = '$TARGET_TIME'
recovery_target_action = 'promote'
EOF
```

#### 6. Create WAL Restore Script

Create `/usr/local/bin/restore-wal.sh`:

```bash
#!/bin/bash
# WAL Restore Script for PITR
#
# Called by PostgreSQL with:
#   %f = WAL file name
#   %p = target path to restore to

set -euo pipefail

WAL_FILE="$1"
TARGET_PATH="$2"
ARCHIVE_DIR="${WAL_ARCHIVE_DIR:-/var/lib/postgresql/wal_archive}"
S3_BUCKET="${AWS_S3_BUCKET}"

# Try local archive first
if [[ -f "$ARCHIVE_DIR/$WAL_FILE" ]]; then
    cp "$ARCHIVE_DIR/$WAL_FILE" "$TARGET_PATH" && exit 0
fi

# Try compressed local archive
if [[ -f "$ARCHIVE_DIR/$WAL_FILE.gz" ]]; then
    gunzip -c "$ARCHIVE_DIR/$WAL_FILE.gz" > "$TARGET_PATH" && exit 0
fi

# Try S3 archive
if [[ -n "${S3_BUCKET}" ]]; then
    aws s3 cp "${S3_BUCKET}/wal_archive/$WAL_FILE" "$TARGET_PATH" \
        ${AWS_PROFILE:+--profile "$AWS_PROFILE"} && exit 0
fi

# WAL file not found
exit 1
```

Make executable:

```bash
chmod +x /usr/local/bin/restore-wal.sh
```

#### 7. Start Recovery

```bash
# Kubernetes
kubectl scale statefulset postgres --replicas=1 -n agent-harbor

# Docker
docker-compose up -d postgres

# Monitor recovery
kubectl logs -f postgres-0 -n agent-harbor
# OR
docker-compose logs -f postgres
```

#### 8. Verify Recovery

```bash
# Check recovery status
psql -U postgres -d agent_harbor -c "SELECT pg_is_in_recovery();"

# Check last WAL replay time
psql -U postgres -d agent_harbor -c "SELECT pg_last_wal_replay_lsn(), pg_last_xact_replay_timestamp();"

# Verify data
psql -U postgres -d agent_harbor -c "SELECT * FROM tasks ORDER BY created_at DESC LIMIT 10;"
```

#### 9. Complete Recovery

Once recovery reaches the target time, PostgreSQL will automatically promote to primary mode (if `recovery_target_action = 'promote'`).

```bash
# Verify promotion
psql -U postgres -d agent_harbor -c "SELECT pg_is_in_recovery();"
# Should return 'f' (false)

# Resume normal operations
kubectl scale deployment agent-harbor --replicas=3 -n agent-harbor
```

---

## Kubernetes Deployment

### Backup CronJob

Create `/home/zahary/blocksense/agent-harbor/fleets/deploy/kubernetes/postgres-backup-cronjob.yaml` with automated backup scheduling.

**Features:**

- Scheduled daily backups at 2 AM
- Automatic upload to S3
- Configurable retention
- Notification on failure

See the CronJob manifest section below for the complete configuration.

### Secrets Configuration

Create required secrets:

```bash
# PostgreSQL credentials
kubectl create secret generic postgres-backup-credentials \
    --from-literal=PGHOST=postgres \
    --from-literal=PGPORT=5432 \
    --from-literal=PGDATABASE=agent_harbor \
    --from-literal=PGUSER=backup_user \
    --from-literal=PGPASSWORD=secure_password \
    -n agent-harbor

# AWS credentials
kubectl create secret generic aws-credentials \
    --from-literal=AWS_ACCESS_KEY_ID=your_access_key \
    --from-literal=AWS_SECRET_ACCESS_KEY=your_secret_key \
    --from-literal=AWS_S3_BUCKET=s3://agent-harbor-backups/dumps \
    -n agent-harbor

# Optional: GPG encryption
kubectl create secret generic gpg-backup-key \
    --from-file=public-key.asc \
    --from-literal=GPG_RECIPIENT=backup@example.com \
    -n agent-harbor
```

### Monitoring

Monitor backup jobs:

```bash
# List backup jobs
kubectl get cronjobs -n agent-harbor

# Check job history
kubectl get jobs -n agent-harbor | grep postgres-backup

# View logs
kubectl logs -l job-name=postgres-backup-<timestamp> -n agent-harbor

# Check for failed jobs
kubectl get jobs -n agent-harbor --field-selector status.successful=0
```

---

## Storage and Retention

### Local Storage

**Directory Structure:**

```
/var/backups/postgres/
├── 2026-02-08/
│   ├── agent_harbor_full_20260208_020000.sql.zst
│   ├── agent_harbor_full_20260208_020000.sql.zst.metadata.json
│   └── restore_20260208_020000.log
├── 2026-02-09/
│   ├── agent_harbor_full_20260209_020000.sql.zst
│   ├── agent_harbor_full_20260209_020000.sql.zst.metadata.json
│   ├── agent_harbor_tenant_550e8400_20260209_100000.sql.zst
│   └── agent_harbor_tenant_550e8400_20260209_100000.sql.zst.metadata.json
└── wal_archive/
    ├── 000000010000000000000001
    ├── 000000010000000000000002
    └── ...
```

### S3 Storage

**Bucket Structure:**

```
s3://agent-harbor-backups/
├── dumps/
│   ├── 2026-02-08/
│   │   ├── agent_harbor_full_20260208_020000.sql.zst
│   │   └── agent_harbor_full_20260208_020000.sql.zst.metadata.json
│   └── 2026-02-09/
│       ├── agent_harbor_full_20260209_020000.sql.zst
│       └── agent_harbor_full_20260209_020000.sql.zst.metadata.json
├── base/
│   └── ...
└── wal_archive/
    ├── 000000010000000000000001
    ├── 000000010000000000000002
    └── ...
```

### Retention Management

**Automated Cleanup:**

The backup script automatically cleans up old backups based on `--retention-days`:

```bash
# Keep 30 days of backups
./scripts/pg-backup.sh --retention-days=30 --upload
```

**Manual Cleanup:**

```bash
# Delete local backups older than 30 days
find /var/backups/postgres -name "*.sql*" -mtime +30 -delete

# Delete S3 SQL dumps older than 30 days (never base/ or wal_archive/)
aws s3 ls s3://agent-harbor-backups/dumps/ --recursive | \
    while read -r line; do
        date=$(echo "$line" | awk '{print $1}')
        file=$(echo "$line" | awk '{print $4}')
        if [[ $(date -d "$date" +%s) -lt $(date -d '30 days ago' +%s) ]]; then
            aws s3 rm "s3://agent-harbor-backups/$file"
        fi
    done
```

---

## Multi-Tenant Considerations

### Tenant Isolation

**Critical Requirements:**

1. All tenant data must be properly scoped with `tenant_id`
2. Restore operations must not violate tenant boundaries
3. Tenant backups should include only data for that specific tenant
4. Cross-tenant data leaks are security incidents

### Tenant Data Export (GDPR Compliance)

For GDPR data portability requests:

```bash
# Export all tenant data
./scripts/pg-backup.sh \
    --type=tenant \
    --tenant-id="tenant-uuid" \
    --compression=gzip \
    --output-dir=/tmp/tenant-exports

# Provide to tenant
scp /tmp/tenant-exports/agent_harbor_tenant_*.sql.gz \
    user@tenant-server:/path/
```

### Tenant Deletion (GDPR Right to Erasure)

**Before Deletion:**

1. Create final backup (required for audit trail)
2. Notify stakeholders
3. Verify no active sessions

**Deletion Process:**

```bash
# 1. Create final backup
./scripts/pg-backup.sh \
    --type=tenant \
    --tenant-id="tenant-to-delete" \
    --output-dir=/var/backups/deleted-tenants

# 2. Verify backup
./scripts/pg-restore.sh \
    --type=tenant \
    --tenant-id="tenant-to-delete" \
    --backup-file=/var/backups/deleted-tenants/agent_harbor_tenant_*.sql.zst \
    --dry-run \
    --verify-before

# 3. Delete tenant data
psql -U agent_harbor -d agent_harbor <<EOF
BEGIN;

-- This will cascade to all tenant-scoped tables
DELETE FROM tenants WHERE id = 'tenant-to-delete'::UUID;

-- Verify deletion
SELECT COUNT(*) FROM tasks WHERE tenant_id = 'tenant-to-delete'::UUID;
SELECT COUNT(*) FROM sessions WHERE tenant_id = 'tenant-to-delete'::UUID;

COMMIT;
EOF

# 4. Store backup securely for audit retention period
# (typically 7 years for GDPR compliance)
```

### Tenant Migration

Moving a tenant between databases:

```bash
# Source database: Export tenant
./scripts/pg-backup.sh \
    --type=tenant \
    --tenant-id="tenant-to-migrate" \
    --compression=zstd \
    --output-dir=/tmp/tenant-migration

# Target database: Import tenant
export PGHOST="target-db.example.com"
./scripts/pg-restore.sh \
    --type=tenant \
    --tenant-id="tenant-to-migrate" \
    --backup-file=/tmp/tenant-migration/agent_harbor_tenant_*.sql.zst \
    --verify-after

# Source database: Delete tenant (after verification)
psql -U agent_harbor -d agent_harbor \
    -c "DELETE FROM tenants WHERE id = 'tenant-to-migrate'::UUID;"
```

---

## Disaster Recovery Runbook

### Scenario 1: Database Corruption

**Symptoms:** Database won't start, data corruption errors, checksum failures

**Recovery Steps:**

1. **Assess the damage:**

   ```bash
   # Try to start PostgreSQL in recovery mode
   pg_resetwal -n /var/lib/postgresql/data/pgdata
   ```

2. **Restore from latest backup:**

   ```bash
   # Use most recent full backup
   ./scripts/pg-restore.sh \
       --type=full \
       --download \
       --storage-backend=s3 \
       --verify-before \
       --verify-after
   ```

3. **Apply WAL archives:**
   - Use PITR procedure to replay to latest available WAL

4. **Verify integrity:**
   ```bash
   # Run VACUUM to check for corruption
   vacuumdb --all --analyze --verbose
   ```

### Scenario 2: Accidental Data Deletion

**Symptoms:** User reports missing data, tasks/sessions deleted accidentally

**Recovery Steps:**

1. **Identify the incident time:**

   ```sql
   SELECT * FROM audit_events
   WHERE event_type = 'data_deletion'
   ORDER BY timestamp DESC LIMIT 10;
   ```

2. **Perform PITR to just before deletion:**

   ```bash
   # Set target time to 5 minutes before incident
   TARGET_TIME="2026-02-09 14:25:00+00"

   # Follow PITR procedure in recovery section
   ```

3. **Extract affected data:**
   - If PITR is not feasible, restore backup to temporary database
   - Export affected records
   - Import to production

### Scenario 3: Complete Data Center Failure

**Symptoms:** All on-premise infrastructure is down

**Recovery Steps:**

1. **Deploy new PostgreSQL instance:**

   ```bash
   # Use Kubernetes in different region/zone
   kubectl apply -f deploy/kubernetes/postgres.yaml -n agent-harbor-dr
   ```

2. **Restore from cloud backup:**

   ```bash
   export PGHOST="postgres-dr.example.com"
   ./scripts/pg-restore.sh \
       --type=full \
       --download \
       --storage-backend=s3 \
       --remote-path="latest"
   ```

3. **Update application configuration:**

   ```bash
   # Point applications to new database
   kubectl set env deployment/agent-harbor \
       PGHOST=postgres-dr.example.com \
       -n agent-harbor-dr
   ```

4. **Resume operations:**
   - Verify data integrity
   - Test application functionality
   - Update DNS/load balancers
   - Monitor for issues

### Scenario 4: Ransomware Attack

**Symptoms:** Database encrypted or deleted, ransom note

**Response Steps:**

1. **Isolate affected systems immediately**
2. **DO NOT pay ransom**
3. **Restore from offsite backup:**

   ```bash
   # Use backup from before infection
   ./scripts/pg-restore.sh \
       --type=full \
       --download \
       --storage-backend=s3 \
       --remote-path="2026-02-08/agent_harbor_full_20260208_020000.sql.zst"
   ```

4. **Security audit:**
   - Check all systems for malware
   - Review access logs
   - Update credentials
   - Patch vulnerabilities

### Scenario 5: Tenant Data Breach

**Symptoms:** Unauthorized access to tenant data, tenant isolation violated

**Response Steps:**

1. **Isolate affected tenant:**

   ```sql
   UPDATE tenants SET status = 'suspended' WHERE id = 'affected-tenant'::UUID;
   ```

2. **Audit access:**

   ```sql
   SELECT * FROM audit_events
   WHERE tenant_id = 'affected-tenant'::UUID
   AND timestamp > NOW() - INTERVAL '7 days'
   ORDER BY timestamp DESC;
   ```

3. **Restore tenant to known good state:**

   ```bash
   # Delete compromised data
   psql -c "DELETE FROM tenants WHERE id = 'affected-tenant'::UUID;"

   # Restore from backup before breach
   ./scripts/pg-restore.sh \
       --type=tenant \
       --tenant-id="affected-tenant" \
       --backup-file="pre-breach-backup.sql.zst"
   ```

4. **Notify affected parties:**
   - Comply with data breach notification laws
   - Provide incident report
   - Offer remediation

---

## Testing and Verification

### Backup Testing

**Monthly Backup Verification:**

Create a test script to verify backups are restorable:

```bash
#!/bin/bash
# Test backup restoration monthly

set -euo pipefail

TEST_DB="agent_harbor_test"
LATEST_BACKUP=$(ls -t /var/backups/postgres/*.sql.zst | head -1)

echo "Testing backup: $LATEST_BACKUP"

# Create test database
psql -U postgres -c "DROP DATABASE IF EXISTS $TEST_DB;"
psql -U postgres -c "CREATE DATABASE $TEST_DB;"

# Restore backup
./scripts/pg-restore.sh \
    --type=full \
    --backup-file="$LATEST_BACKUP" \
    --target-db="$TEST_DB" \
    --verify-after

# Verify data
ROW_COUNT=$(psql -U postgres -d "$TEST_DB" -t -c "SELECT COUNT(*) FROM tasks;")
echo "Tasks in backup: $ROW_COUNT"

# Check tenant data
TENANT_COUNT=$(psql -U postgres -d "$TEST_DB" -t -c "SELECT COUNT(*) FROM tenants;")
echo "Tenants in backup: $TENANT_COUNT"

# Cleanup
psql -U postgres -c "DROP DATABASE $TEST_DB;"

echo "Backup test completed successfully!"
```

### PITR Testing

**Quarterly PITR Test:**

1. Create test data at a known time
2. Wait 1 hour
3. Perform PITR to the known time
4. Verify test data is present

```bash
# 1. Insert test data
TEST_TIME=$(date -Iseconds)
psql -U agent_harbor -d agent_harbor <<EOF
INSERT INTO tasks (id, tenant_id, prompt, status, created_at, updated_at)
VALUES ('pitr-test-task', '00000000-0000-0000-0000-000000000000'::UUID,
        'PITR Test Task', 'pending', NOW(), NOW());
EOF

# 2. Wait and make changes
sleep 3600
psql -U agent_harbor -d agent_harbor -c "DELETE FROM tasks WHERE id = 'pitr-test-task';"

# 3. Perform PITR to TEST_TIME
# (Follow PITR procedure with TARGET_TIME=$TEST_TIME)

# 4. Verify task exists after recovery
psql -U agent_harbor -d agent_harbor \
    -c "SELECT * FROM tasks WHERE id = 'pitr-test-task';"
```

### Tenant Isolation Testing

Verify tenant backups maintain isolation:

```bash
# Backup tenant A
./scripts/pg-backup.sh --type=tenant --tenant-id="tenant-a-uuid"

# Restore to test database
./scripts/pg-restore.sh \
    --type=tenant \
    --tenant-id="tenant-a-uuid" \
    --backup-file="tenant_backup.sql.zst"

# Verify no other tenant data
psql -d agent_harbor_test -c "
    SELECT tenant_id, COUNT(*)
    FROM tasks
    GROUP BY tenant_id;
"
# Should only show tenant-a-uuid
```

---

## Troubleshooting

### Common Issues

#### Issue: Backup fails with "pg_dump: error: connection to server failed"

**Solution:**

```bash
# Check PostgreSQL is running
kubectl get pods -n agent-harbor | grep postgres

# Verify connection parameters
psql -h $PGHOST -p $PGPORT -U $PGUSER -d $PGDATABASE -c "SELECT 1;"

# Check network policies
kubectl get networkpolicy -n agent-harbor

# Verify credentials
kubectl get secret postgres-backup-credentials -n agent-harbor -o yaml
```

#### Issue: Restore fails with "must be owner of table"

**Solution:**

```bash
# Use --no-owner flag (already in script)
# Or restore as superuser
export PGUSER=postgres
./scripts/pg-restore.sh --type=full --backup-file="backup.sql"
```

#### Issue: WAL archiving not working

**Solution:**

```bash
# Check archive_command
psql -c "SHOW archive_command;"

# Test archive command manually
su - postgres -c "/usr/local/bin/archive-wal.sh /var/lib/postgresql/data/pg_wal/000000010000000000000001 000000010000000000000001"

# Check permissions
ls -la /var/lib/postgresql/wal_archive/

# Check disk space
df -h /var/lib/postgresql/

# View archive status
psql -c "SELECT * FROM pg_stat_archiver;"
```

#### Issue: Backup is too large/slow

**Solution:**

```bash
# Use zstd compression (better ratio than gzip)
./scripts/pg-backup.sh --compression=zstd

# Exclude large tables if appropriate
pg_dump --exclude-table=audit_events ...

# Use parallel dump (custom format)
pg_dump --format=directory --jobs=4 ...

# Consider incremental backups with pg_basebackup
```

#### Issue: S3 upload fails with "Access Denied"

**Solution:**

```bash
# Verify AWS credentials
aws sts get-caller-identity

# Check bucket permissions
aws s3api get-bucket-policy --bucket agent-harbor-backups

# Test S3 access
aws s3 ls s3://agent-harbor-backups/

# Verify IAM policy includes required permissions:
# s3:PutObject, s3:GetObject, s3:ListBucket, s3:DeleteObject
```

#### Issue: Tenant restore violates isolation

**Solution:**

```bash
# The script checks for existing tenant by default
# If you need to force restore, use:
./scripts/pg-restore.sh --skip-tenant-check

# Or delete existing tenant first:
psql -c "DELETE FROM tenants WHERE id = 'tenant-uuid'::UUID;"
```

### Performance Tuning

#### Optimize Backup Performance

```ini
# postgresql.conf
checkpoint_completion_target = 0.9
max_wal_size = 2GB
shared_buffers = 256MB  # Increase for faster pg_dump
```

#### Optimize Restore Performance

```bash
# Disable synchronous commit during restore
psql -c "ALTER DATABASE agent_harbor SET synchronous_commit TO off;"

# Restore
pg_restore ...

# Re-enable synchronous commit
psql -c "ALTER DATABASE agent_harbor RESET synchronous_commit;"
```

---

## Additional Resources

### Official Documentation

- [PostgreSQL Backup and Restore](https://www.postgresql.org/docs/16/backup.html)
- [pg_dump Documentation](https://www.postgresql.org/docs/16/app-pgdump.html)
- [pg_restore Documentation](https://www.postgresql.org/docs/16/app-pgrestore.html)
- [WAL Archiving](https://www.postgresql.org/docs/16/continuous-archiving.html)

### Tools

- [pgBackRest](https://pgbackrest.org/) - Advanced backup and restore tool
- [Barman](https://pgbarman.org/) - Backup and Recovery Manager for PostgreSQL
- [WAL-G](https://github.com/wal-g/wal-g) - Archival restoration tool

### Related Agent Harbor Documentation

- `deploy/kubernetes/postgres.yaml` - PostgreSQL deployment manifest
- `deploy/docker/docker-compose.postgres.yaml` - Docker Compose setup
- `crates/ah-local-db/migrations/` - Database schema migrations
- `scripts/dev-postgres-setup.sh` - Development database setup

---

## Appendix

### Backup Metadata Format

The `.metadata.json` file contains:

```json
{
  "timestamp": "2026-02-09T02:00:00+00:00",
  "backup_type": "full",
  "tenant_id": "",
  "database": "agent_harbor",
  "host": "postgres.example.com",
  "port": 5432,
  "compression": "zstd",
  "encrypted": false,
  "file": "agent_harbor_full_20260209_020000.sql.zst",
  "size": 12345678,
  "md5sum": "abc123...",
  "sha256sum": "def456..."
}
```

### Compression Comparison

| Method | Compression Ratio | Speed  | CPU Usage |
| ------ | ----------------- | ------ | --------- |
| None   | 1.0 (baseline)    | Fast   | Low       |
| gzip   | 0.35              | Medium | Medium    |
| zstd   | 0.30              | Fast   | Medium    |

**Recommendation**: Use zstd for best balance of compression and speed.

### Security Checklist

- [ ] Backups stored in encrypted S3 bucket or encrypted filesystem
- [ ] Backup credentials stored in Kubernetes secrets, not in code
- [ ] GPG encryption enabled for sensitive data
- [ ] Access to backups restricted to backup operators only
- [ ] Backup logs monitored for failures
- [ ] Regular restore tests performed (monthly minimum)
- [ ] Offsite backups maintained (different geographic region)
- [ ] Retention policy enforced automatically
- [ ] Audit trail of backup/restore operations maintained
- [ ] Incident response plan includes backup restoration procedures

---

**Document Version**: 1.0
**Last Updated**: 2026-02-09
**Maintainer**: Platform Team
**Review Cycle**: Quarterly
