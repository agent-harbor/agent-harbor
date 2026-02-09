#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# PostgreSQL Backup Script for Agent Harbor
#
# This script performs PostgreSQL backups with support for:
# - Full database backups using pg_dump
# - Tenant-specific backups (single tenant or all tenants)
# - Compression (gzip, zstd)
# - Encryption (optional, using GPG)
# - S3/cloud storage upload (using AWS CLI or rclone)
# - WAL archiving for Point-in-Time Recovery (PITR)
# - Backup verification and metadata tracking
#
# Usage:
#   ./pg-backup.sh [OPTIONS]
#
# Options:
#   --type=TYPE              Backup type: full, tenant, wal (default: full)
#   --tenant-id=ID           Specific tenant ID to backup (for tenant type)
#   --compression=METHOD     Compression: none, gzip, zstd (default: zstd)
#   --encrypt                Enable GPG encryption (requires GPG_RECIPIENT)
#   --upload                 Upload to cloud storage after backup
#   --storage-backend=TYPE   Storage backend: s3, rclone (default: s3)
#   --retention-days=N       Delete backups older than N days (default: 30)
#   --verify                 Verify backup integrity after creation
#   --output-dir=PATH        Local backup directory (default: /var/backups/postgres)
#   --help                   Display this help message
#
# Environment Variables:
#   PGHOST                  PostgreSQL host (default: localhost)
#   PGPORT                  PostgreSQL port (default: 5432)
#   PGDATABASE              Database name (default: agent_harbor)
#   PGUSER                  Database user (default: agent_harbor)
#   PGPASSWORD              Database password (required)
#   AWS_S3_BUCKET           S3 bucket for backups (e.g., s3://my-backups/postgres)
#   AWS_PROFILE             AWS CLI profile (optional)
#   RCLONE_REMOTE           Rclone remote path (e.g., remote:backups/postgres)
#   GPG_RECIPIENT           GPG key ID for encryption (required if --encrypt)
#   BACKUP_NOTIFICATION_URL Webhook URL for backup notifications (optional)
#
# Exit Codes:
#   0 - Success
#   1 - General error
#   2 - Configuration error
#   3 - Backup failed
#   4 - Upload failed
#   5 - Verification failed

set -euo pipefail

# Default configuration
BACKUP_TYPE="full"
TENANT_ID=""
COMPRESSION="zstd"
ENCRYPT=false
UPLOAD=false
STORAGE_BACKEND="s3"
RETENTION_DAYS=30
VERIFY=false
OUTPUT_DIR="${BACKUP_OUTPUT_DIR:-/var/backups/postgres}"

# PostgreSQL connection defaults
PGHOST="${PGHOST:-localhost}"
PGPORT="${PGPORT:-5432}"
PGDATABASE="${PGDATABASE:-agent_harbor}"
PGUSER="${PGUSER:-agent_harbor}"

# Timestamp for backup files
TIMESTAMP=$(date +%Y%m%d_%H%M%S)
BACKUP_DATE=$(date +%Y-%m-%d)

# Logging functions
log() {
    echo "[$(date +'%Y-%m-%d %H:%M:%S')] $*" >&2
}

error() {
    log "ERROR: $*" >&2
}

fatal() {
    error "$*"
    exit "${2:-1}"
}

# Parse command-line arguments
parse_args() {
    while [[ $# -gt 0 ]]; do
        case $1 in
            --type=*)
                BACKUP_TYPE="${1#*=}"
                shift
                ;;
            --tenant-id=*)
                TENANT_ID="${1#*=}"
                shift
                ;;
            --compression=*)
                COMPRESSION="${1#*=}"
                shift
                ;;
            --encrypt)
                ENCRYPT=true
                shift
                ;;
            --upload)
                UPLOAD=true
                shift
                ;;
            --storage-backend=*)
                STORAGE_BACKEND="${1#*=}"
                shift
                ;;
            --retention-days=*)
                RETENTION_DAYS="${1#*=}"
                shift
                ;;
            --verify)
                VERIFY=true
                shift
                ;;
            --output-dir=*)
                OUTPUT_DIR="${1#*=}"
                shift
                ;;
            --help)
                grep '^#' "$0" | sed 's/^# \?//'
                exit 0
                ;;
            *)
                fatal "Unknown option: $1" 2
                ;;
        esac
    done
}

