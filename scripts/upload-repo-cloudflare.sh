#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Upload APT, YUM, Alpine APK, and Arch Linux repositories to Cloudflare R2.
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
#   --apk-repo DIR            Alpine APK repository directory (default: dist/apk-repo)
#   --arch-repo DIR           Arch Linux repository directory (default: dist/arch-repo)
#   --apt-only                Only upload APT repository
#   --yum-only                Only upload YUM repository
#   --apk-only                Only upload Alpine APK repository
#   --arch-only               Only upload Arch Linux repository
#   --dry-run                 Show what would be uploaded without uploading
#   -h, --help                Show this help message
#
# Environment Variables (required for actual upload):
#   CLOUDFLARE_ACCOUNT_ID     Cloudflare account ID
#   R2_ACCESS_KEY_ID  R2 access key ID
#   R2_SECRET_ACCESS_KEY  R2 secret access key
#
# Optional environment variables (recommended for cache consistency):
#   CLOUDFLARE_API_TOKEN      API token with zone cache purge permissions
#   CLOUDFLARE_ZONE_ID        Zone ID for agent-harbor.com (auto-discovered if omitted)
#   CLOUDFLARE_ZONE_NAME      Zone name for lookup (default: agent-harbor.com)
#
# R2 Bucket Configuration:
#   APT repository:     apt-agent-harbor  (maps to apt.agent-harbor.com)
#   YUM repository:     yum-agent-harbor  (maps to yum.agent-harbor.com)
#   Alpine repository:  apk-agent-harbor  (maps to apk.agent-harbor.com)
#   Arch repository:    arch-agent-harbor (maps to arch.agent-harbor.com)
#
# Prerequisites:
#   - rclone (available in Nix devshell)
#   - Cloudflare R2 buckets must be created and configured
#   - Custom domains must be configured in Cloudflare dashboard
#
# Example:
#   # Upload all repositories
#   ./scripts/upload-repo-cloudflare.sh
#
#   # Upload only APT repository
#   ./scripts/upload-repo-cloudflare.sh --apt-only
#
#   # Upload only Alpine APK repository
#   ./scripts/upload-repo-cloudflare.sh --apk-only
#
#   # Dry run to see what would be uploaded
#   ./scripts/upload-repo-cloudflare.sh --dry-run
#
# Cloudflare R2 Setup:
#   1. Create R2 buckets: apt-agent-harbor, yum-agent-harbor, apk-agent-harbor, arch-agent-harbor
#   2. Enable public access for each bucket
#   3. Configure custom domains:
#      - apt.agent-harbor.com  -> apt-agent-harbor bucket
#      - yum.agent-harbor.com  -> yum-agent-harbor bucket
#      - apk.agent-harbor.com  -> apk-agent-harbor bucket
#      - arch.agent-harbor.com -> arch-agent-harbor bucket
#   4. Create R2 API token with read/write access to all buckets
#   5. Store credentials in GitHub Secrets for CI
#
# References:
#   - https://developers.cloudflare.com/r2/
#   - https://rclone.org/s3/#cloudflare-r2

set -euo pipefail

# Default values
APT_REPO_DIR="dist/apt-repo"
YUM_REPO_DIR="dist/yum-repo"
APK_REPO_DIR="dist/apk-repo"
ARCH_REPO_DIR="dist/arch-repo"
APT_ONLY=false
YUM_ONLY=false
APK_ONLY=false
ARCH_ONLY=false
DRY_RUN=false

# R2 bucket names (must match Cloudflare configuration)
APT_BUCKET="apt-agent-harbor"
YUM_BUCKET="yum-agent-harbor"
APK_BUCKET="apk-agent-harbor"
ARCH_BUCKET="arch-agent-harbor"

# Public hostnames for each repository
APT_DOMAIN="apt.agent-harbor.com"
YUM_DOMAIN="yum.agent-harbor.com"
APK_DOMAIN="apk.agent-harbor.com"
ARCH_DOMAIN="arch.agent-harbor.com"

