#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# PostgreSQL Restore Script for Agent Harbor
#
# This script performs PostgreSQL restore operations with support for:
# - Full database restore from pg_dump backups
# - Tenant-specific restore (restore single tenant data)
# - Point-in-Time Recovery (PITR) using WAL archives
# - Backup download from cloud storage (S3/rclone)
# - Decryption and decompression
# - Pre-restore validation and post-restore verification
# - Tenant isolation enforcement
#
# Usage:
#   ./pg-restore.sh [OPTIONS]
#
# Options:
#   --type=TYPE              Restore type: full, tenant, pitr (default: full)
#   --backup-file=PATH       Path to backup file to restore
#   --tenant-id=ID           Specific tenant ID to restore (for tenant type)
#   --target-time=TIME       Target time for PITR (ISO 8601 format)
#   --target-db=NAME         Target database name (default: agent_harbor)
#   --download               Download backup from cloud storage
#   --storage-backend=TYPE   Storage backend: s3, rclone (default: s3)
#   --remote-path=PATH       Remote backup path to download
#   --decrypt                Decrypt backup before restore (requires GPG)
#   --decompress=METHOD      Decompression: auto, gzip, zstd, none (default: auto)
#   --verify-before          Verify backup integrity before restore
#   --verify-after           Verify database integrity after restore
#   --clean                  Drop existing database before restore (DANGEROUS)
#   --skip-tenant-check      Skip tenant isolation verification (DANGEROUS)
#   --dry-run                Show what would be restored without making changes
#   --help                   Display this help message
#
# Environment Variables:
#   PGHOST                  PostgreSQL host (default: localhost)
#   PGPORT                  PostgreSQL port (default: 5432)
#   PGDATABASE              Database name (default: agent_harbor)
#   PGUSER                  Database user (default: agent_harbor)
#   PGPASSWORD              Database password (required)
#   AWS_S3_BUCKET           S3 bucket for backups
#   AWS_PROFILE             AWS CLI profile (optional)
#   RCLONE_REMOTE           Rclone remote path
#   GPG_PASSPHRASE          GPG passphrase for decryption (if encrypted)
#   RESTORE_WORK_DIR        Working directory (default: /tmp/pg-restore)
#
# Exit Codes:
#   0 - Success
#   1 - General error
#   2 - Configuration error
#   3 - Restore failed
#   4 - Download failed
#   5 - Verification failed
#   6 - Tenant isolation violation

set -euo pipefail

# Default configuration
RESTORE_TYPE="full"
BACKUP_FILE=""
TENANT_ID=""
TARGET_TIME=""
TARGET_DB="${PGDATABASE:-agent_harbor}"
DOWNLOAD=false
STORAGE_BACKEND="s3"
REMOTE_PATH=""
DECRYPT=false
DECOMPRESS="auto"
VERIFY_BEFORE=false
VERIFY_AFTER=false
CLEAN=false
SKIP_TENANT_CHECK=false
DRY_RUN=false

# PostgreSQL connection defaults
PGHOST="${PGHOST:-localhost}"
PGPORT="${PGPORT:-5432}"
PGUSER="${PGUSER:-agent_harbor}"