# Validate configuration
validate_config() {
    # Check required commands
    local required_cmds=("pg_dump" "psql")
    for cmd in "${required_cmds[@]}"; do
        if ! command -v "$cmd" &> /dev/null; then
            fatal "Required command not found: $cmd" 2
        fi
    done

    # Check compression tools
    case "$COMPRESSION" in
        gzip)
            command -v gzip &> /dev/null || fatal "gzip not found" 2
            ;;
        zstd)
            command -v zstd &> /dev/null || fatal "zstd not found" 2
            ;;
        none)
            ;;
        *)
            fatal "Invalid compression method: $COMPRESSION" 2
            ;;
    esac

    # Check encryption
    if [[ "$ENCRYPT" == true ]]; then
        command -v gpg &> /dev/null || fatal "gpg not found" 2
        [[ -n "${GPG_RECIPIENT:-}" ]] || fatal "GPG_RECIPIENT not set" 2
    fi

    # Check upload configuration
    if [[ "$UPLOAD" == true ]]; then
        case "$STORAGE_BACKEND" in
            s3)
                command -v aws &> /dev/null || fatal "aws CLI not found" 2
                [[ -n "${AWS_S3_BUCKET:-}" ]] || fatal "AWS_S3_BUCKET not set" 2
                ;;
            rclone)
                command -v rclone &> /dev/null || fatal "rclone not found" 2
                [[ -n "${RCLONE_REMOTE:-}" ]] || fatal "RCLONE_REMOTE not set" 2
                ;;
            *)
                fatal "Invalid storage backend: $STORAGE_BACKEND" 2
                ;;
        esac
    fi

    # Check PostgreSQL password
    [[ -n "${PGPASSWORD:-}" ]] || fatal "PGPASSWORD not set" 2

    # Create output directory
    mkdir -p "$OUTPUT_DIR" || fatal "Failed to create output directory: $OUTPUT_DIR" 2
}

# Get file extension based on compression
get_extension() {
    case "$COMPRESSION" in
        gzip) echo ".gz" ;;
        zstd) echo ".zst" ;;
        none) echo "" ;;
    esac
}

# Compress backup file
compress_file() {
    local input="$1"
    local output="$2"

    log "Compressing backup..."
    case "$COMPRESSION" in
        gzip)
            gzip -c "$input" > "$output" || fatal "Compression failed" 3
            ;;
        zstd)
            zstd -19 -T0 -q "$input" -o "$output" || fatal "Compression failed" 3
            ;;
        none)
            cp "$input" "$output" || fatal "Copy failed" 3
            ;;
    esac
}

# Encrypt backup file
encrypt_file() {
    local input="$1"
    local output="$2"

    log "Encrypting backup..."
    gpg --encrypt --recipient "$GPG_RECIPIENT" --output "$output" "$input" \
        || fatal "Encryption failed" 3
}

# Perform full database backup
backup_full() {
    local backup_file="${OUTPUT_DIR}/agent_harbor_full_${TIMESTAMP}.sql"
    local final_file="$backup_file"

    log "Starting full database backup..."
    log "Database: $PGDATABASE"
    log "Host: $PGHOST:$PGPORT"

    # Perform pg_dump with custom format for parallel restore support
    export PGPASSWORD
    pg_dump -h "$PGHOST" -p "$PGPORT" -U "$PGUSER" -d "$PGDATABASE" \
        --format=custom \
        --compress=0 \
        --verbose \
        --file="$backup_file" 2>&1 | tee "${backup_file}.log" \
        || fatal "pg_dump failed" 3

    log "Backup completed: $backup_file"
    log "Backup size: $(du -h "$backup_file" | cut -f1)"

    # Add compression extension
    local ext=$(get_extension)
    if [[ -n "$ext" ]]; then
        final_file="${backup_file}${ext}"
        compress_file "$backup_file" "$final_file"
        rm -f "$backup_file"
    fi

    # Encrypt if requested
    if [[ "$ENCRYPT" == true ]]; then
        local encrypted_file="${final_file}.gpg"
        encrypt_file "$final_file" "$encrypted_file"
        rm -f "$final_file"
        final_file="$encrypted_file"
    fi

    # Write metadata
    write_metadata "$final_file" "full" ""

    echo "$final_file"
}