# Cloudflare zone used for metadata cache purges
CLOUDFLARE_ZONE_NAME="${CLOUDFLARE_ZONE_NAME:-agent-harbor.com}"

# Populated dynamically as repositories are uploaded.
PURGE_URLS=()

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

Upload APT, YUM, Alpine APK, and Arch Linux repositories to Cloudflare R2.

Options:
  --apt-repo DIR            APT repository directory (default: dist/apt-repo)
  --yum-repo DIR            YUM repository directory (default: dist/yum-repo)
  --apk-repo DIR            Alpine APK repository directory (default: dist/apk-repo)
  --arch-repo DIR           Arch Linux repository directory (default: dist/arch-repo)
  --apt-only                Only upload APT repository
  --yum-only                Only upload YUM repository
  --apk-only                Only upload Alpine APK repository
  --arch-only               Only upload Arch Linux repository
  --dry-run                 Show what would be uploaded without uploading
  -h, --help                Show this help message

Environment Variables:
  CLOUDFLARE_ACCOUNT_ID     Cloudflare account ID
  R2_ACCESS_KEY_ID  R2 access key ID
  R2_SECRET_ACCESS_KEY  R2 secret access key
  CLOUDFLARE_API_TOKEN      Optional: purge metadata cache after upload
  CLOUDFLARE_ZONE_ID        Optional: explicit zone ID (auto-discovered otherwise)
  CLOUDFLARE_ZONE_NAME      Optional: zone name for lookup (default: agent-harbor.com)

Example:
  $0 --dry-run
  $0 --apt-only
  $0 --apk-only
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
  --apk-repo)
    APK_REPO_DIR="$2"
    shift 2
    ;;
  --arch-repo)
    ARCH_REPO_DIR="$2"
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
  --apk-only)
    APK_ONLY=true
    shift
    ;;
  --arch-only)
    ARCH_ONLY=true
    shift
    ;;
  --dry-run)
    DRY_RUN=true
    shift
    ;;
  -h | --help)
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

# Validate mutually exclusive options (only one --*-only flag allowed)
ONLY_COUNT=0
[[ "${APT_ONLY}" == "true" ]] && ONLY_COUNT=$((ONLY_COUNT + 1))
[[ "${YUM_ONLY}" == "true" ]] && ONLY_COUNT=$((ONLY_COUNT + 1))
[[ "${APK_ONLY}" == "true" ]] && ONLY_COUNT=$((ONLY_COUNT + 1))
[[ "${ARCH_ONLY}" == "true" ]] && ONLY_COUNT=$((ONLY_COUNT + 1))

if [[ "${ONLY_COUNT}" -gt 1 ]]; then
  log_error "--apt-only, --yum-only, --apk-only, and --arch-only are mutually exclusive"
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
  [[ -z "${R2_ACCESS_KEY_ID:-}" ]] && MISSING_VARS="${MISSING_VARS} R2_ACCESS_KEY_ID"
  [[ -z "${R2_SECRET_ACCESS_KEY:-}" ]] && MISSING_VARS="${MISSING_VARS} R2_SECRET_ACCESS_KEY"

  if [[ -n "${MISSING_VARS}" ]]; then
    log_error "Missing required environment variables:${MISSING_VARS}"
    echo ""
    echo "To configure Cloudflare R2 credentials:"
    echo "  1. Go to Cloudflare Dashboard > R2 > Manage R2 API Tokens"
    echo "  2. Create a token with read/write access to your buckets"
    echo "  3. Export the credentials:"
    echo "     export CLOUDFLARE_ACCOUNT_ID=<your-account-id>"
    echo "     export R2_ACCESS_KEY_ID=<access-key-id>"
    echo "     export R2_SECRET_ACCESS_KEY=<secret-access-key>"
    exit 1
  fi
fi

