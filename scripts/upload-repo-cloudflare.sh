#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Upload APT and YUM repositories to Cloudflare R2.
#
# This script uploads the generated package repositories to Cloudflare R2 buckets.
# R2 is used instead of Pages because:
# - It supports any URL structure (no automatic rewrites)
# - Better suited for binary file hosting
# - Can be fronted by Cloudflare CDN for caching
#
# Usage:
#   ./scripts/upload-repo-cloudflare.sh [OPTIONS]
#
# Options:
#   --apt-repo DIR            APT repository directory (default: dist/apt-repo)
#   --yum-repo DIR            YUM repository directory (default: dist/yum-repo)
#   --apt-only                Only upload APT repository
#   --yum-only                Only upload YUM repository
#   --dry-run                 Show what would be uploaded without uploading
#   -h, --help                Show this help message
#
# Environment Variables (required for actual upload):
#   CLOUDFLARE_ACCOUNT_ID     Cloudflare account ID
#   CLOUDFLARE_R2_ACCESS_KEY  R2 access key ID
#   CLOUDFLARE_R2_SECRET_KEY  R2 secret access key
#
# R2 Bucket Configuration:
#   APT repository: apt-agent-harbor (maps to apt.agent-harbor.com)
#   YUM repository: yum-agent-harbor (maps to yum.agent-harbor.com)
#
# Prerequisites:
#   - rclone (available in Nix devshell)
#   - Cloudflare R2 buckets must be created and configured
#   - Custom domains must be configured in Cloudflare dashboard
#
# Example:
#   # Upload both repositories
#   ./scripts/upload-repo-cloudflare.sh
#
#   # Upload only APT repository
#   ./scripts/upload-repo-cloudflare.sh --apt-only
#
#   # Dry run to see what would be uploaded
#   ./scripts/upload-repo-cloudflare.sh --dry-run
#
# Cloudflare R2 Setup:
#   1. Create R2 buckets: apt-agent-harbor, yum-agent-harbor
#   2. Enable public access for each bucket
#   3. Configure custom domains:
#      - apt.agent-harbor.com -> apt-agent-harbor bucket
#      - yum.agent-harbor.com -> yum-agent-harbor bucket
#   4. Create R2 API token with read/write access to both buckets
#   5. Store credentials in GitHub Secrets for CI
#
# References:
#   - https://developers.cloudflare.com/r2/
#   - https://rclone.org/s3/#cloudflare-r2

set -euo pipefail

# Default values
APT_REPO_DIR="dist/apt-repo"
YUM_REPO_DIR="dist/yum-repo"
APT_ONLY=false
YUM_ONLY=false
DRY_RUN=false

# R2 bucket names (must match Cloudflare configuration)
APT_BUCKET="apt-agent-harbor"
YUM_BUCKET="yum-agent-harbor"

# Color output helpers (disabled in CI or when not a tty)
if [[ -t 1 ]] && [[ "${CI:-}" != "true" ]]; then
    RED='\033[0;31m'
    GREEN='\033[0;32m'
    YELLOW='\033[1;33m'
    BLUE='\033[0;34m'
    NC='\033[0m' # No Color
else
    RED=''
    GREEN=''
    YELLOW=''
    BLUE=''
    NC=''
fi

log_info() { echo -e "${GREEN}[INFO]${NC} $*"; }
log_warn() { echo -e "${YELLOW}[WARN]${NC} $*"; }
log_error() { echo -e "${RED}[ERROR]${NC} $*" >&2; }
log_cmd() { echo -e "${BLUE}[CMD]${NC} $*"; }

usage() {
    cat <<EOF
Usage: $0 [OPTIONS]

Upload APT and YUM repositories to Cloudflare R2.

Options:
  --apt-repo DIR            APT repository directory (default: dist/apt-repo)
  --yum-repo DIR            YUM repository directory (default: dist/yum-repo)
  --apt-only                Only upload APT repository
  --yum-only                Only upload YUM repository
  --dry-run                 Show what would be uploaded without uploading
  -h, --help                Show this help message

Environment Variables:
  CLOUDFLARE_ACCOUNT_ID     Cloudflare account ID
  CLOUDFLARE_R2_ACCESS_KEY  R2 access key ID
  CLOUDFLARE_R2_SECRET_KEY  R2 secret access key

Example:
  $0 --dry-run
  $0 --apt-only
EOF
}

# Parse command line arguments
while [[ $# -gt 0 ]]; do
    case $1 in
        --apt-repo)
            APT_REPO_DIR="$2"
            shift 2
            ;;
        --yum-repo)
            YUM_REPO_DIR="$2"
            shift 2
            ;;
        --apt-only)
            APT_ONLY=true
            shift
            ;;
        --yum-only)
            YUM_ONLY=true
            shift
            ;;
        --dry-run)
            DRY_RUN=true
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            log_error "Unknown option: $1"
            usage
            exit 1
            ;;
    esac
done

# Validate mutually exclusive options
if [[ "${APT_ONLY}" == "true" ]] && [[ "${YUM_ONLY}" == "true" ]]; then
    log_error "--apt-only and --yum-only are mutually exclusive"
    exit 1
fi

# Check for rclone
if ! command -v rclone >/dev/null 2>&1; then
    log_error "rclone not found. Please install it or enter the Nix dev shell."
    exit 1
fi

