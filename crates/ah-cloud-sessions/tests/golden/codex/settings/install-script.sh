#!/usr/bin/env bash
# Rendered by `ah cloud env render` from .agents/cloud-environments.toml; edit the declaration, not this file.
# Environment reprobuild: bundle reprobuild (family devshell-reprobuild).
# Codex has no per-session hook: on-start runs after the restore.
set -euo pipefail

# ah: access (CPAF github-release), family devshell-reprobuild
ah_gh_api=https://api.github.com
ah_repo=metacraft-labs/devshell-bundles
ah_tag=latest-devshell-reprobuild
ah_curl() {
  if [ -n "${REPRO_BUNDLE_TOKEN:-}" ]; then
    printf 'header = "Authorization: Bearer %s"\n' "$REPRO_BUNDLE_TOKEN" \
      | curl --proto '=https' --proto-redir '=https' -fsSL --config - "$@"
  else
    curl --proto '=https' --proto-redir '=https' -fsSL "$@"
  fi
}

# ah: credential. Tracing stays off while the credential is in a variable.
set +x
: "${ARTIFACT_READER:?the artifact-reader credential ARTIFACT_READER is not set}"
ah_b64url() { openssl base64 -A | tr '+/' '-_' | tr -d '='; }
ah_now=$(date +%s)
ah_jwt_h=$(printf '{"alg":"RS256","typ":"JWT"}' | ah_b64url)
ah_jwt_p=$(printf '{"iat":%s,"exp":%s,"iss":"1234567"}' "$((ah_now - 60))" "$((ah_now + 540))" | ah_b64url)
ah_jwt_s=$(printf '%s.%s' "$ah_jwt_h" "$ah_jwt_p" | openssl dgst -sha256 -binary -sign <(printf '%s\n' "$ARTIFACT_READER") | ah_b64url)
REPRO_BUNDLE_TOKEN="$ah_jwt_h.$ah_jwt_p.$ah_jwt_s"
REPRO_BUNDLE_TOKEN=$(ah_curl -X POST -H 'Accept: application/vnd.github+json' -d '{"repositories":["devshell-bundles"],"permissions":{"contents":"read"}}' "$ah_gh_api/app/installations/76543210/access_tokens" | sed -n 's/.*"token": *"\([^"]*\)".*/\1/p')
unset ARTIFACT_READER ah_jwt_h ah_jwt_p ah_jwt_s ah_now
[ -n "$REPRO_BUNDLE_TOKEN" ] || { echo 'ah: could not mint an artifact-reader token' >&2; exit 1; }
export REPRO_BUNDLE_TOKEN

# ah: restore reprobuild from the family's latest pointer (CENV-D3).
ah_restore=$(mktemp)
ah_asset=$(ah_curl -H 'Accept: application/vnd.github+json' "$ah_gh_api/repos/$ah_repo/releases/tags/$ah_tag" \
  | tr -d '\n' | sed -n 's/.*"url": *"\([^"]*\/releases\/assets\/[0-9]*\)"[^{}]*"name": *"restore\.sh".*/\1/p')
[ -n "$ah_asset" ] || { echo "ah: no restore.sh in release $ah_tag of $ah_repo" >&2; exit 1; }
ah_curl -H 'Accept: application/octet-stream' -o "$ah_restore" "$ah_asset"
if ! REPRO_BUNDLE_STRICT=1 bash "$ah_restore" --activate "github-release:$ah_repo@$ah_tag"; then
  unset REPRO_BUNDLE_TOKEN; rm -f "$ah_restore"
  echo 'ah: bundle reprobuild was not restored; see /var/log/repro-bundle.log' >&2
  exit 1
fi
unset REPRO_BUNDLE_TOKEN; rm -f "$ah_restore"

# ah: on-start, per session, after the restore.
repro hooks ensure --vcs