# Perform tenant-specific backup
backup_tenant() {
    local tenant_id="$1"
    local backup_file="${OUTPUT_DIR}/agent_harbor_tenant_${tenant_id}_${TIMESTAMP}.sql"
    local final_file="$backup_file"

    log "Starting tenant backup..."
    log "Tenant ID: $tenant_id"
    log "Database: $PGDATABASE"
    log "Host: $PGHOST:$PGPORT"

    # Query to check if tenant exists
    export PGPASSWORD
    local tenant_exists
    tenant_exists=$(psql -h "$PGHOST" -p "$PGPORT" -U "$PGUSER" -d "$PGDATABASE" \
        -t -c "SELECT EXISTS(SELECT 1 FROM tenants WHERE id = '$tenant_id'::UUID);" \
        | tr -d '[:space:]')

    if [[ "$tenant_exists" != "t" ]]; then
        fatal "Tenant not found: $tenant_id" 3
    fi

    # Create a temporary SQL script to export tenant data
    local temp_script="${OUTPUT_DIR}/tenant_backup_${tenant_id}_${TIMESTAMP}.tmp.sql"
    cat > "$temp_script" <<EOF
-- Backup for tenant: $tenant_id
-- Generated: $(date -Iseconds)

BEGIN;

-- Set transaction to serializable for consistent snapshot
SET TRANSACTION ISOLATION LEVEL SERIALIZABLE;

-- Export tenant record
COPY (SELECT * FROM tenants WHERE id = '$tenant_id'::UUID) TO STDOUT WITH (FORMAT CSV, HEADER);

-- Export tenant data from all tables
\echo 'Exporting tenant data...'

EOF

    # Tables with tenant_id (from migration)
    local tenant_tables=(
        "repos" "workspaces" "agents" "runtimes" "tasks"
        "sessions" "task_launch_params" "drafts" "events"
        "fs_snapshots" "feedback_requests" "audit_events"
    )

    for table in "${tenant_tables[@]}"; do
        cat >> "$temp_script" <<EOF
-- Export $table
COPY (SELECT * FROM $table WHERE tenant_id = '$tenant_id'::UUID) TO STDOUT WITH (FORMAT CSV, HEADER);

EOF
    done

    cat >> "$temp_script" <<EOF
COMMIT;
EOF

    # Execute the backup script
    psql -h "$PGHOST" -p "$PGPORT" -U "$PGUSER" -d "$PGDATABASE" \
        -f "$temp_script" > "$backup_file" 2>&1 \
        || fatal "Tenant backup failed" 3

    rm -f "$temp_script"

    log "Backup completed: $backup_file"
    log "Backup size: $(du -h "$backup_file" | cut -f1)"

    # Add compression extension
    local ext=$(get_extension)
    if [[ -n "$ext" ]]; then
        final_file="${backup_file}${ext}"
        compress_file "$backup_file" "$final_file"
        rm -f "$backup_file"
    fi

    # Encrypt if requested
    if [[ "$ENCRYPT" == true ]]; then
        local encrypted_file="${final_file}.gpg"
        encrypt_file "$final_file" "$encrypted_file"
        rm -f "$final_file"
        final_file="$encrypted_file"
    fi

    # Write metadata
    write_metadata "$final_file" "tenant" "$tenant_id"

    echo "$final_file"
}

