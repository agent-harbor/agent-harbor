# PostgreSQL Backup System Setup Guide

Quick setup guide for Agent Harbor PostgreSQL backup and recovery system.

## Table of Contents

1. [Prerequisites](#prerequisites)
2. [Local Development Setup](#local-development-setup)
3. [Production Kubernetes Setup](#production-kubernetes-setup)
4. [Docker Compose Setup](#docker-compose-setup)
5. [Base Backups and WAL](#base-backups-and-wal)
6. [Verification](#verification)

---

## Prerequisites

### Required Tools

```bash
# PostgreSQL client tools
# Ubuntu/Debian:
sudo apt-get install postgresql-client-16

# macOS:
brew install postgresql@16

# Alpine (for Docker):
apk add postgresql-client
```

### Cloud Storage

Choose one:

**AWS S3:**

```bash
# Install AWS CLI
pip install awscli

# Configure
aws configure
```

**MinIO (S3-compatible):**

```bash
# Install MinIO client
brew install minio/stable/mc
# OR
wget https://dl.min.io/client/mc/release/linux-amd64/mc
chmod +x mc
sudo mv mc /usr/local/bin/

# Configure
mc alias set myminio https://minio.example.com ACCESS_KEY SECRET_KEY
```

**Rclone:**

```bash
# Install rclone
curl https://rclone.org/install.sh | sudo bash

# Configure
rclone config
```

---

## Local Development Setup

For local development with Docker Compose:

### 1. Start PostgreSQL

```bash
cd deploy/docker
docker-compose -f docker-compose.postgres.yaml up -d
```

### 2. Configure Backup Script

```bash
# Set environment variables
export PGHOST=localhost
export PGPORT=5432
export PGDATABASE=agent_harbor
export PGUSER=agent_harbor
export PGPASSWORD=agent_harbor_dev

# Optional: S3 configuration
export AWS_S3_BUCKET=s3://my-dev-backups
export AWS_PROFILE=default
```

### 3. Run Manual Backup

```bash
# Full backup
./scripts/pg-backup.sh \
    --type=full \
    --compression=zstd \
    --output-dir=/tmp/postgres-backups

# With upload to S3
./scripts/pg-backup.sh \
    --type=full \
    --compression=zstd \
    --upload \
    --output-dir=/tmp/postgres-backups
```

### 4. Test Restore

```bash
# List backups
ls -lh /tmp/postgres-backups/

# Restore (to a test database)
export PGDATABASE=agent_harbor_test

./scripts/pg-restore.sh \
    --type=full \
    --backup-file=/tmp/postgres-backups/agent_harbor_full_*.sql.zst \
    --target-db=agent_harbor_test \
    --clean \
    --verify-after
```

### 5. Enable WAL Archiving (Optional)

```bash
# Copy WAL scripts
sudo cp scripts/archive-wal.sh /usr/local/bin/
sudo cp scripts/restore-wal.sh /usr/local/bin/
sudo chmod +x /usr/local/bin/archive-wal.sh /usr/local/bin/restore-wal.sh

# Update postgresql.conf
cat >> /var/lib/postgresql/data/pgdata/postgresql.conf <<EOF
wal_level = replica
archive_mode = on
archive_command = '/usr/local/bin/archive-wal.sh %p %f'
archive_timeout = 300
EOF

# Restart PostgreSQL
docker-compose -f docker-compose.postgres.yaml restart postgres
```

---

## Production Kubernetes Setup

### 1. Create Namespace

```bash
kubectl create namespace agent-harbor
```

### 2. Create Secrets

Run steps 2 and 3 in the same shell: the backup user's password is generated
once, stored in the Secret here and given to the database role in step 3.

```bash
# One password for the Secret and the database role (step 3)
BACKUP_PASSWORD="$(openssl rand -base64 32)"

# PostgreSQL backup credentials
kubectl create secret generic postgres-backup-credentials \
    --from-literal=PGHOST=postgres \
    --from-literal=PGPORT=5432 \
    --from-literal=PGDATABASE=agent_harbor \
    --from-literal=PGUSER=backup_user \
    --from-literal=PGPASSWORD="$BACKUP_PASSWORD" \
    -n agent-harbor

# S3 credentials: one Secret per identity of step 4, each holding only that
# identity's access key. The backup CronJobs and WAL archiving mount
# aws-backup-writer; restores and the restore-verify CronJob mount
# aws-restore-reader. No workload mounts both. The Secrets carry no bucket
# URL: each workload sets AWS_S3_BUCKET to its own prefix (s3://agent-harbor-backups/dumps
# for the dump CronJobs and the restore-verify CronJob,
# s3://agent-harbor-backups/wal_archive for WAL archiving and WAL restore),
# because the scripts write and read directly under that URL.
kubectl create secret generic aws-backup-writer \
    --from-literal=AWS_ACCESS_KEY_ID=backup_writer_access_key \
    --from-literal=AWS_SECRET_ACCESS_KEY=backup_writer_secret_key \
    --from-literal=AWS_DEFAULT_REGION=us-east-1 \
    -n agent-harbor

kubectl create secret generic aws-restore-reader \
    --from-literal=AWS_ACCESS_KEY_ID=restore_reader_access_key \
    --from-literal=AWS_SECRET_ACCESS_KEY=restore_reader_secret_key \
    --from-literal=AWS_DEFAULT_REGION=us-east-1 \
    -n agent-harbor

# Optional: Slack notification webhook
kubectl patch secret postgres-backup-credentials \
    -p '{"data":{"BACKUP_NOTIFICATION_URL":"'$(echo -n "https://hooks.slack.com/services/YOUR/WEBHOOK" | base64)'"}}' \
    -n agent-harbor
```

### 3. Create Backup User in PostgreSQL

```bash
# Create the backup user with the password stored in the Secret (step 2)
kubectl exec -i postgres-0 -n agent-harbor -- \
    psql -U postgres -d agent_harbor -v ON_ERROR_STOP=1 \
    -v backup_password="$BACKUP_PASSWORD" <<'SQL'
CREATE USER backup_user WITH PASSWORD :'backup_password';
GRANT CONNECT ON DATABASE agent_harbor TO backup_user;
GRANT USAGE ON SCHEMA public TO backup_user;
GRANT SELECT ON ALL TABLES IN SCHEMA public TO backup_user;
GRANT SELECT ON ALL SEQUENCES IN SCHEMA public TO backup_user;
ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT SELECT ON TABLES TO backup_user;
SQL
unset BACKUP_PASSWORD
```

### 4. Create S3 Bucket

```bash
# Using AWS CLI
aws s3 mb s3://agent-harbor-backups --region us-east-1

# Enable versioning
aws s3api put-bucket-versioning \
    --bucket agent-harbor-backups \
    --versioning-configuration Status=Enabled

# Enable encryption
aws s3api put-bucket-encryption \
    --bucket agent-harbor-backups \
    --server-side-encryption-configuration '{
        "Rules": [{
            "ApplyServerSideEncryptionByDefault": {
                "SSEAlgorithm": "AES256"
            }
        }]
    }'

# Expire SQL dumps after 30 days, and keep an overwritten dump's earlier
# version for the same 30 days. The rule is limited to dumps/: base
# backups (base/) and WAL (wal_archive/) are retained by chain, never by age
# (see "Base Backups and WAL").
cat > /tmp/lifecycle.json <<EOF
{
  "Rules": [{
    "Id": "DeleteOldDumps",
    "Status": "Enabled",
    "Filter": { "Prefix": "dumps/" },
    "Expiration": { "Days": 30 },
    "NoncurrentVersionExpiration": { "NoncurrentDays": 30 }
  }]
}
EOF

aws s3api put-bucket-lifecycle-configuration \
    --bucket agent-harbor-backups \
    --lifecycle-configuration file:///tmp/lifecycle.json
```

The bucket holds every tenant's data, so it is reachable only by four
identities, each with the least it needs:

| Identity       | Used by                            | May                                                                 |
| -------------- | ---------------------------------- | ------------------------------------------------------------------- |
| Backup writer  | The backup CronJobs, WAL archiving | `s3:PutObject` and `s3:ListBucket` on the backup prefix             |
| Restore reader | Restores and restore tests         | `s3:GetObject` and `s3:ListBucket` on the backup prefix             |
| Chain pruner   | The base-backup pruning step       | `s3:DeleteObject` and `s3:ListBucket` on `base/` and `wal_archive/` |
| Bucket admin   | A person, for exceptional deletion | Deleting objects and versions; changing the bucket's policy         |

- The writer cannot delete a backup: retention of uploaded dumps is the
  lifecycle rule above, retention of base backups and WAL is the chain
  pruning of "Base Backups and WAL", and `pg-backup.sh --retention-days`
  removes only local backups. A leaked writer or application credential can
  add objects; overwriting one leaves the earlier backup as a noncurrent
  version, which the bucket's versioning keeps. Under `dumps/` the lifecycle
  rule keeps it for `NoncurrentDays` (30), no shorter than a dump's own
  retention, so an overwrite cannot remove a genuine dump before its
  retention ends.
- Restore tests run with the restore reader, never with the writer, so a
  passing restore test also shows the backups are readable without the
  writer's credentials.
- The bucket blocks public access (`aws s3api put-public-access-block` with
  all four settings on), and its policy refuses requests that are not over
  TLS.
- The admin identity's credentials are not given to any workload.

☐ Planned for the bucket, together with the base backups of
[Base Backups and WAL](#base-backups-and-wal):

- **No overwrites under `base/` and `wal_archive/`.** The bucket policy admits a
  `PutObject` there only with `If-None-Match: *`, which fails when the key exists. The part
  requests of a multipart upload are exempt; completing the upload carries the condition. PostgreSQL can
  ask for the same segment to be archived twice, so when the write fails for
  that reason `archive-wal.sh`, which then uploads each segment in a single
  request, compares the size and the ETag in the bucket's listing with the local
  file. For such an upload the ETag is the MD5 of the content, unless the bucket
  encrypts with SSE-KMS or SSE-C
  ([Amazon S3, Object](https://docs.aws.amazon.com/AmazonS3/latest/API/API_Object.html)), so this
  bucket uses neither. The script reports success when size and ETag match and an
  error when they differ.
  _Design choice, 2026-12-27._
- **Pruned chains free their storage.** A lifecycle rule on the same two prefixes
  expires a noncurrent version after 7 days and removes expired delete markers. Only the chain pruner's identity may delete there, so a
  noncurrent version can only come from it. _Design choice, 2026-12-27._

### 5. Update PostgreSQL ConfigMap for WAL Archiving

```bash
# Edit the postgres ConfigMap
kubectl edit configmap postgres-config -n agent-harbor

# Add the WAL archiving configuration from deploy/postgres/postgresql-wal-archiving.conf
```

Or apply a new ConfigMap:

```bash
kubectl create configmap postgres-wal-config \
    --from-file=deploy/postgres/postgresql-wal-archiving.conf \
    -n agent-harbor
```

### 6. Deploy WAL Archive Scripts

Create a ConfigMap with the scripts:

```bash
kubectl create configmap postgres-wal-scripts \
    --from-file=archive-wal.sh=scripts/archive-wal.sh \
    --from-file=restore-wal.sh=scripts/restore-wal.sh \
    -n agent-harbor
```

Update the StatefulSet to mount these scripts:

```yaml
# Add to postgres StatefulSet
volumeMounts:
  - name: wal-scripts
    mountPath: /usr/local/bin/archive-wal.sh
    subPath: archive-wal.sh
  - name: wal-scripts
    mountPath: /usr/local/bin/restore-wal.sh
    subPath: restore-wal.sh

volumes:
  - name: wal-scripts
    configMap:
      name: postgres-wal-scripts
      defaultMode: 0755

# Add to the postgres container: WAL goes under wal_archive/, which the
# chain pruner manages and the dumps/ lifecycle rule does not expire
env:
  - name: AWS_S3_BUCKET
    value: s3://agent-harbor-backups/wal_archive
envFrom:
  - secretRef:
      name: aws-backup-writer
```

### 7. Deploy Backup CronJobs

```bash
# Deploy backup system
kubectl apply -f deploy/kubernetes/postgres-backup-cronjob.yaml -n agent-harbor

# Verify deployment
kubectl get cronjobs -n agent-harbor
kubectl get pvc -n agent-harbor | grep backup
```

### 8. Restart PostgreSQL to Enable WAL Archiving

```bash
# Restart the StatefulSet
kubectl rollout restart statefulset postgres -n agent-harbor

# Wait for it to be ready
kubectl wait --for=condition=ready pod/postgres-0 -n agent-harbor --timeout=300s

# Verify WAL archiving is enabled
kubectl exec -it postgres-0 -n agent-harbor -- psql -U postgres -c "SHOW archive_mode;"
kubectl exec -it postgres-0 -n agent-harbor -- psql -U postgres -c "SHOW archive_command;"
```

### 9. Test Backup Job Manually

```bash
# Trigger backup job manually
kubectl create job postgres-backup-test \
    --from=cronjob/postgres-backup-full \
    -n agent-harbor

# Watch the job
kubectl get jobs -n agent-harbor -w

# View logs
kubectl logs -l job-name=postgres-backup-test -n agent-harbor --follow

# Check if backup was uploaded to S3
aws s3 ls s3://agent-harbor-backups/ --recursive
```

---

## Docker Compose Setup

### 1. Enable WAL Archiving in Docker Compose

Update `deploy/docker/docker-compose.postgres.yaml`:

```yaml
services:
  postgres:
    # ... existing config ...

    volumes:
      # ... existing volumes ...

      # Add WAL archive scripts
      - ../../scripts/archive-wal.sh:/usr/local/bin/archive-wal.sh:ro
      - ../../scripts/restore-wal.sh:/usr/local/bin/restore-wal.sh:ro

      # Add WAL archive directory
      - postgres-wal-archive:/var/lib/postgresql/wal_archive

    environment:
      # ... existing env vars ...

      # WAL archive configuration
      - WAL_ARCHIVE_DIR=/var/lib/postgresql/wal_archive
      - AWS_S3_BUCKET=s3://agent-harbor-backups/wal_archive
      - AWS_ACCESS_KEY_ID=${AWS_ACCESS_KEY_ID}
      - AWS_SECRET_ACCESS_KEY=${AWS_SECRET_ACCESS_KEY}

    command:
      - 'postgres'
      # ... existing command args ...
      - '-c'
      - 'wal_level=replica'
      - '-c'
      - 'archive_mode=on'
      - '-c'
      - 'archive_command=/usr/local/bin/archive-wal.sh %p %f'
      - '-c'
      - 'archive_timeout=300'

volumes:
  postgres-wal-archive:
    driver: local
    name: agent-harbor-postgres-wal-archive
```

### 2. Set Up Scheduled Backups (Using Cron)

Create a cron job on the host:

```bash
# Edit crontab
crontab -e

# Add daily backup at 2 AM
0 2 * * * cd /path/to/agent-harbor && ./scripts/pg-backup.sh --type=full --compression=zstd --upload --output-dir=/var/backups/postgres >> /var/log/postgres-backup.log 2>&1

# Add weekly tenant backup on Sunday at 3 AM
0 3 * * 0 cd /path/to/agent-harbor && ./scripts/pg-backup.sh --type=tenant --compression=zstd --upload --output-dir=/var/backups/postgres >> /var/log/postgres-backup.log 2>&1
```

Or use systemd timers:

```bash
# Create service
sudo tee /etc/systemd/system/postgres-backup.service <<EOF
[Unit]
Description=PostgreSQL Backup for Agent Harbor
After=docker.service

[Service]
Type=oneshot
ExecStart=/path/to/agent-harbor/scripts/pg-backup.sh --type=full --compression=zstd --upload --output-dir=/var/backups/postgres
User=postgres
Environment="PGHOST=localhost"
Environment="PGPORT=5432"
Environment="PGDATABASE=agent_harbor"
# PGUSER=backup_user, PGPASSWORD, AWS_S3_BUCKET and the backup writer's
# AWS identity (AWS_PROFILE, or AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY)
EnvironmentFile=/etc/agent-harbor/postgres-backup.env
StandardOutput=journal
StandardError=journal
EOF

# The credentials file is readable by root only; systemd reads it before
# dropping to User=. Create backup_user as step 3 of the Kubernetes setup does.
sudo install -d -m 0755 /etc/agent-harbor
sudo install -m 0600 -o root -g root /dev/null /etc/agent-harbor/postgres-backup.env

# Create timer
sudo tee /etc/systemd/system/postgres-backup.timer <<EOF
[Unit]
Description=Daily PostgreSQL Backup
Requires=postgres-backup.service

[Timer]
OnCalendar=daily
OnCalendar=02:00
Persistent=true

[Install]
WantedBy=timers.target
EOF

# Enable and start timer
sudo systemctl daemon-reload
sudo systemctl enable postgres-backup.timer
sudo systemctl start postgres-backup.timer

# Check status
sudo systemctl status postgres-backup.timer
sudo systemctl list-timers
```

---

## Base Backups and WAL

☐ Not built: [record](../../issues/2026-11-30-postgresql-point-in-time-recovery-has-no-physical-base-backup-to-replay-archived-wal-onto.org).

Point-in-time recovery starts from a physical base backup and replays archived
WAL up to a recovery target. A base backup is taken with
`pg_basebackup -D - -Ft -X none` daily, and its label, start and stop LSN and
timeline are stored beside it. WAL is kept from the start LSN of the oldest
retained base backup; deleting a base backup releases the WAL before the next
one, never by age alone. SQL dumps (`pg-backup.sh --type=full|tenant`) are
exports: they restore a database as of the dump and cannot be the base for WAL
replay. A restore test unpacks the newest base backup into an empty data
directory with `restore_command` and `recovery_target_time` set to a time after
the base backup, and checks a row written after it.

The base backup runs as its own role, not as `backup_user`: `pg_basebackup`
uses the replication protocol, which the dump role's `CONNECT` and `SELECT`
grants do not open. The role is created `LOGIN REPLICATION` with no table
grants (`CREATE ROLE basebackup_user WITH LOGIN REPLICATION PASSWORD ...`),
`pg_hba.conf` admits it on the replication pseudo-database only
(`host replication basebackup_user <backup job network> scram-sha-256`), and its
password lives in its own Secret, read only by the base-backup job. The restore
test runs the job with exactly these credentials.

The bucket keeps each kind under its own prefix: SQL dumps under `dumps/`, base
backups under `base/` and archived WAL under `wal_archive/`. The age-based expiry
([step 4 of the Kubernetes setup](#4-create-s3-bucket)) is filtered to `dumps/`.
Base backups and WAL are retained by chain, as above, and no current object under
`base/` or `wal_archive/` expires by age.

---

## Verification

### Check Backup Jobs (Kubernetes)

```bash
# List CronJobs
kubectl get cronjobs -n agent-harbor

# Check job history
kubectl get jobs -n agent-harbor

# View recent logs
kubectl logs -l app=postgres-backup -n agent-harbor --tail=100

# Check for failures
kubectl get jobs -n agent-harbor --field-selector status.successful=0
```

### Verify WAL Archiving

```bash
# Kubernetes
kubectl exec -it postgres-0 -n agent-harbor -- psql -U postgres -c "SELECT * FROM pg_stat_archiver;"

# Docker Compose
docker-compose -f deploy/docker/docker-compose.postgres.yaml exec postgres \
    psql -U agent_harbor -c "SELECT * FROM pg_stat_archiver;"

# Expected output should show:
# - archived_count > 0
# - last_archived_time is recent
# - failed_count = 0 (or very low)
```

### Test WAL Archive Command

```bash
# Force a WAL switch to test archiving
kubectl exec -it postgres-0 -n agent-harbor -- \
    psql -U postgres -c "SELECT pg_switch_wal();"

# Check archive directory
kubectl exec -it postgres-0 -n agent-harbor -- \
    ls -lh /var/lib/postgresql/wal_archive/

# Check S3
aws s3 ls s3://agent-harbor-backups/wal_archive/
```

### Verify Backups

```bash
# Check local backups (Kubernetes)
kubectl exec -it postgres-backup-storage-pod -n agent-harbor -- \
    ls -lh /backups/

# Check S3
aws s3 ls s3://agent-harbor-backups/ --recursive | tail -20

# Verify backup metadata
aws s3 cp s3://agent-harbor-backups/2026-02-09/agent_harbor_full_latest.sql.zst.metadata.json - | jq .
```

### Test Restore (Dry Run)

```bash
# Download latest backup
LATEST_BACKUP=$(aws s3 ls s3://agent-harbor-backups/ --recursive | \
    grep "full.*\.sql\.zst$" | sort | tail -n 1 | awk '{print $4}')

echo "Testing restore of: $LATEST_BACKUP"

# Dry run restore
./scripts/pg-restore.sh \
    --type=full \
    --download \
    --storage-backend=s3 \
    --remote-path="$LATEST_BACKUP" \
    --dry-run \
    --verify-before
```

### Monitor Backup Size and Growth

```bash
# Check local backup size
du -sh /var/backups/postgres/
# OR (Kubernetes)
kubectl exec -it postgres-backup-storage-pod -n agent-harbor -- du -sh /backups/

# Check S3 bucket size
aws s3 ls s3://agent-harbor-backups/ --recursive --summarize | tail -2

# Check database size
kubectl exec -it postgres-0 -n agent-harbor -- \
    psql -U postgres -c "
        SELECT
            pg_size_pretty(pg_database_size('agent_harbor')) AS db_size,
            pg_size_pretty(pg_total_relation_size('tasks')) AS tasks_size,
            pg_size_pretty(pg_total_relation_size('audit_events')) AS audit_size;
    "
```

---

## Monitoring and Alerts

### Set Up Monitoring

**Prometheus Metrics:**

Add PostgreSQL exporter if not already present. It connects as its own
`monitoring_user`, a member of the built-in `pg_monitor` role with no other
grants, over TLS, with the password read from a Secret:

```bash
MONITORING_PASSWORD="$(openssl rand -base64 32)"
kubectl exec -i postgres-0 -n agent-harbor -- \
    psql -U postgres -d agent_harbor -v ON_ERROR_STOP=1 \
    -v monitoring_password="$MONITORING_PASSWORD" <<'SQL'
CREATE USER monitoring_user WITH PASSWORD :'monitoring_password';
GRANT pg_monitor TO monitoring_user;
SQL
kubectl create secret generic postgres-exporter-credentials \
    --from-literal=DATA_SOURCE_USER=monitoring_user \
    --from-literal=DATA_SOURCE_PASS="$MONITORING_PASSWORD" \
    -n agent-harbor
unset MONITORING_PASSWORD

kubectl apply -f - <<EOF
apiVersion: v1
kind: Service
metadata:
  name: postgres-exporter
  namespace: agent-harbor
  labels:
    app: postgres-exporter
spec:
  ports:
  - port: 9187
    name: metrics
  selector:
    app: postgres-exporter
---
apiVersion: apps/v1
kind: Deployment
metadata:
  name: postgres-exporter
  namespace: agent-harbor
spec:
  replicas: 1
  selector:
    matchLabels:
      app: postgres-exporter
  template:
    metadata:
      labels:
        app: postgres-exporter
    spec:
      containers:
      - name: postgres-exporter
        image: prometheuscommunity/postgres-exporter:v0.20.1
        ports:
        - containerPort: 9187
        env:
        - name: DATA_SOURCE_URI
          value: "postgres:5432/agent_harbor?sslmode=require"
        envFrom:
        - secretRef:
            name: postgres-exporter-credentials
EOF
```

**Key Metrics to Monitor:**

- `pg_stat_archiver_archived_count` - Number of WAL files archived
- `pg_stat_archiver_failed_count` - Number of failed archive attempts
- `pg_stat_archiver_last_archived_age` - Time since last successful archive
- `kube_cronjob_status_last_successful_time` (kube-state-metrics) - When each
  backup CronJob last completed. A backup Job completes only after the dump is
  written and uploaded, since `pg-backup.sh` exits non-zero on an upload failure.
- S3 bucket size and object count

### Set Up Alerts

**Alert: WAL Archiving Failure**

```yaml
- alert: PostgreSQLWALArchivingFailing
  expr: rate(pg_stat_archiver_failed_count[5m]) > 0
  for: 10m
  labels:
    severity: critical
  annotations:
    summary: 'PostgreSQL WAL archiving is failing'
    description: 'WAL archiving has failed {{ $value }} times in the last 5 minutes'
```

**Alert: Backup Job Failed**

```yaml
- alert: PostgreSQLBackupFailed
  expr: kube_job_status_failed{job_name=~"postgres-backup-.*"} > 0
  for: 1h
  labels:
    severity: critical
  annotations:
    summary: 'PostgreSQL backup job failed'
    description: 'Backup job {{ $labels.job_name }} has failed'
```

**Alert: No Recent Backup**

The freshness signal is kube-state-metrics' record of the full-backup CronJob's
last successful run. A CronJob that has never succeeded has no such series, so a
second rule fires on its absence.

```yaml
- alert: PostgreSQLNoRecentBackup
  expr: time() - kube_cronjob_status_last_successful_time{namespace="agent-harbor", cronjob="postgres-backup-full"} > 86400 * 2
  labels:
    severity: warning
  annotations:
    summary: 'No PostgreSQL backup in 48 hours'
    description: 'Last backup was {{ $value | humanizeDuration }} ago'
- alert: PostgreSQLBackupNeverSucceeded
  expr: absent(kube_cronjob_status_last_successful_time{namespace="agent-harbor", cronjob="postgres-backup-full"})
  for: 2d
  labels:
    severity: warning
  annotations:
    summary: 'The PostgreSQL full-backup CronJob has no successful run on record'
```

---

## Troubleshooting

See the main documentation at `docs/PostgreSQL-Backup-Recovery.md` for comprehensive troubleshooting guidance.

**Quick Checks:**

```bash
# Check PostgreSQL is accessible
psql -h $PGHOST -p $PGPORT -U $PGUSER -d $PGDATABASE -c "SELECT 1;"

# Check disk space
df -h

# Check WAL archiving status
psql -c "SELECT * FROM pg_stat_archiver;"

# Check for failed archive attempts
psql -c "SELECT last_failed_wal, last_failed_time FROM pg_stat_archiver WHERE last_failed_wal IS NOT NULL;"

# Test archive command manually (as postgres user)
sudo -u postgres /usr/local/bin/archive-wal.sh \
    /var/lib/postgresql/data/pg_wal/000000010000000000000001 \
    000000010000000000000001

# Check backup logs
tail -f /var/log/postgres-backup.log
# OR (Kubernetes)
kubectl logs -l app=postgres-backup -n agent-harbor --follow
```

---

## Next Steps

1. **Schedule Regular Restore Tests**: Set up monthly restore verification
2. **Document Recovery Procedures**: Create runbooks for your team
3. **Set Up Monitoring Dashboards**: Visualize backup metrics
4. **Configure Alerts**: Ensure team is notified of backup failures
5. **Review and Update**: Regularly review backup strategy and retention policies

---

## Additional Resources

- [PostgreSQL Backup and Recovery Documentation](docs/PostgreSQL-Backup-Recovery.md)
- [PostgreSQL Official Documentation](https://www.postgresql.org/docs/16/backup.html)
- [WAL Archiving Guide](https://www.postgresql.org/docs/16/continuous-archiving.html)