# Working directory
WORK_DIR="${RESTORE_WORK_DIR:-/tmp/pg-restore}"
TIMESTAMP=$(date +%Y%m%d_%H%M%S)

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
                RESTORE_TYPE="${1#*=}"
                shift
                ;;
            --backup-file=*)
                BACKUP_FILE="${1#*=}"
                shift
                ;;
            --tenant-id=*)
                TENANT_ID="${1#*=}"
                shift
                ;;
            --target-time=*)
                TARGET_TIME="${1#*=}"
                shift
                ;;
            --target-db=*)
                TARGET_DB="${1#*=}"
                shift
                ;;
            --download)
                DOWNLOAD=true
                shift
                ;;
            --storage-backend=*)
                STORAGE_BACKEND="${1#*=}"
                shift
                ;;
            --remote-path=*)
                REMOTE_PATH="${1#*=}"
                shift
                ;;
            --decrypt)
                DECRYPT=true
                shift
                ;;
            --decompress=*)
                DECOMPRESS="${1#*=}"
                shift
                ;;
            --verify-before)
                VERIFY_BEFORE=true
                shift
                ;;
            --verify-after)
                VERIFY_AFTER=true
                shift
                ;;
            --clean)
                CLEAN=true
                shift
                ;;
            --skip-tenant-check)
                SKIP_TENANT_CHECK=true
                shift
                ;;
            --dry-run)
                DRY_RUN=true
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
    local required_cmds=("pg_restore" "psql")
    for cmd in "${required_cmds[@]}"; do
        if ! command -v "$cmd" &> /dev/null; then
            fatal "Required command not found: $cmd" 2
        fi
    done

    # Check backup file
    if [[ "$DOWNLOAD" == false && -z "$BACKUP_FILE" ]]; then
        fatal "Either --backup-file or --download must be specified" 2
    fi

    if [[ "$DOWNLOAD" == false && ! -f "$BACKUP_FILE" ]]; then
        fatal "Backup file not found: $BACKUP_FILE" 2
    fi

    # Check download configuration
    if [[ "$DOWNLOAD" == true ]]; then
        [[ -n "$REMOTE_PATH" ]] || fatal "Remote path required for download" 2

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

    # Check decryption
    if [[ "$DECRYPT" == true ]]; then
        command -v gpg &> /dev/null || fatal "gpg not found" 2
    fi

    # Check PostgreSQL password
    [[ -n "${PGPASSWORD:-}" ]] || fatal "PGPASSWORD not set" 2

    # Create work directory
    mkdir -p "$WORK_DIR" || fatal "Failed to create work directory: $WORK_DIR" 2

    # Validate tenant restore
    if [[ "$RESTORE_TYPE" == "tenant" && -z "$TENANT_ID" ]]; then
        fatal "Tenant ID required for tenant restore" 2
    fi

    # Validate PITR
    if [[ "$RESTORE_TYPE" == "pitr" && -z "$TARGET_TIME" ]]; then
        fatal "Target time required for PITR" 2
    fi
}

# Download backup from cloud storage
download_backup() {
    log "Downloading backup from cloud storage..."
    log "Backend: $STORAGE_BACKEND"
    log "Remote path: $REMOTE_PATH"

    local local_file="${WORK_DIR}/$(basename "$REMOTE_PATH")"
    local metadata_file="${local_file}.metadata.json"

    case "$STORAGE_BACKEND" in
        s3)
            local aws_cmd="aws s3 cp"
            [[ -n "${AWS_PROFILE:-}" ]] && aws_cmd="$aws_cmd --profile $AWS_PROFILE"

            $aws_cmd "${AWS_S3_BUCKET}/${REMOTE_PATH}" "$local_file" \
                || fatal "Download failed" 4
            $aws_cmd "${AWS_S3_BUCKET}/${REMOTE_PATH}.metadata.json" "$metadata_file" \
                || log "Warning: Metadata not found"
            ;;
        rclone)
            rclone copy "${RCLONE_REMOTE}/${REMOTE_PATH}" "$WORK_DIR" \
                || fatal "Download failed" 4
            rclone copy "${RCLONE_REMOTE}/${REMOTE_PATH}.metadata.json" "$WORK_DIR" \
                || log "Warning: Metadata not found"
            ;;
    esac

    log "Downloaded to: $local_file"
    echo "$local_file"
}

# Detect compression format
detect_compression() {
    local file="$1"

    case "$file" in
        *.gz)
            echo "gzip"
            ;;
        *.zst)
            echo "zstd"
            ;;
        *)
            # Try to detect by file magic
            if file "$file" | grep -q "gzip compressed"; then
                echo "gzip"
            elif file "$file" | grep -q "Zstandard compressed"; then
                echo "zstd"
            else
                echo "none"
            fi
            ;;
    esac
}