# Backup all tenants
backup_all_tenants() {
    log "Starting backup for all tenants..."

    export PGPASSWORD
    local tenant_ids
    tenant_ids=$(psql -h "$PGHOST" -p "$PGPORT" -U "$PGUSER" -d "$PGDATABASE" \
        -t -c "SELECT id FROM tenants WHERE status = 'active';" \
        | grep -v '^$' | tr -d '[:space:]')

    local backup_files=()
    for tenant_id in $tenant_ids; do
        log "Backing up tenant: $tenant_id"
        local backup_file
        backup_file=$(backup_tenant "$tenant_id")
        backup_files+=("$backup_file")
    done

    echo "${backup_files[@]}"
}

# Write backup metadata
write_metadata() {
    local backup_file="$1"
    local backup_type="$2"
    local tenant_id="$3"

    local metadata_file="${backup_file}.metadata.json"

    cat > "$metadata_file" <<EOF
{
  "timestamp": "$(date -Iseconds)",
  "backup_type": "$backup_type",
  "tenant_id": "$tenant_id",
  "database": "$PGDATABASE",
  "host": "$PGHOST",
  "port": $PGPORT,
  "compression": "$COMPRESSION",
  "encrypted": $ENCRYPT,
  "file": "$(basename "$backup_file")",
  "size": $(stat -c%s "$backup_file"),
  "md5sum": "$(md5sum "$backup_file" | cut -d' ' -f1)",
  "sha256sum": "$(sha256sum "$backup_file" | cut -d' ' -f1)"
}
EOF

    log "Metadata written: $metadata_file"
}

# Verify backup integrity
verify_backup() {
    local backup_file="$1"

    log "Verifying backup integrity..."

    # Check if metadata exists
    local metadata_file="${backup_file}.metadata.json"
    if [[ ! -f "$metadata_file" ]]; then
        error "Metadata file not found: $metadata_file"
        return 1
    fi

    # Verify checksums
    local expected_md5
    local expected_sha256
    expected_md5=$(jq -r '.md5sum' "$metadata_file")
    expected_sha256=$(jq -r '.sha256sum' "$metadata_file")

    local actual_md5
    local actual_sha256
    actual_md5=$(md5sum "$backup_file" | cut -d' ' -f1)
    actual_sha256=$(sha256sum "$backup_file" | cut -d' ' -f1)

    if [[ "$actual_md5" != "$expected_md5" ]]; then
        error "MD5 checksum mismatch!"
        error "Expected: $expected_md5"
        error "Actual: $actual_md5"
        return 1
    fi

    if [[ "$actual_sha256" != "$expected_sha256" ]]; then
        error "SHA256 checksum mismatch!"
        error "Expected: $expected_sha256"
        error "Actual: $actual_sha256"
        return 1
    fi

    log "Backup verification successful"
    return 0
}

# Upload backup to cloud storage
upload_backup() {
    local backup_file="$1"
    local metadata_file="${backup_file}.metadata.json"

    log "Uploading backup to cloud storage..."
    log "Backend: $STORAGE_BACKEND"

    local remote_path
    case "$STORAGE_BACKEND" in
        s3)
            remote_path="${AWS_S3_BUCKET}/${BACKUP_DATE}/$(basename "$backup_file")"
            local aws_cmd="aws s3 cp"
            [[ -n "${AWS_PROFILE:-}" ]] && aws_cmd="$aws_cmd --profile $AWS_PROFILE"

            $aws_cmd "$backup_file" "$remote_path" || fatal "Upload failed" 4
            $aws_cmd "$metadata_file" "${remote_path}.metadata.json" || fatal "Upload failed" 4

            log "Uploaded to: $remote_path"
            ;;
        rclone)
            remote_path="${RCLONE_REMOTE}/${BACKUP_DATE}/"
            rclone copy "$backup_file" "$remote_path" || fatal "Upload failed" 4
            rclone copy "$metadata_file" "$remote_path" || fatal "Upload failed" 4

            log "Uploaded to: $remote_path"
            ;;
    esac
}

