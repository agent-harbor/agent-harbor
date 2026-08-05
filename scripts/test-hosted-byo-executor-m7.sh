#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Credential-free M7-BYO1 verification. This is intentionally local-only: it
# exercises shared identity, tenant-scoped enrollment/placement, durable command
# recovery/failover, and the absence of managed-capacity fallback without ever
# consulting a cloud API.

set -euo pipefail

repo_root=$(git rev-parse --show-toplevel)
cd "$repo_root"

# Do not let an operator shell accidentally turn this regression gate into a
# credentialed integration run. Values are never printed.
while IFS='=' read -r name _value; do
  case "$name" in
  AWS_* | AMAZON_* | CLOUDFLARE_* | DIGITALOCEAN_* | GCP_* | GOOGLE_* | TF_VAR_* | TOFU_*)
    unset "$name"
    ;;
  esac
done < <(env)
unset DATABASE_URL PGHOST PGPORT PGUSER PGPASSWORD PGDATABASE
export AWS_EC2_METADATA_DISABLED=true

scripts/run-test-suite.sh bash -c '
  set -euo pipefail
  cargo nextest run -p ah-rest-server --lib \
    -E '\''test(/hosted_replicas_share_token_and_svid_trust_identity|issued_serials_are_unique_across_replicas_sharing_one_ca|from_pem_materials_round_trips_ca_identity|from_pem_materials_rejects_mismatched_certificate_and_key|mint_uses_authenticated_tenant_and_returns_gateway_contract|test_exempt_paths|hosted_byo_requires_separate_https_gateway_origin|hosted_byo_refuses_missing_shared_ca_identity|durable_router_reuses_stable_execute_command_across_replica_reentry/)'\''
  cargo nextest run -p ah-local-db --lib \
    -E '\''test(/assignment_roundtrips_and_status_is_durable|tenant_placement_requires_live_gateway_and_active_svid/)'\''
  cargo nextest run -p ah-local-db --test org_team_executors_ot5 \
    -E '\''test(test_executor_selection_filters_by_org_and_team)'\''
  cargo nextest run -p ah-rest-server --test tenant_isolation \
    -E '\''test(test_executor_inventory_includes_org_scoped_live_byo_gateway)'\''
  cargo nextest run -p ah-cli --lib \
    -E '\''test(/bootstrap_token_is_staged_outside_registry_with_private_permissions|redeemed_bootstrap_atomically_persists_inside_service_state_directory/)'\''
  cargo nextest run -p ah-cli --test durable_execution_m5 \
    -E '\''test(/hosted_connection_never_executes_cross_tenant_command|gateway_failover_reconnect_reassign_redeliver|gateway_reconnect_storm|non_idempotent_exec_redelivery_returns_stored_result/)'\''
'

scripts/with-ephemeral-postgres.sh -- \
  scripts/run-test-suite.sh cargo nextest run \
  -p ah-local-db \
  --test test_postgres \
  -E 'test(hosted_enrollment_stores_roundtrip_on_real_postgres)'

scripts/with-ephemeral-postgres.sh -- \
  scripts/run-test-suite.sh cargo nextest run \
  -p ah-rest-server \
  --test hosted_boot_pg \
  -E 'test(rest_server_agent_execution_routes_stay_reachable)'

echo "M7-BYO1 credential-free verification passed"
