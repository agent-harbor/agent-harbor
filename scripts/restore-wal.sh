#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# PostgreSQL WAL Restore Script for Agent Harbor
#
# This script is called by PostgreSQL during Point-in-Time Recovery (PITR)
# to restore WAL files from the archive.
#
# It attempts to restore from:
# 1. Local WAL archive (uncompressed)
# 2. Local WAL archive (compressed)
# 3. S3/cloud storage
#
# PostgreSQL Configuration (postgresql.auto.conf or recovery.conf):
#   restore_command = '/usr/local/bin/restore-wal.sh %f %p'
#   recovery_target_time = '2026-02-09 14:30:00+00'
#
# Called by PostgreSQL with:
#   %f = WAL file name
#   %p = target path to restore to
#
# Environment Variables:
#   WAL_ARCHIVE_DIR     Local WAL archive directory (default: /var/lib/postgresql/wal_archive)
#   AWS_S3_BUCKET       S3 bucket for WAL archives
#   AWS_PROFILE         AWS CLI profile (optional)
#   RCLONE_REMOTE       Rclone remote path (alternative to S3)
#
# Exit Codes:
#   0 - Success (WAL file restored)
#   1 - Failure (WAL file not found or restore failed)

set -euo pipefail

# Arguments from PostgreSQL
WAL_FILE="${1:-}"
TARGET_PATH="${2:-}"

# Configuration
WAL_ARCHIVE_DIR="${WAL_ARCHIVE_DIR:-/var/lib/postgresql/wal_archive}"
AWS_S3_BUCKET="${AWS_S3_BUCKET:-}"
RCLONE_REMOTE="${RCLONE_REMOTE:-}"
STORAGE_BACKEND="${STORAGE_BACKEND:-s3}"

# Logging
log() {
    echo "[$(date +'%Y-%m-%d %H:%M:%S')] restore-wal: $*" >&2
}

error() {
    log "ERROR: $*" >&2
}

# Validate arguments
if [[ -z "$WAL_FILE" || -z "$TARGET_PATH" ]]; then
    error "Usage: $0 <wal_file> <target_path>"
    exit 1
fi

log "Restoring WAL file: $WAL_FILE"

# Try to restore from local archive (uncompressed)
if [[ -f "$WAL_ARCHIVE_DIR/$WAL_FILE" ]]; then
    log "Found WAL file in local archive (uncompressed)"
    cp "$WAL_ARCHIVE_DIR/$WAL_FILE" "$TARGET_PATH" || {
        error "Failed to copy WAL file from local archive"
        exit 1
    }
    log "WAL file restored from local archive"
    exit 0
fi

# Try to restore from local archive (compressed)
if [[ -f "$WAL_ARCHIVE_DIR/$WAL_FILE.gz" ]]; then
    log "Found WAL file in local archive (compressed)"
    gunzip -c "$WAL_ARCHIVE_DIR/$WAL_FILE.gz" > "$TARGET_PATH" || {
        error "Failed to decompress WAL file from local archive"
        exit 1
    }
    log "WAL file restored from local archive (compressed)"
    exit 0
fi

# Try to restore from cloud storage
log "WAL file not found in local archive, trying cloud storage..."

case "$STORAGE_BACKEND" in
    s3)
        if [[ -n "$AWS_S3_BUCKET" ]]; then
            log "Downloading from S3: $AWS_S3_BUCKET"

            local aws_cmd="aws s3 cp"
            [[ -n "${AWS_PROFILE:-}" ]] && aws_cmd="$aws_cmd --profile $AWS_PROFILE"

            if $aws_cmd "${AWS_S3_BUCKET}/${WAL_FILE}" "$TARGET_PATH" 2>/dev/null; then
                log "WAL file restored from S3"
                exit 0
            fi

            # Try compressed version
            if $aws_cmd "${AWS_S3_BUCKET}/${WAL_FILE}.gz" "${TARGET_PATH}.gz" 2>/dev/null; then
                gunzip -c "${TARGET_PATH}.gz" > "$TARGET_PATH" && rm -f "${TARGET_PATH}.gz"
                log "WAL file restored from S3 (compressed)"
                exit 0
            fi
        fi
        ;;
    rclone)
        if [[ -n "$RCLONE_REMOTE" ]]; then
            log "Downloading via rclone: $RCLONE_REMOTE"

            if rclone copy "$RCLONE_REMOTE/$WAL_FILE" "$(dirname "$TARGET_PATH")" 2>/dev/null; then
                mv "$(dirname "$TARGET_PATH")/$WAL_FILE" "$TARGET_PATH"
                log "WAL file restored via rclone"
                exit 0
            fi

            # Try compressed version
            if rclone copy "$RCLONE_REMOTE/$WAL_FILE.gz" "$(dirname "$TARGET_PATH")" 2>/dev/null; then
                gunzip -c "$(dirname "$TARGET_PATH")/$WAL_FILE.gz" > "$TARGET_PATH"
                rm -f "$(dirname "$TARGET_PATH")/$WAL_FILE.gz"
                log "WAL file restored via rclone (compressed)"
                exit 0
            fi
        fi
        ;;
esac

# WAL file not found anywhere
error "WAL file not found: $WAL_FILE"
exit 1