# Create rclone configuration for Cloudflare R2
# R2 uses S3-compatible API with a specific endpoint format
create_rclone_config() {
  local config_file
  config_file=$(mktemp)

  cat >"${config_file}" <<EOF
[r2]
type = s3
provider = Cloudflare
access_key_id = ${R2_ACCESS_KEY_ID:-dummy}
secret_access_key = ${R2_SECRET_ACCESS_KEY:-dummy}
endpoint = https://${CLOUDFLARE_ACCOUNT_ID:-dummy}.r2.cloudflarestorage.com
acl = public-read
EOF

  echo "${config_file}"
}

# Upload a repository to R2
# Arguments:
#   $1 - Local directory path
#   $2 - R2 bucket name
#   $3 - Repository type for logging
#   $4 - Public repository domain
upload_repo() {
  local local_dir="$1"
  local bucket="$2"
  local repo_type="$3"
  local domain="$4"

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
    log_info "${repo_type} repository uploaded successfully to https://${domain}"
  fi
}

# Re-upload metadata files with no-cache headers so clients don't observe stale
# index content while package payloads remain cacheable.
upload_metadata_no_cache() {
  local local_dir="$1"
  local bucket="$2"
  local repo_type="$3"
  shift 3
  local include_patterns=("$@")

  if [[ ! -d "${local_dir}" ]]; then
    return 0
  fi

  log_info "Applying no-cache headers to ${repo_type} metadata"

  local rclone_args=(
    "--config=${RCLONE_CONFIG}"
    "--progress"
    "--transfers=4"
    "--checkers=8"
    "--ignore-times"
    "--header-upload=Cache-Control: no-store, max-age=0, must-revalidate"
    "--header-upload=Pragma: no-cache"
    "--header-upload=Expires: 0"
  )

  local pattern
  for pattern in "${include_patterns[@]}"; do
    rclone_args+=("--include=${pattern}")
  done

  if [[ "${DRY_RUN}" == "true" ]]; then
    rclone_args+=("--dry-run")
    log_info "[DRY RUN] Would update metadata headers:"
  fi

  log_cmd "rclone copy ${local_dir}/ r2:${bucket}/ ${rclone_args[*]}"

  rclone copy \
    "${local_dir}/" \
    "r2:${bucket}/" \
    "${rclone_args[@]}"
}

add_purge_url() {
  local domain="$1"
  local rel_path="$2"

  # Normalize path to avoid accidental double slashes.
  rel_path="${rel_path#/}"
  PURGE_URLS+=("https://${domain}/${rel_path}")
}

register_metadata_urls_apt() {
  local local_dir="$1"
  local domain="$2"
  local metadata_dir="${local_dir}/dists"

  if [[ ! -d "${metadata_dir}" ]]; then
    return 0
  fi

  while IFS= read -r file; do
    add_purge_url "${domain}" "${file#"${local_dir}"/}"
  done < <(find "${metadata_dir}" -type f | sort)
}

register_metadata_urls_yum() {
  local local_dir="$1"
  local domain="$2"
  local metadata_dir="${local_dir}/repodata"

  if [[ ! -d "${metadata_dir}" ]]; then
    return 0
  fi

  while IFS= read -r file; do
    add_purge_url "${domain}" "${file#"${local_dir}"/}"
  done < <(find "${metadata_dir}" -type f | sort)
}

register_metadata_urls_apk() {
  local local_dir="$1"
  local domain="$2"

  if [[ ! -d "${local_dir}" ]]; then
    return 0
  fi

  while IFS= read -r file; do
    add_purge_url "${domain}" "${file#"${local_dir}"/}"
  done < <(find "${local_dir}" -type f -name "APKINDEX.tar.gz" | sort)
}

