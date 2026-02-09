#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# PostgreSQL WAL Archive Script for Agent Harbor
#
# This script is called by PostgreSQL's archive_command to archive WAL files.
# It provides:
# - Local WAL archive storage
# - S3/cloud storage upload for offsite backups
# - Compression of old WAL files
# - Automatic cleanup based on retention policy
#
# PostgreSQL Configuration (postgresql.conf):
#   wal_level = replica
#   archive_mode = on
#   archive_command = '/usr/local/bin/archive-wal.sh %p %f'
#   archive_timeout = 300
#
# Called by PostgreSQL with:
#   %p = full path of WAL file to archive
#   %f = WAL file name
#
# Environment Variables:
#   WAL_ARCHIVE_DIR     Local WAL archive directory (default: /var/lib/postgresql/wal_archive)
#   AWS_S3_BUCKET       S3 bucket for WAL archives (e.g., s3://backups/wal_archive)
#   AWS_PROFILE         AWS CLI profile (optional)
#   RCLONE_REMOTE       Rclone remote path (alternative to S3)
#   WAL_COMPRESSION     Enable compression for old WAL files (default: true)
#   WAL_RETENTION_DAYS  Keep local WAL files for N days (default: 7)
#
# Exit Codes:
#   0 - Success (WAL file archived)
#   1 - Failure (PostgreSQL will retry)

set -euo pipefail

# Arguments from PostgreSQL
WAL_PATH="${1:-}"
WAL_FILE="${2:-}"

# Configuration
WAL_ARCHIVE_DIR="${WAL_ARCHIVE_DIR:-/var/lib/postgresql/wal_archive}"
AWS_S3_BUCKET="${AWS_S3_BUCKET:-}"
RCLONE_REMOTE="${RCLONE_REMOTE:-}"
WAL_COMPRESSION="${WAL_COMPRESSION:-true}"
WAL_RETENTION_DAYS="${WAL_RETENTION_DAYS:-7}"
STORAGE_BACKEND="${STORAGE_BACKEND:-s3}"

# Logging
log() {
    echo "[$(date +'%Y-%m-%d %H:%M:%S')] archive-wal: $*" >&2
}

error() {
    log "ERROR: $*" >&2
}

# Validate arguments
if [[ -z "$WAL_PATH" || -z "$WAL_FILE" ]]; then
    error "Usage: $0 <wal_path> <wal_file>"
    exit 1
fi

if [[ ! -f "$WAL_PATH" ]]; then
    error "WAL file not found: $WAL_PATH"
    exit 1
fi

# Create archive directory if it doesn't exist
mkdir -p "$WAL_ARCHIVE_DIR" || {
    error "Failed to create archive directory: $WAL_ARCHIVE_DIR"
    exit 1
}

# Copy WAL file to local archive
log "Archiving WAL file: $WAL_FILE"
cp "$WAL_PATH" "$WAL_ARCHIVE_DIR/$WAL_FILE" || {
    error "Failed to copy WAL file to archive"
    exit 1
}

# Verify the copy
if ! cmp -s "$WAL_PATH" "$WAL_ARCHIVE_DIR/$WAL_FILE"; then
    error "Copied WAL file differs from original!"
    rm -f "$WAL_ARCHIVE_DIR/$WAL_FILE"
    exit 1
fi

log "WAL file archived locally: $WAL_ARCHIVE_DIR/$WAL_FILE"

# Upload to cloud storage (if configured)
if [[ -n "$AWS_S3_BUCKET" || -n "$RCLONE_REMOTE" ]]; then
    case "$STORAGE_BACKEND" in
        s3)
            if [[ -n "$AWS_S3_BUCKET" ]]; then
                log "Uploading to S3: $AWS_S3_BUCKET"

                local aws_cmd="aws s3 cp"
                [[ -n "${AWS_PROFILE:-}" ]] && aws_cmd="$aws_cmd --profile $AWS_PROFILE"

                if $aws_cmd "$WAL_ARCHIVE_DIR/$WAL_FILE" "${AWS_S3_BUCKET}/${WAL_FILE}"; then
                    log "WAL file uploaded to S3"
                else
                    # Log error but don't fail (local archive succeeded)
                    error "Failed to upload to S3, but local archive succeeded"
                fi
            fi
            ;;
        rclone)
            if [[ -n "$RCLONE_REMOTE" ]]; then
                log "Uploading to rclone remote: $RCLONE_REMOTE"

                if rclone copy "$WAL_ARCHIVE_DIR/$WAL_FILE" "$RCLONE_REMOTE/"; then
                    log "WAL file uploaded via rclone"
                else
                    error "Failed to upload via rclone, but local archive succeeded"
                fi
            fi
            ;;
    esac
fi

# Compress old WAL files (older than 1 day)
if [[ "$WAL_COMPRESSION" == "true" ]]; then
    find "$WAL_ARCHIVE_DIR" -name "*.wal" -o -name "[0-9]*" -type f -mtime +1 ! -name "*.gz" -exec gzip {} \; 2>/dev/null || true
fi

# Delete old WAL files (older than retention period)
find "$WAL_ARCHIVE_DIR" -name "*.gz" -mtime "+$WAL_RETENTION_DAYS" -delete 2>/dev/null || true
find "$WAL_ARCHIVE_DIR" -name "[0-9]*" -type f ! -name "*.gz" -mtime "+$WAL_RETENTION_DAYS" -delete 2>/dev/null || true

log "WAL archiving completed successfully"
exit 0