# Validate environment variables (unless dry run)
if [[ "${DRY_RUN}" == "false" ]]; then
    MISSING_VARS=""
    [[ -z "${CLOUDFLARE_ACCOUNT_ID:-}" ]] && MISSING_VARS="${MISSING_VARS} CLOUDFLARE_ACCOUNT_ID"
    [[ -z "${CLOUDFLARE_R2_ACCESS_KEY:-}" ]] && MISSING_VARS="${MISSING_VARS} CLOUDFLARE_R2_ACCESS_KEY"
    [[ -z "${CLOUDFLARE_R2_SECRET_KEY:-}" ]] && MISSING_VARS="${MISSING_VARS} CLOUDFLARE_R2_SECRET_KEY"

    if [[ -n "${MISSING_VARS}" ]]; then
        log_error "Missing required environment variables:${MISSING_VARS}"
        echo ""
        echo "To configure Cloudflare R2 credentials:"
        echo "  1. Go to Cloudflare Dashboard > R2 > Manage R2 API Tokens"
        echo "  2. Create a token with read/write access to your buckets"
        echo "  3. Export the credentials:"
        echo "     export CLOUDFLARE_ACCOUNT_ID=<your-account-id>"
        echo "     export CLOUDFLARE_R2_ACCESS_KEY=<access-key-id>"
        echo "     export CLOUDFLARE_R2_SECRET_KEY=<secret-access-key>"
        exit 1
    fi
fi

# Create rclone configuration for Cloudflare R2
# R2 uses S3-compatible API with a specific endpoint format
create_rclone_config() {
    local config_file
    config_file=$(mktemp)

    cat > "${config_file}" <<EOF
[r2]
type = s3
provider = Cloudflare
access_key_id = ${CLOUDFLARE_R2_ACCESS_KEY:-dummy}
secret_access_key = ${CLOUDFLARE_R2_SECRET_KEY:-dummy}
endpoint = https://${CLOUDFLARE_ACCOUNT_ID:-dummy}.r2.cloudflarestorage.com
acl = public-read
EOF

    echo "${config_file}"
}

# Upload a repository to R2
# Arguments:
#   $1 - Local directory path
#   $2 - R2 bucket name
#   $3 - Repository type (apt/yum) for logging
upload_repo() {
    local local_dir="$1"
    local bucket="$2"
    local repo_type="$3"

    if [[ ! -d "${local_dir}" ]]; then
        log_warn "Repository directory does not exist: ${local_dir}"
        log_warn "Skipping ${repo_type} repository upload"
        return 0
    fi

    log_info "Uploading ${repo_type} repository from ${local_dir} to r2:${bucket}"

    # rclone sync options:
    #   --progress: Show transfer progress
    #   --transfers: Number of parallel transfers
    #   --checkers: Number of parallel checksumers
    #   --s3-upload-cutoff: Use multipart upload for files larger than this
    #   --delete-after: Delete destination files not in source (after transfer)
    #
    # Using 'sync' instead of 'copy' ensures the remote matches the local exactly.
    # This is important for repository metadata consistency.

    local rclone_args=(
        "--config=${RCLONE_CONFIG}"
        "--progress"
        "--transfers=8"
        "--checkers=16"
        "--s3-upload-cutoff=100M"
    )

    if [[ "${DRY_RUN}" == "true" ]]; then
        rclone_args+=("--dry-run")
        log_info "[DRY RUN] Would upload:"
    fi

    log_cmd "rclone sync ${local_dir}/ r2:${bucket}/ ${rclone_args[*]}"

    rclone sync \
        "${local_dir}/" \
        "r2:${bucket}/" \
        "${rclone_args[@]}"

    if [[ "${DRY_RUN}" == "false" ]]; then
        log_info "${repo_type} repository uploaded successfully to https://${bucket//-/.}.com"
    fi
}

# Cleanup function for temporary files
cleanup() {
    if [[ -n "${RCLONE_CONFIG:-}" ]] && [[ -f "${RCLONE_CONFIG}" ]]; then
        rm -f "${RCLONE_CONFIG}"
    fi
}
trap cleanup EXIT

# Main execution
echo ""
log_info "=== Cloudflare R2 Repository Upload ==="
echo ""

if [[ "${DRY_RUN}" == "true" ]]; then
    log_warn "DRY RUN MODE - No files will be uploaded"
    echo ""
fi

# Create rclone configuration
RCLONE_CONFIG=$(create_rclone_config)
export RCLONE_CONFIG

# Upload APT repository
if [[ "${YUM_ONLY}" == "false" ]]; then
    upload_repo "${APT_REPO_DIR}" "${APT_BUCKET}" "APT"
fi

# Upload YUM repository
if [[ "${APT_ONLY}" == "false" ]]; then
    upload_repo "${YUM_REPO_DIR}" "${YUM_BUCKET}" "YUM"
fi

echo ""
log_info "=== Upload Complete ==="
echo ""

if [[ "${DRY_RUN}" == "false" ]]; then
    echo "Repository URLs:"
    if [[ "${YUM_ONLY}" == "false" ]]; then
        echo "  APT: https://apt.agent-harbor.com"
        echo "       deb [signed-by=/etc/apt/keyrings/agent-harbor.gpg] https://apt.agent-harbor.com stable main"
    fi
    if [[ "${APT_ONLY}" == "false" ]]; then
        echo "  YUM: https://yum.agent-harbor.com"
        echo "       Config: https://yum.agent-harbor.com/agent-harbor.repo"
    fi
    echo ""
    echo "Note: DNS propagation may take a few minutes for new domains."
else
    log_info "Dry run complete. Use without --dry-run to perform actual upload."
fi