# Clean up old backups
cleanup_old_backups() {
    log "Cleaning up backups older than $RETENTION_DAYS days..."

    # Clean local backups
    find "$OUTPUT_DIR" -name "agent_harbor_*.sql*" -mtime "+$RETENTION_DAYS" -delete
    find "$OUTPUT_DIR" -name "*.metadata.json" -mtime "+$RETENTION_DAYS" -delete

    # Clean remote backups
    if [[ "$UPLOAD" == true ]]; then
        case "$STORAGE_BACKEND" in
            s3)
                local cutoff_date
                cutoff_date=$(date -d "$RETENTION_DAYS days ago" +%Y-%m-%d)
                log "Deleting S3 backups before: $cutoff_date"

                local aws_cmd="aws s3 ls"
                [[ -n "${AWS_PROFILE:-}" ]] && aws_cmd="$aws_cmd --profile $AWS_PROFILE"

                # List and delete old backups
                $aws_cmd "$AWS_S3_BUCKET/" | while read -r line; do
                    local date_dir
                    date_dir=$(echo "$line" | awk '{print $2}' | tr -d '/')
                    if [[ "$date_dir" < "$cutoff_date" ]]; then
                        log "Deleting old backup directory: $date_dir"
                        aws s3 rm --recursive "${AWS_S3_BUCKET}/${date_dir}/" \
                            ${AWS_PROFILE:+--profile "$AWS_PROFILE"}
                    fi
                done
                ;;
            rclone)
                log "Note: rclone retention cleanup not implemented (use rclone filters)"
                ;;
        esac
    fi

    log "Cleanup completed"
}

# Send notification
send_notification() {
    local status="$1"
    local message="$2"

    if [[ -n "${BACKUP_NOTIFICATION_URL:-}" ]]; then
        local payload
        payload=$(cat <<EOF
{
  "status": "$status",
  "message": "$message",
  "timestamp": "$(date -Iseconds)",
  "host": "$(hostname)",
  "database": "$PGDATABASE",
  "backup_type": "$BACKUP_TYPE"
}
EOF
)
        curl -X POST -H "Content-Type: application/json" \
            -d "$payload" "$BACKUP_NOTIFICATION_URL" \
            || log "Warning: Failed to send notification"
    fi
}

# Main function
main() {
    parse_args "$@"
    validate_config

    log "=========================================="
    log "Agent Harbor PostgreSQL Backup"
    log "=========================================="
    log "Type: $BACKUP_TYPE"
    log "Compression: $COMPRESSION"
    log "Encryption: $ENCRYPT"
    log "Upload: $UPLOAD"
    log "Verify: $VERIFY"
    log "=========================================="

    local backup_files=()

    case "$BACKUP_TYPE" in
        full)
            backup_files+=("$(backup_full)")
            ;;
        tenant)
            if [[ -z "$TENANT_ID" ]]; then
                # Backup all tenants
                mapfile -t backup_files < <(backup_all_tenants)
            else
                # Backup specific tenant
                backup_files+=("$(backup_tenant "$TENANT_ID")")
            fi
            ;;
        wal)
            fatal "WAL archiving should be configured in PostgreSQL. See documentation." 3
            ;;
        *)
            fatal "Invalid backup type: $BACKUP_TYPE" 2
            ;;
    esac

    # Verify backups
    if [[ "$VERIFY" == true ]]; then
        for backup_file in "${backup_files[@]}"; do
            verify_backup "$backup_file" || fatal "Backup verification failed" 5
        done
    fi

    # Upload backups
    if [[ "$UPLOAD" == true ]]; then
        for backup_file in "${backup_files[@]}"; do
            upload_backup "$backup_file"
        done
    fi

    # Cleanup old backups
    cleanup_old_backups

    log "=========================================="
    log "Backup completed successfully!"
    log "Files:"
    for backup_file in "${backup_files[@]}"; do
        log "  - $backup_file"
    done
    log "=========================================="

    send_notification "success" "Backup completed successfully"

    return 0
}

# Handle errors
trap 'send_notification "error" "Backup failed with exit code $?"' ERR

# Run main function
main "$@"