register_metadata_urls_arch() {
  local local_dir="$1"
  local domain="$2"

  if [[ ! -d "${local_dir}" ]]; then
    return 0
  fi

  while IFS= read -r file; do
    add_purge_url "${domain}" "${file#"${local_dir}"/}"
  done < <(find "${local_dir}" -type f \( \
    -name "*.db" -o -name "*.db.tar.gz" -o -name "*.db.tar.gz.sig" \
    -o -name "*.files" -o -name "*.files.tar.gz" -o -name "*.files.tar.gz.sig" \
    \) | sort)
}

resolve_cloudflare_zone_id() {
  local zone_id="${CLOUDFLARE_ZONE_ID:-}"
  if [[ -n "${zone_id}" ]]; then
    echo "${zone_id}"
    return 0
  fi

  if ! command -v jq >/dev/null 2>&1; then
    log_warn "jq not found; cannot auto-discover Cloudflare zone ID"
    echo ""
    return 0
  fi

  local response
  if ! response=$(curl -fsS \
    -H "Authorization: Bearer ${CLOUDFLARE_API_TOKEN}" \
    -H "Content-Type: application/json" \
    "https://api.cloudflare.com/client/v4/zones?name=${CLOUDFLARE_ZONE_NAME}&status=active&per_page=1"); then
    log_warn "Failed to query Cloudflare zone for ${CLOUDFLARE_ZONE_NAME}"
    echo ""
    return 0
  fi

  printf '%s' "${response}" | jq -r '.result[0].id // empty'
}