# Decrypt backup file
decrypt_file() {
    local input="$1"
    local output="$2"

    log "Decrypting backup..."

    if [[ -n "${GPG_PASSPHRASE:-}" ]]; then
        echo "$GPG_PASSPHRASE" | gpg --batch --yes --passphrase-fd 0 \
            --output "$output" --decrypt "$input" \
            || fatal "Decryption failed" 3
    else
        gpg --output "$output" --decrypt "$input" \
            || fatal "Decryption failed" 3
    fi
}

# Decompress backup file
decompress_file() {
    local input="$1"
    local output="$2"
    local method="$3"

    log "Decompressing backup..."
    log "Method: $method"

    case "$method" in
        gzip)
            gunzip -c "$input" > "$output" || fatal "Decompression failed" 3
            ;;
        zstd)
            zstd -d -c "$input" > "$output" || fatal "Decompression failed" 3
            ;;
        none)
            cp "$input" "$output" || fatal "Copy failed" 3
            ;;
        *)
            fatal "Unknown compression method: $method" 3
            ;;
    esac
}

# Verify backup integrity
verify_backup() {
    local backup_file="$1"

    log "Verifying backup integrity..."

    # Check if metadata exists
    local metadata_file="${backup_file}.metadata.json"
    if [[ ! -f "$metadata_file" ]]; then
        log "Warning: Metadata file not found, skipping checksum verification"
        return 0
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

# Prepare backup file for restore
prepare_backup() {
    local backup_file="$1"
    local prepared_file="$backup_file"

    # Decrypt if needed
    if [[ "$DECRYPT" == true ]]; then
        local decrypted_file="${WORK_DIR}/decrypted_${TIMESTAMP}.sql"
        decrypt_file "$backup_file" "$decrypted_file"
        prepared_file="$decrypted_file"
        backup_file="$decrypted_file"
    fi

    # Detect compression
    local compression
    if [[ "$DECOMPRESS" == "auto" ]]; then
        compression=$(detect_compression "$backup_file")
    else
        compression="$DECOMPRESS"
    fi

    # Decompress if needed
    if [[ "$compression" != "none" ]]; then
        local decompressed_file="${WORK_DIR}/decompressed_${TIMESTAMP}.sql"
        decompress_file "$backup_file" "$decompressed_file" "$compression"
        prepared_file="$decompressed_file"
    fi

    echo "$prepared_file"
}

# Check if tenant exists
check_tenant_exists() {
    local tenant_id="$1"

    export PGPASSWORD
    local tenant_exists
    tenant_exists=$(psql -h "$PGHOST" -p "$PGPORT" -U "$PGUSER" -d "$TARGET_DB" \
        -t -c "SELECT EXISTS(SELECT 1 FROM tenants WHERE id = '$tenant_id'::UUID);" \
        | tr -d '[:space:]')

    [[ "$tenant_exists" == "t" ]]
}

# Perform full database restore
restore_full() {
    local backup_file="$1"

    log "Starting full database restore..."
    log "Database: $TARGET_DB"
    log "Host: $PGHOST:$PGPORT"
    log "Backup file: $backup_file"

    if [[ "$CLEAN" == true ]]; then
        log "WARNING: Dropping existing database!"
        if [[ "$DRY_RUN" == false ]]; then
            export PGPASSWORD
            psql -h "$PGHOST" -p "$PGPORT" -U "$PGUSER" -d postgres \
                -c "DROP DATABASE IF EXISTS $TARGET_DB;" \
                || fatal "Failed to drop database" 3
            psql -h "$PGHOST" -p "$PGPORT" -U "$PGUSER" -d postgres \
                -c "CREATE DATABASE $TARGET_DB OWNER $PGUSER;" \
                || fatal "Failed to create database" 3
        fi
    fi

    if [[ "$DRY_RUN" == true ]]; then
        log "DRY RUN: Would restore database from $backup_file"
        return 0
    fi

    # Perform restore using pg_restore
    export PGPASSWORD
    pg_restore -h "$PGHOST" -p "$PGPORT" -U "$PGUSER" -d "$TARGET_DB" \
        --verbose \
        --no-owner \
        --no-acl \
        "$backup_file" 2>&1 | tee "${WORK_DIR}/restore_${TIMESTAMP}.log" \
        || fatal "pg_restore failed" 3

    log "Restore completed successfully"
}

# Perform tenant-specific restore
restore_tenant() {
    local backup_file="$1"
    local tenant_id="$2"

    log "Starting tenant restore..."
    log "Tenant ID: $tenant_id"
    log "Database: $TARGET_DB"
    log "Host: $PGHOST:$PGPORT"
    log "Backup file: $backup_file"

    # Check if tenant already exists
    if [[ "$SKIP_TENANT_CHECK" == false ]]; then
        export PGPASSWORD
        if check_tenant_exists "$tenant_id"; then
            log "ERROR: Tenant already exists: $tenant_id"
            log "This could cause data conflicts or overwrite existing data."
            log "Options:"
            log "  1. Delete the existing tenant first"
            log "  2. Use a different tenant ID"
            log "  3. Use --skip-tenant-check (DANGEROUS)"
            fatal "Tenant isolation check failed" 6
        fi
    fi

    if [[ "$DRY_RUN" == true ]]; then
        log "DRY RUN: Would restore tenant $tenant_id from $backup_file"
        return 0
    fi

    # Execute the restore
    # Note: This is a simplified CSV-based restore. For production, consider
    # using pg_restore with custom format and table filtering.
    export PGPASSWORD
    psql -h "$PGHOST" -p "$PGPORT" -U "$PGUSER" -d "$TARGET_DB" \
        -f "$backup_file" 2>&1 | tee "${WORK_DIR}/restore_tenant_${tenant_id}_${TIMESTAMP}.log" \
        || fatal "Tenant restore failed" 3

    log "Tenant restore completed successfully"
}

# Perform Point-in-Time Recovery (PITR)
restore_pitr() {
    local target_time="$1"

    log "Starting Point-in-Time Recovery..."
    log "Target time: $target_time"
    log "Database: $TARGET_DB"

    # PITR requires WAL archiving to be configured
    # This is a placeholder implementation. For production PITR:
    # 1. Stop PostgreSQL
    # 2. Restore base backup
    # 3. Create recovery.conf with recovery_target_time
    # 4. Copy WAL files to pg_wal/
    # 5. Start PostgreSQL in recovery mode
    # 6. Wait for recovery to complete
    # 7. Promote to primary

    log "PITR requires manual configuration of PostgreSQL recovery settings."
    log "Please refer to the PostgreSQL documentation and the Agent Harbor"
    log "backup/recovery guide for detailed PITR procedures."
    log ""
    log "Key steps:"
    log "1. Restore the base backup (use --type=full)"
    log "2. Configure recovery.conf with recovery_target_time='$target_time'"
    log "3. Ensure WAL archives are accessible"
    log "4. Start PostgreSQL in recovery mode"
    log "5. Monitor recovery progress"
    log "6. Promote when ready"

    if [[ "$DRY_RUN" == false ]]; then
        fatal "PITR must be performed manually. See documentation." 3
    fi
}

# Verify database integrity after restore
verify_database() {
    log "Verifying database integrity..."

    export PGPASSWORD

    # Check if we can connect
    psql -h "$PGHOST" -p "$PGPORT" -U "$PGUSER" -d "$TARGET_DB" \
        -c "SELECT 1;" > /dev/null \
        || fatal "Cannot connect to database" 5

    # Check table counts
    log "Checking table counts..."
    local tables=(
        "tenants" "repos" "workspaces" "agents" "runtimes"
        "tasks" "sessions" "task_launch_params" "drafts"
        "events" "fs_snapshots" "feedback_requests" "audit_events" "kv"
    )

    for table in "${tables[@]}"; do
        local count
        count=$(psql -h "$PGHOST" -p "$PGPORT" -U "$PGUSER" -d "$TARGET_DB" \
            -t -c "SELECT COUNT(*) FROM $table;" | tr -d '[:space:]')
        log "  $table: $count rows"
    done

    # Check tenant isolation (if tenant restore)
    if [[ -n "$TENANT_ID" && "$SKIP_TENANT_CHECK" == false ]]; then
        log "Verifying tenant isolation..."

        # Check that all tenant-scoped tables have correct tenant_id
        local tenant_tables=(
            "repos" "workspaces" "agents" "runtimes" "tasks"
            "sessions" "task_launch_params" "drafts" "events"
            "fs_snapshots" "feedback_requests" "audit_events"
        )

        for table in "${tenant_tables[@]}"; do
            local count
            count=$(psql -h "$PGHOST" -p "$PGPORT" -U "$PGUSER" -d "$TARGET_DB" \
                -t -c "SELECT COUNT(*) FROM $table WHERE tenant_id = '$TENANT_ID'::UUID;" \
                | tr -d '[:space:]')
            log "  $table (tenant $TENANT_ID): $count rows"

            # Check for rows with different tenant_id (should be 0)
            local other_count
            other_count=$(psql -h "$PGHOST" -p "$PGPORT" -U "$PGUSER" -d "$TARGET_DB" \
                -t -c "SELECT COUNT(*) FROM $table WHERE tenant_id != '$TENANT_ID'::UUID;" \
                | tr -d '[:space:]')

            if [[ "$other_count" -gt 0 ]]; then
                error "Found $other_count rows in $table with different tenant_id!"
                fatal "Tenant isolation verification failed" 6
            fi
        done
    fi

    log "Database verification completed successfully"
}

# Cleanup work directory
cleanup() {
    log "Cleaning up work directory..."
    rm -rf "$WORK_DIR"
}

# Main function
main() {
    parse_args "$@"
    validate_config

    log "=========================================="
    log "Agent Harbor PostgreSQL Restore"
    log "=========================================="
    log "Type: $RESTORE_TYPE"
    log "Target DB: $TARGET_DB"
    log "Dry run: $DRY_RUN"
    log "=========================================="

    # Download backup if needed
    if [[ "$DOWNLOAD" == true ]]; then
        BACKUP_FILE=$(download_backup)
    fi

    # Verify backup before restore
    if [[ "$VERIFY_BEFORE" == true ]]; then
        verify_backup "$BACKUP_FILE" || fatal "Backup verification failed" 5
    fi

    # Prepare backup (decrypt/decompress)
    local prepared_file
    prepared_file=$(prepare_backup "$BACKUP_FILE")

    # Perform restore
    case "$RESTORE_TYPE" in
        full)
            restore_full "$prepared_file"
            ;;
        tenant)
            restore_tenant "$prepared_file" "$TENANT_ID"
            ;;
        pitr)
            restore_pitr "$TARGET_TIME"
            ;;
        *)
            fatal "Invalid restore type: $RESTORE_TYPE" 2
            ;;
    esac

    # Verify database after restore
    if [[ "$VERIFY_AFTER" == true && "$DRY_RUN" == false ]]; then
        verify_database
    fi

    # Cleanup
    if [[ "$DRY_RUN" == false ]]; then
        cleanup
    fi

    log "=========================================="
    log "Restore completed successfully!"
    log "=========================================="

    return 0
}

# Handle errors
trap 'error "Restore failed with exit code $?"' ERR

# Run main function
main "$@"