purge_cloudflare_metadata_cache() {
  if [[ "${DRY_RUN}" == "true" ]]; then
    return 0
  fi

  if [[ "${#PURGE_URLS[@]}" -eq 0 ]]; then
    log_warn "No metadata URLs collected for cache purge"
    return 0
  fi

  if [[ -z "${CLOUDFLARE_API_TOKEN:-}" ]]; then
    log_warn "CLOUDFLARE_API_TOKEN not set; skipping metadata cache purge"
    log_warn "This may allow stale APT/YUM index files to remain cached"
    return 0
  fi

  if ! command -v jq >/dev/null 2>&1; then
    log_warn "jq not found; skipping metadata cache purge"
    return 0
  fi

  local zone_id
  zone_id=$(resolve_cloudflare_zone_id)
  if [[ -z "${zone_id}" ]]; then
    log_warn "Cloudflare zone ID unavailable; skipping metadata cache purge"
    return 0
  fi

  mapfile -t unique_urls < <(printf '%s\n' "${PURGE_URLS[@]}" | sort -u)
  log_info "Purging Cloudflare cache for ${#unique_urls[@]} metadata URLs"

  local payload
  payload=$(printf '%s\n' "${unique_urls[@]}" | jq -R . | jq -s '{files: .}')

  local response
  if ! response=$(curl -fsS -X POST \
    -H "Authorization: Bearer ${CLOUDFLARE_API_TOKEN}" \
    -H "Content-Type: application/json" \
    --data "${payload}" \
    "https://api.cloudflare.com/client/v4/zones/${zone_id}/purge_cache"); then
    log_error "Failed to purge Cloudflare metadata cache"
    return 1
  fi

  if [[ "$(printf '%s' "${response}" | jq -r '.success // false')" != "true" ]]; then
    log_error "Cloudflare metadata purge API returned an error"
    log_error "Response: ${response}"
    return 1
  fi

  log_info "Cloudflare metadata cache purge completed"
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

# Determine which repositories to upload based on flags
UPLOAD_APT=true
UPLOAD_YUM=true
UPLOAD_APK=true
UPLOAD_ARCH=true

# If any --*-only flag is set, disable all and enable only that one
if [[ "${APT_ONLY}" == "true" ]]; then
  UPLOAD_APT=true
  UPLOAD_YUM=false
  UPLOAD_APK=false
  UPLOAD_ARCH=false
elif [[ "${YUM_ONLY}" == "true" ]]; then
  UPLOAD_APT=false
  UPLOAD_YUM=true
  UPLOAD_APK=false
  UPLOAD_ARCH=false
elif [[ "${APK_ONLY}" == "true" ]]; then
  UPLOAD_APT=false
  UPLOAD_YUM=false
  UPLOAD_APK=true
  UPLOAD_ARCH=false
elif [[ "${ARCH_ONLY}" == "true" ]]; then
  UPLOAD_APT=false
  UPLOAD_YUM=false
  UPLOAD_APK=false
  UPLOAD_ARCH=true
fi

# Upload APT repository
if [[ "${UPLOAD_APT}" == "true" ]]; then
  upload_repo "${APT_REPO_DIR}" "${APT_BUCKET}" "APT" "${APT_DOMAIN}"
  upload_metadata_no_cache "${APT_REPO_DIR}" "${APT_BUCKET}" "APT" "dists/**"
  register_metadata_urls_apt "${APT_REPO_DIR}" "${APT_DOMAIN}"
fi

# Upload YUM repository
if [[ "${UPLOAD_YUM}" == "true" ]]; then
  upload_repo "${YUM_REPO_DIR}" "${YUM_BUCKET}" "YUM" "${YUM_DOMAIN}"
  upload_metadata_no_cache "${YUM_REPO_DIR}" "${YUM_BUCKET}" "YUM" "repodata/**"
  register_metadata_urls_yum "${YUM_REPO_DIR}" "${YUM_DOMAIN}"
fi

# Upload Alpine APK repository
if [[ "${UPLOAD_APK}" == "true" ]]; then
  upload_repo "${APK_REPO_DIR}" "${APK_BUCKET}" "Alpine APK" "${APK_DOMAIN}"
  upload_metadata_no_cache "${APK_REPO_DIR}" "${APK_BUCKET}" "Alpine APK" "**/APKINDEX.tar.gz"
  register_metadata_urls_apk "${APK_REPO_DIR}" "${APK_DOMAIN}"
fi

# Upload Arch Linux repository
if [[ "${UPLOAD_ARCH}" == "true" ]]; then
  upload_repo "${ARCH_REPO_DIR}" "${ARCH_BUCKET}" "Arch Linux" "${ARCH_DOMAIN}"
  upload_metadata_no_cache "${ARCH_REPO_DIR}" "${ARCH_BUCKET}" "Arch Linux" "**/*.db" "**/*.db.tar.gz" "**/*.db.tar.gz.sig" "**/*.files" "**/*.files.tar.gz" "**/*.files.tar.gz.sig"
  register_metadata_urls_arch "${ARCH_REPO_DIR}" "${ARCH_DOMAIN}"
fi

purge_cloudflare_metadata_cache

echo ""
log_info "=== Upload Complete ==="
echo ""

if [[ "${DRY_RUN}" == "false" ]]; then
  echo "Repository URLs:"
  if [[ "${UPLOAD_APT}" == "true" ]]; then
    echo "  APT:    https://apt.agent-harbor.com"
    echo "          deb [signed-by=/usr/share/keyrings/agent-harbor-archive-keyring.pgp] https://apt.agent-harbor.com stable main"
  fi
  if [[ "${UPLOAD_YUM}" == "true" ]]; then
    echo "  YUM:    https://yum.agent-harbor.com"
    echo "          Config: https://yum.agent-harbor.com/agent-harbor.repo"
  fi
  if [[ "${UPLOAD_APK}" == "true" ]]; then
    echo "  Alpine: https://apk.agent-harbor.com"
    echo "          Add to /etc/apk/repositories: https://apk.agent-harbor.com/v3.19/main"
  fi
  if [[ "${UPLOAD_ARCH}" == "true" ]]; then
    echo "  Arch:   https://arch.agent-harbor.com"
    echo "          Add to /etc/pacman.conf: Server = https://arch.agent-harbor.com/\$arch"
  fi
  echo ""
  echo "Note: DNS propagation may take a few minutes for new domains."
else
  log_info "Dry run complete. Use without --dry-run to perform actual upload."
fi
