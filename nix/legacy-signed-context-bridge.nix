# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# AHPR-M01 exact-legacy rollout bridge.
#
# This module intentionally does not compile the historical source with the
# current workspace.  The serving executable comes from the exact historical
# product flake.  Its internally locked platform input is evaluated and
# cross-checked against the independently locked exact platform source in the
# outer flake.  The only current executable in the closure is ah-migrate, and
# the wrapper below exposes only credential preflight and the policy-only
# legacy-signed-context phase.

{
  pkgs,
  legacyProductSource,
  legacyPlatformSource,
  currentMigrator,
}:

let
  productRef = "61d73a7ae69438890930731ffc0bfa55bd196d15";
  platformRef = "3536c2efdbb97a6530ec2e6a2b127303c17a6bd3";
  productNarHash = "sha256-eCKWXa6UO4aFK54qfhz3ciVwx3gLxKCkpGxErdbufLU=";
  platformNarHash = "sha256-cMs5n0svhlkUqsGtDAm3tE7HjgKtTetQ7bjVQ7UQK6s=";

  # These reviewed source seals make the relevant connect-existing semantics
  # greppable in the rollout contract as well as covered by the whole-source
  # NAR hashes above.
  accessPointSourceSha256 = "556f1f327f4d2c82dcabc30777e26464c6f1eb29b3730163bec6258e89325440";
  serverSourceSha256 = "a7bb5114fd53082d29b25cd3cd65da4181fd89e215b1053e06cb731448b6dd60";
  connectionSourceSha256 = "daeeb92d3c2f9d26298336b088f4c28485c6645399787fa2d7ee8dfe4609a85e";
  historicalFlakeSha256 = "c5812f16dea7377e114d2790643b8947e6d05f22b10a7af741683a6b6cfeeeae";
  historicalLockSha256 = "69057fb0ece6a8918e818f84d1f22135b55497026af3d8f907fcdfe111582cc5";
  legacyProductFlake = builtins.getFlake (
    "github:agent-harbor/agent-harbor/${productRef}?narHash=${productNarHash}"
  );
in
assert legacyProductSource.rev == productRef;
assert legacyProductSource.narHash == productNarHash;
assert legacyPlatformSource.rev == platformRef;
assert legacyPlatformSource.narHash == platformNarHash;
assert legacyProductFlake.rev == productRef;
assert legacyProductFlake.narHash == productNarHash;
assert legacyProductFlake.inputs.platform.rev == platformRef;
assert legacyProductFlake.inputs.platform.narHash == platformNarHash;
let
  lib = pkgs.lib;
  legacyAh = legacyProductFlake.packages.${pkgs.stdenv.hostPlatform.system}.ah;

  servingGuard = ''
    case "''${AH_GATEWAY_DATABASE_URL-}" in
      postgres://*|postgresql://*) ;;
      *)
        echo "AH_GATEWAY_DATABASE_URL must name PostgreSQL for the exact-legacy bridge" >&2
        exit 64
        ;;
    esac

    case "''${AH_NODE_ID-}" in
      ""|*[!A-Za-z0-9._:-]*)
        echo "AH_NODE_ID must be a nonempty stable deployment identifier using [A-Za-z0-9._:-]" >&2
        exit 64
        ;;
    esac
    if (( ''${#AH_NODE_ID} > 128 )); then
      echo "AH_NODE_ID exceeds the exact-legacy serving limit" >&2
      exit 64
    fi

    # The bridge serving processes get one restricted serving identity.
    # Refuse variables associated with owner/current-schema paths even if a
    # caller accidentally places them in the service environment.
    for forbidden_name in \
      AH_MIGRATION_DATABASE_URL \
      AH_DATABASE_URL \
      AH_ORG_CONTEXT_HMAC_KEY \
      AH_ROLLOUT_AUTHORIZATION_FILE \
      AH_ROLLOUT_EVIDENCE_FILE \
      AH_SERVING_DATABASE_URL \
      AH_WORKER_DATABASE_URL \
      AH_MAINTENANCE_DATABASE_URL \
      AH_REST_HOST \
      AH_REST_PORT \
      AH_FLEET_CONNECT_TOKEN \
      AH_FLEET_CONNECT_TOKEN_FILE \
      DATABASE_URL \
      MIGRATION_DATABASE_URL \
      OWNER_DATABASE_URL \
      PGDATABASE \
      PGHOST \
      PGHOSTADDR \
      PGPASSFILE \
      PGPASSWORD \
      PGPORT \
      PGSERVICE \
      PGSERVICEFILE \
      PGUSER
    do
      if [[ -v "$forbidden_name" ]]; then
        echo "exact-legacy serving refuses forbidden variable $forbidden_name" >&2
        exit 64
      fi
    done

    # Database selection must come from the protected EnvironmentFile.  In
    # particular, --db-path would select the migration-capable SQLite path
    # and --db-url would expose a credential in the process argument list.
    fleet_listen_count=0
    server_identity_count=0
    server_identity_mode=
    server_cert_count=0
    server_key_count=0
    server_ca_count=0
    server_spiffe_socket_count=0
    server_spiffe_id_count=0
    record_server_identity() {
      local identity_mode="$1"
      server_identity_count=$((server_identity_count + 1))
      case "$identity_mode" in
        files|spiffe) ;;
        dev)
          echo "exact-legacy serving refuses development fleet identity" >&2
          exit 64
          ;;
        *)
          echo "--server-identity must be files or spiffe" >&2
          exit 64
          ;;
      esac
      server_identity_mode="$identity_mode"
    }
    require_nonempty_argument() {
      local argument_name="$1"
      local argument_value="$2"
      if [[ -z "$argument_value" || "$argument_value" == --* ]]; then
        echo "$argument_name requires a nonempty value" >&2
        exit 64
      fi
    }
    arguments=("$@")
    argument_index=0
    while (( argument_index < ''${#arguments[@]} )); do
      argument="''${arguments[$argument_index]}"
      case "$argument" in
        --fleet-listen)
          argument_index=$((argument_index + 1))
          if (( argument_index >= ''${#arguments[@]} )); then
            echo "--fleet-listen requires a nonempty socket address" >&2
            exit 64
          fi
          fleet_listen_value="''${arguments[$argument_index]}"
          if [[ -z "$fleet_listen_value" || "$fleet_listen_value" == --* ]]; then
            echo "--fleet-listen requires a nonempty socket address" >&2
            exit 64
          fi
          fleet_listen_count=$((fleet_listen_count + 1))
          ;;
        --fleet-listen=*)
          if [[ -z "''${argument#*=}" ]]; then
            echo "--fleet-listen requires a nonempty socket address" >&2
            exit 64
          fi
          fleet_listen_count=$((fleet_listen_count + 1))
          ;;
        --server-identity)
          argument_index=$((argument_index + 1))
          if (( argument_index >= ''${#arguments[@]} )); then
            echo "--server-identity requires files or spiffe" >&2
            exit 64
          fi
          record_server_identity "''${arguments[$argument_index]}"
          ;;
        --server-identity=*)
          record_server_identity "''${argument#*=}"
          ;;
        --server-cert|--server-key|--server-ca|--server-spiffe-socket|--server-spiffe-id)
          identity_argument="$argument"
          argument_index=$((argument_index + 1))
          if (( argument_index >= ''${#arguments[@]} )); then
            echo "$identity_argument requires a nonempty value" >&2
            exit 64
          fi
          require_nonempty_argument "$identity_argument" "''${arguments[$argument_index]}"
          case "$identity_argument" in
            --server-cert) server_cert_count=$((server_cert_count + 1)) ;;
            --server-key) server_key_count=$((server_key_count + 1)) ;;
            --server-ca) server_ca_count=$((server_ca_count + 1)) ;;
            --server-spiffe-socket) server_spiffe_socket_count=$((server_spiffe_socket_count + 1)) ;;
            --server-spiffe-id) server_spiffe_id_count=$((server_spiffe_id_count + 1)) ;;
          esac
          ;;
        --server-cert=*|--server-key=*|--server-ca=*|--server-spiffe-socket=*|--server-spiffe-id=*)
          require_nonempty_argument "''${argument%%=*}" "''${argument#*=}"
          case "''${argument%%=*}" in
            --server-cert) server_cert_count=$((server_cert_count + 1)) ;;
            --server-key) server_key_count=$((server_key_count + 1)) ;;
            --server-ca) server_ca_count=$((server_ca_count + 1)) ;;
            --server-spiffe-socket) server_spiffe_socket_count=$((server_spiffe_socket_count + 1)) ;;
            --server-spiffe-id) server_spiffe_id_count=$((server_spiffe_id_count + 1)) ;;
          esac
          ;;
        --|--db-path|--db-path=*|--db-url|--db-url=*|--no-access-point-loop|--dump-openapi|--no-rest|--no-rest=*|--rest-host|--rest-host=*|--rest-port|--rest-port=*|--remote-server|--remote-server=*|--fleet-connect-listen|--fleet-connect-listen=*|--fleet-connect-token|--fleet-connect-token=*|--fleet-connect-token-file|--fleet-connect-token-file=*|--server-ca-cert|--server-ca-cert=*|--server-ca-key|--server-ca-key=*)
          echo "argument is outside the exact-legacy serving contract: $argument" >&2
          exit 64
          ;;
      esac
      argument_index=$((argument_index + 1))
    done
    if (( fleet_listen_count != 1 )); then
      echo "exact-legacy serving requires exactly one explicit --fleet-listen" >&2
      exit 64
    fi
    if (( server_identity_count != 1 )); then
      echo "exact-legacy serving requires exactly one explicit --server-identity files|spiffe" >&2
      exit 64
    fi
    case "$server_identity_mode" in
      files)
        if (( server_cert_count != 1 || server_key_count != 1 || server_ca_count != 1 \
          || server_spiffe_socket_count != 0 || server_spiffe_id_count != 0 )); then
          echo "files identity requires exactly one --server-cert, --server-key, and --server-ca and no SPIFFE arguments" >&2
          exit 64
        fi
        ;;
      spiffe)
        if (( server_spiffe_socket_count != 1 || server_spiffe_id_count != 1 \
          || server_cert_count != 0 || server_key_count != 0 || server_ca_count != 0 )); then
          echo "SPIFFE identity requires exactly one --server-spiffe-socket and --server-spiffe-id and no files arguments" >&2
          exit 64
        fi
        ;;
    esac
  '';

  mkServingWrapper =
    {
      name,
      role,
      fixedArguments ? [ ],
      target ? legacyAh,
    }:
    pkgs.writeShellApplication {
      inherit name;
      text = ''
        ${servingGuard}
        exec ${target}/bin/ah server ${role} ${lib.escapeShellArgs fixedArguments} "$@"
      '';
    };

  accessPoint = mkServingWrapper {
    name = "ah-legacy-access-point";
    role = "start";
    fixedArguments = [ "--no-rest" ];
  };
  executorGateway = mkServingWrapper {
    name = "ah-legacy-executor-gateway";
    role = "executor-gateway";
  };

  mkRestrictedMigrator =
    migrator:
    pkgs.writeShellApplication {
      name = "ah-migrate";
      text = ''
        case "''${1-}" in
          preflight)
            if [[ "$#" -ne 5 \
              || "''${2-}" != "--migration-environment-file" \
              || "''${4-}" != "--serving-environment-file" \
              || -z "''${3-}" \
              || -z "''${5-}" ]]; then
              echo "bridge preflight requires the exact two-file credential boundary" >&2
              exit 64
            fi
            exec ${migrator}/bin/ah-migrate "$@"
            ;;
          run)
            if [[ "$#" -ne 3 \
              || "''${2-}" != "--phase" \
              || "''${3-}" != "legacy-signed-context" ]]; then
              echo "bridge migrator permits only --phase legacy-signed-context" >&2
              exit 64
            fi
            exec ${migrator}/bin/ah-migrate run --phase legacy-signed-context
            ;;
          *)
            echo "bridge migrator permits only preflight or legacy-signed-context" >&2
            exit 64
            ;;
        esac
      '';
    };

  restrictedMigrator = mkRestrictedMigrator currentMigrator;

  contract = {
    schema = "agent-harbor.ahpr-m01-bridge-artifact.v1";
    contract_id = "AHPR-M01-exact-legacy-signed-context-bridge";
    source_identity = {
      product = {
        repository = "https://github.com/agent-harbor/agent-harbor";
        ref = productRef;
        nar_hash = productNarHash;
        relevant_source_sha256 = {
          "crates/ah-cli/src/agent/access_point.rs" = accessPointSourceSha256;
          "crates/ah-cli/src/server/mod.rs" = serverSourceSha256;
          "crates/ah-local-db/src/connection.rs" = connectionSourceSha256;
        };
        historical_flake_sha256 = historicalFlakeSha256;
        historical_flake_lock_sha256 = historicalLockSha256;
        historical_platform_lock = {
          ref = platformRef;
          nar_hash = platformNarHash;
        };
      };
      platform = {
        repository = "https://github.com/agent-harbor/platform";
        ref = platformRef;
        nar_hash = platformNarHash;
      };
      lock_authority = "flake.lock";
    };
    artifact_identity = {
      package = "ahpr-m01-legacy-signed-context-bridge";
      digest_algorithm = "sha256-nar";
      require_one_observed_digest_per_process = true;
      publication_complete = false;
    };
    process_contract = {
      database_environment = "AH_GATEWAY_DATABASE_URL";
      database_kind = "postgresql";
      # The login AH_GATEWAY_DATABASE_URL names. The current product
      # converges a dedicated executor-gateway login (ah-migrate, product
      # role `ah_executor_gateway`, no parent role) that alone holds the
      # gateway control plane; the request role holds no privilege on
      # `executor_gateways`. The exact-legacy gateway predates it: its startup
      # probe reads `executor_gateways.tenant_id`, a column no current schema
      # has (the relation's organization column is `org_id`: product
      # migration 20260928000001 dropped the genesis one and 20261001000001
      # re-added it as `text NOT NULL`, part of the lease key), so it cannot
      # serve a current catalog under any login.
      database_login = {
        current_product_executor_gateway = "ah_executor_gateway";
        exact_legacy_gateway_compatible_with_current_catalog = false;
        reason = "the exact-legacy gateway's startup probe reads executor_gateways.tenant_id, which no current schema has (the organization column is org_id, part of the lease key since product migration 20261001000001), and that gateway predates the dedicated gateway login's control plane";
      };
      startup_database_api = "Database::connect_existing_postgres";
      raw_historical_binary_exposed_as_bundle_entrypoint = false;
      raw_unrestricted_migrator_exposed_as_bundle_entrypoint = false;
      fleet_listener_must_be_explicit = true;
      rest_listener_forced_disabled = true;
      http_connect_listener_forbidden = true;
      role_scope = "product fleet access point and executor gateway only";
      commercial_http_webui_plane = false;
      signed_org_context_capable = false;
      local_control_plane_sqlite_migrations = "historical behavior retained; outside the production PostgreSQL catalog boundary";
      production_postgresql_startup_migrations_forbidden = true;
      post_cutover_service_compatibility = "not proven; the exact legacy processes cannot sign organization context and must not be assumed functional after legacy-signed-context";
      post_cutover_rollback_supported = false;
      rollback_limit = "legacy-signed-context cutover; do not roll back to this artifact after cutover unless a separately reviewed compatibility mechanism is proven";
      node_identity = {
        environment = "AH_NODE_ID";
        accepted_syntax = "^[A-Za-z0-9._:-]{1,128}$";
        binding_limit = "deployment supplies the value; rollout evidence must bind it to node/process/artifact because the wrapper does not attest host identity";
      };
      fleet_tls_identity = {
        must_be_explicit_once = true;
        allowed_modes = [
          "files"
          "spiffe"
        ];
        forbidden_modes = [ "dev" ];
        files_required_arguments = [
          "--server-cert"
          "--server-key"
          "--server-ca"
        ];
        spiffe_required_arguments = [
          "--server-spiffe-socket"
          "--server-spiffe-id"
        ];
        cross_mode_arguments_forbidden = true;
        serving_ca_signing_key_arguments_forbidden = true;
        material_validation = "the exact historical binary validates selected mode paths, PEM contents, SPIFFE ID, and Workload API response at startup; the wrapper does not read secret material";
      };
      access_point_non_http_scope = "fleet listener plus historical local ACP/control/recording services; no REST listener or WebUI";
      forbidden_environment_variables = [
        "AH_MIGRATION_DATABASE_URL"
        "AH_DATABASE_URL"
        "AH_ORG_CONTEXT_HMAC_KEY"
        "AH_ROLLOUT_AUTHORIZATION_FILE"
        "AH_ROLLOUT_EVIDENCE_FILE"
        "AH_SERVING_DATABASE_URL"
        "AH_WORKER_DATABASE_URL"
        "AH_MAINTENANCE_DATABASE_URL"
        "AH_REST_HOST"
        "AH_REST_PORT"
        "AH_FLEET_CONNECT_TOKEN"
        "AH_FLEET_CONNECT_TOKEN_FILE"
        "DATABASE_URL"
        "MIGRATION_DATABASE_URL"
        "OWNER_DATABASE_URL"
        "PGDATABASE"
        "PGHOST"
        "PGHOSTADDR"
        "PGPASSFILE"
        "PGPASSWORD"
        "PGPORT"
        "PGSERVICE"
        "PGSERVICEFILE"
        "PGUSER"
      ];
      processes = [
        {
          node = "agent-harbor-prod-001";
          role = "access-point";
          executable = "ah-legacy-access-point";
          fixed_command = [
            "ah"
            "server"
            "start"
            "--no-rest"
          ];
          required_pre_cutover_probes = [
            "artifact-identity"
            "connect-existing"
            "health"
          ];
        }
        {
          node = "agent-harbor-prod-002";
          role = "access-point";
          executable = "ah-legacy-access-point";
          fixed_command = [
            "ah"
            "server"
            "start"
            "--no-rest"
          ];
          required_pre_cutover_probes = [
            "artifact-identity"
            "connect-existing"
            "health"
          ];
        }
        {
          node = "agent-harbor-prod-gateway-001";
          role = "executor-gateway";
          executable = "ah-legacy-executor-gateway";
          fixed_command = [
            "ah"
            "server"
            "executor-gateway"
          ];
          required_pre_cutover_probes = [
            "artifact-identity"
            "connect-existing"
            "health"
            "quic-authorized"
            "quic-cross-org-denied"
          ];
        }
        {
          node = "agent-harbor-prod-gateway-002";
          role = "executor-gateway";
          executable = "ah-legacy-executor-gateway";
          fixed_command = [
            "ah"
            "server"
            "executor-gateway"
          ];
          required_pre_cutover_probes = [
            "artifact-identity"
            "connect-existing"
            "health"
            "quic-authorized"
            "quic-cross-org-denied"
          ];
        }
      ];
      forbidden_startup_paths = [
        "production PostgreSQL Database::open_postgres"
        "production PostgreSQL Database::open"
        "ah-rest-server as the bridge process"
        "ah-platform-access-point as the bridge process"
        "current-product-serving"
        "current-platform-serving"
      ];
    };
    migration_contract = {
      executable = "ah-migrate";
      allowed_commands = [
        [
          "preflight"
          "--migration-environment-file"
          "<runtime-path>"
          "--serving-environment-file"
          "<distinct-runtime-path>"
        ]
        [
          "run"
          "--phase"
          "legacy-signed-context"
        ]
      ];
      required_authorization_variables = [
        "AH_ROLLOUT_AUTHORIZATION_FILE"
        "AH_ROLLOUT_EVIDENCE_FILE"
      ];
      authorization_or_evidence_embedded = false;
      forbidden_phases = [
        "schema-only-expansion"
        "full-current"
      ];
      product_migration_metadata_may_advance = false;
      current_schema_ddl_may_run = false;
    };
    probe_contract = {
      pre_cutover_required_probes = {
        access_point = [
          "artifact-identity"
          "connect-existing"
          "health"
        ];
        executor_gateway = [
          "artifact-identity"
          "connect-existing"
          "health"
          "quic-authorized"
          "quic-cross-org-denied"
        ];
      };
      post_cutover_required_probe = "signed-org-context";
      post_cutover_probe_transport = "external restricted-role PostgreSQL policy probe; never an exact-legacy serving process";
      post_cutover_collection = ''
        After legacy-signed-context commits, use an external restricted-role
        PostgreSQL policy probe: a valid HMAC-signed organization context
        must succeed and an unsigned or altered context must remain
        invisible.  Bind a result to each of the four already-authorized
        node/process/artifact observations, its artifact NAR digest, refs,
        and a new observation window, then retain it as production outcome
        evidence.  The exact legacy processes do not support signing and
        cannot supply this probe or be assumed functional after cutover.
        This outcome is not an input that self-authorizes the earlier
        cutover.
      '';
      webui_availability_proven = false;
    };
    evidence_status = {
      artifact_published = false;
      deployed = false;
      four_process_observed = false;
      cutover_executed = false;
      production_evidence = false;
    };
  };

  contractFile = pkgs.writeText "ahpr-m01-bridge-artifact.json" (builtins.toJSON contract);
  bridge = pkgs.symlinkJoin {
    name = "ahpr-m01-legacy-signed-context-bridge";
    paths = [
      accessPoint
      executorGateway
      restrictedMigrator
    ];
    postBuild = ''
      mkdir -p "$out/share/agent-harbor"
      ln -s ${contractFile} "$out/share/agent-harbor/ahpr-m01-bridge-artifact.json"
    '';
    meta = {
      description = "Exact pre-rename serving and policy-only signed-context rollout bridge";
      license = lib.licenses.agpl3Only;
      platforms = lib.platforms.linux;
    };
  };

  # Exercise wrapper refusal without substituting a mock at the trust
  # boundary: the factories are identical, while exact-source/NAR checks
  # below bind the production dependencies.  Fake targets merely make a
  # successful delegation observable without opening a database.
  fakeTarget = pkgs.writeShellApplication {
    name = "ah";
    text = ''
      printf '%s\n' "$@" > "$AHPR_CAPTURE"
    '';
  };
  fakeMigrator = pkgs.writeShellApplication {
    name = "ah-migrate";
    text = ''
      printf '%s\n' "$@" > "$AHPR_CAPTURE"
    '';
  };
  testAccessPoint = mkServingWrapper {
    name = "ah-legacy-access-point";
    role = "start";
    fixedArguments = [ "--no-rest" ];
    target = fakeTarget;
  };
  testExecutorGateway = mkServingWrapper {
    name = "ah-legacy-executor-gateway";
    role = "executor-gateway";
    target = fakeTarget;
  };
  testMigrator = mkRestrictedMigrator fakeMigrator;

  bridgeContractCheck =
    pkgs.runCommand "ahpr-m01-bridge-contract-check"
      {
        nativeBuildInputs = [
          pkgs.coreutils
          pkgs.jq
        ];
      }
      ''
        set -euo pipefail

        manifest=${contractFile}
        test "$(jq -r .source_identity.product.ref "$manifest")" = ${lib.escapeShellArg productRef}
        test "$(jq -r .source_identity.product.nar_hash "$manifest")" = ${lib.escapeShellArg productNarHash}
        test "$(jq -r .source_identity.platform.ref "$manifest")" = ${lib.escapeShellArg platformRef}
        test "$(jq -r .source_identity.platform.nar_hash "$manifest")" = ${lib.escapeShellArg platformNarHash}
        test "$(jq -r .source_identity.product.historical_flake_sha256 "$manifest")" = ${historicalFlakeSha256}
        test "$(jq -r .source_identity.product.historical_flake_lock_sha256 "$manifest")" = ${historicalLockSha256}
        test "$(jq -r .source_identity.product.historical_platform_lock.ref "$manifest")" = ${platformRef}
        test "$(jq -r .source_identity.product.historical_platform_lock.nar_hash "$manifest")" = ${lib.escapeShellArg platformNarHash}
        test "$(jq '[.process_contract.processes[] | select(.role == "access-point")] | length' "$manifest")" = 2
        test "$(jq '[.process_contract.processes[] | select(.role == "executor-gateway")] | length' "$manifest")" = 2
        test "$(jq '.process_contract.processes | length' "$manifest")" = 4
        test "$(jq '.process_contract.processes | map(.node) | unique | length' "$manifest")" = 4
        test "$(jq '.process_contract.processes | map([.node, .role, .executable]) == [
          ["agent-harbor-prod-001", "access-point", "ah-legacy-access-point"],
          ["agent-harbor-prod-002", "access-point", "ah-legacy-access-point"],
          ["agent-harbor-prod-gateway-001", "executor-gateway", "ah-legacy-executor-gateway"],
          ["agent-harbor-prod-gateway-002", "executor-gateway", "ah-legacy-executor-gateway"]
        ]' "$manifest")" = true
        test "$(jq 'all(.process_contract.processes[]; if .role == "access-point" then .fixed_command == ["ah", "server", "start", "--no-rest"] else true end)' "$manifest")" = true
        test "$(jq 'all(.process_contract.processes[]; if .role == "executor-gateway" then .fixed_command == ["ah", "server", "executor-gateway"] else true end)' "$manifest")" = true
        test "$(jq 'all(.process_contract.processes[]; if .role == "access-point" then .required_pre_cutover_probes == ["artifact-identity", "connect-existing", "health"] else .required_pre_cutover_probes == ["artifact-identity", "connect-existing", "health", "quic-authorized", "quic-cross-org-denied"] end)' "$manifest")" = true
        test "$(jq '.migration_contract.forbidden_phases == ["schema-only-expansion", "full-current"]' "$manifest")" = true
        test "$(jq -r .process_contract.startup_database_api "$manifest")" = Database::connect_existing_postgres
        test "$(jq -r .process_contract.database_login.current_product_executor_gateway "$manifest")" = ah_executor_gateway
        test "$(jq -r .process_contract.database_login.exact_legacy_gateway_compatible_with_current_catalog "$manifest")" = false
        test "$(jq -r .process_contract.raw_historical_binary_exposed_as_bundle_entrypoint "$manifest")" = false
        test "$(jq -r .process_contract.raw_unrestricted_migrator_exposed_as_bundle_entrypoint "$manifest")" = false
        test "$(jq -r .process_contract.commercial_http_webui_plane "$manifest")" = false
        test "$(jq -r .process_contract.rest_listener_forced_disabled "$manifest")" = true
        test "$(jq -r .process_contract.http_connect_listener_forbidden "$manifest")" = true
        test "$(jq -r .process_contract.signed_org_context_capable "$manifest")" = false
        test "$(jq -r '.process_contract.forbidden_environment_variables | index("AH_ORG_CONTEXT_HMAC_KEY") != null' "$manifest")" = true
        test "$(jq -r .process_contract.production_postgresql_startup_migrations_forbidden "$manifest")" = true
        test "$(jq -r .process_contract.post_cutover_rollback_supported "$manifest")" = false
        test "$(jq -r .process_contract.node_identity.environment "$manifest")" = AH_NODE_ID
        test "$(jq -r '.process_contract.fleet_tls_identity.allowed_modes == ["files", "spiffe"]' "$manifest")" = true
        test "$(jq -r '.process_contract.fleet_tls_identity.files_required_arguments == ["--server-cert", "--server-key", "--server-ca"]' "$manifest")" = true
        test "$(jq -r '.process_contract.fleet_tls_identity.spiffe_required_arguments == ["--server-spiffe-socket", "--server-spiffe-id"]' "$manifest")" = true
        test "$(jq -r .process_contract.fleet_tls_identity.cross_mode_arguments_forbidden "$manifest")" = true
        test "$(jq -r .process_contract.fleet_tls_identity.serving_ca_signing_key_arguments_forbidden "$manifest")" = true
        test "$(jq -r .probe_contract.post_cutover_required_probe "$manifest")" = signed-org-context
        test "$(jq -r '.probe_contract.pre_cutover_required_probes[][] | select(. == "signed-org-context")' "$manifest")" = ""
        test "$(jq -r .probe_contract.post_cutover_probe_transport "$manifest")" = \
          'external restricted-role PostgreSQL policy probe; never an exact-legacy serving process'
        test "$(jq -r .probe_contract.webui_availability_proven "$manifest")" = false
        test "$(jq -r .evidence_status.production_evidence "$manifest")" = false

        test "$(sha256sum ${legacyProductSource}/crates/ah-cli/src/agent/access_point.rs | cut -d' ' -f1)" = ${accessPointSourceSha256}
        test "$(sha256sum ${legacyProductSource}/crates/ah-cli/src/server/mod.rs | cut -d' ' -f1)" = ${serverSourceSha256}
        test "$(sha256sum ${legacyProductSource}/crates/ah-local-db/src/connection.rs | cut -d' ' -f1)" = ${connectionSourceSha256}
        test "$(sha256sum ${legacyProductSource}/flake.nix | cut -d' ' -f1)" = ${historicalFlakeSha256}
        test "$(sha256sum ${legacyProductSource}/flake.lock | cut -d' ' -f1)" = ${historicalLockSha256}
        grep -Fq 'Database::connect_existing_postgres(url, &PoolConfig::default())' \
          ${legacyProductSource}/crates/ah-cli/src/agent/access_point.rs
        grep -Fq 'connect_existing_postgres requires a PostgreSQL URL' \
          ${legacyProductSource}/crates/ah-local-db/src/connection.rs
        grep -Fq '#[arg(long = "no-rest", hide = true)]' \
          ${legacyProductSource}/crates/ah-cli/src/agent/access_point.rs
        grep -Fq 'default_value_t = FleetServerIdentityMode::Dev' \
          ${legacyProductSource}/crates/ah-cli/src/agent/access_point.rs
        grep -Fq 'Some(ServerCommands::Start(args)) => apply_server_start_defaults(args).run().await' \
          ${legacyProductSource}/crates/ah-cli/src/server/mod.rs
        grep -Fq 'Some(ServerCommands::ExecutorGateway(args)) => args.run_executor_gateway().await' \
          ${legacyProductSource}/crates/ah-cli/src/server/mod.rs
        grep -Fq 'self.no_rest = true;' \
          ${legacyProductSource}/crates/ah-cli/src/agent/access_point.rs
        grep -Fq 'provider.load().await.context("load SPIFFE TLS materials from Workload API")?' \
          ${legacyProductSource}/crates/ah-cli/src/agent/access_point.rs
        test "$(jq -r '.nodes.platform.locked.rev' ${legacyProductSource}/flake.lock)" = ${platformRef}
        test "$(jq -r '.nodes.platform.locked.narHash' ${legacyProductSource}/flake.lock)" = ${lib.escapeShellArg platformNarHash}

        export AHPR_CAPTURE="$TMPDIR/capture"
        export AH_GATEWAY_DATABASE_URL=postgresql://bridge-test.invalid/agent_harbor
        export AH_NODE_ID=agent-harbor-prod-test-001
        ${testAccessPoint}/bin/ah-legacy-access-point \
          --fleet-listen 127.0.0.1:4433 \
          --server-identity files \
          --server-cert /run/credentials/fleet.crt \
          --server-key /run/credentials/fleet.key \
          --server-ca /run/credentials/fleet-ca.crt
        diff -u <(printf '%s\n' server start --no-rest \
          --fleet-listen 127.0.0.1:4433 --server-identity files \
          --server-cert /run/credentials/fleet.crt \
          --server-key /run/credentials/fleet.key \
          --server-ca /run/credentials/fleet-ca.crt) "$AHPR_CAPTURE"
        ${testExecutorGateway}/bin/ah-legacy-executor-gateway \
          --fleet-listen 127.0.0.1:4433 \
          --server-identity spiffe \
          --server-spiffe-socket /run/spire/agent.sock \
          --server-spiffe-id spiffe://agent-harbor.prod/server/gateway-001
        diff -u <(printf '%s\n' server executor-gateway \
          --fleet-listen 127.0.0.1:4433 --server-identity spiffe \
          --server-spiffe-socket /run/spire/agent.sock \
          --server-spiffe-id spiffe://agent-harbor.prod/server/gateway-001) "$AHPR_CAPTURE"

        for hostile in \
          '--db-path=/tmp/hostile.sqlite' \
          '--db-url=postgresql://credential-in-argv.invalid/db' \
          '--no-access-point-loop' \
          '--dump-openapi' \
          '--no-rest' \
          '--rest-port=3001' \
          '--remote-server=http://hostile.invalid' \
          '--fleet-connect-listen=127.0.0.1:8443' \
          '--fleet-connect-token=hostile' \
          '--fleet-connect-token-file=/run/credentials/hostile' \
          '--server-ca-cert=/run/credentials/hostile-ca.crt' \
          '--server-ca-key=/run/credentials/hostile-ca.key'
        do
          if ${testAccessPoint}/bin/ah-legacy-access-point "$hostile" >/dev/null 2>&1; then
            echo "accepted hostile serving argument: $hostile" >&2
            exit 1
          fi
        done
        for hostile_split in \
          '--db-path /tmp/hostile.sqlite' \
          '--db-url postgresql://credential-in-argv.invalid/db' \
          '--rest-host 127.0.0.1' \
          '--rest-port 3001' \
          '--remote-server http://hostile.invalid' \
          '--fleet-connect-listen 127.0.0.1:8443'
        do
          read -r -a hostile_arguments <<< "$hostile_split"
          if ${testAccessPoint}/bin/ah-legacy-access-point \
            "''${hostile_arguments[@]}" >/dev/null 2>&1; then
            echo "accepted hostile split serving arguments: $hostile_split" >&2
            exit 1
          fi
        done
        if AH_GATEWAY_DATABASE_URL=sqlite:/tmp/hostile.sqlite \
          ${testExecutorGateway}/bin/ah-legacy-executor-gateway --fleet-listen 127.0.0.1:4433 >/dev/null 2>&1; then
          echo "accepted non-PostgreSQL bridge database" >&2
          exit 1
        fi
        if AH_MIGRATION_DATABASE_URL=postgresql://owner.invalid/db \
          ${testAccessPoint}/bin/ah-legacy-access-point --fleet-listen 127.0.0.1:4433 >/dev/null 2>&1; then
          echo "accepted owner credential in serving environment" >&2
          exit 1
        fi
        if AH_ORG_CONTEXT_HMAC_KEY=must-not-reach-legacy \
          ${testExecutorGateway}/bin/ah-legacy-executor-gateway --fleet-listen 127.0.0.1:4433 >/dev/null 2>&1; then
          echo "accepted signer secret in legacy serving environment" >&2
          exit 1
        fi
        if AH_REST_PORT=3001 ${testAccessPoint}/bin/ah-legacy-access-point \
          --fleet-listen 127.0.0.1:4433 --server-identity files >/dev/null 2>&1; then
          echo "accepted REST override in legacy serving environment" >&2
          exit 1
        fi
        for forbidden_environment in \
          AH_DATABASE_URL \
          MIGRATION_DATABASE_URL \
          OWNER_DATABASE_URL \
          DATABASE_URL \
          PGDATABASE \
          PGHOST \
          PGHOSTADDR \
          PGPASSFILE \
          PGPASSWORD \
          PGPORT \
          PGSERVICE \
          PGSERVICEFILE \
          PGUSER \
          AH_FLEET_CONNECT_TOKEN \
          AH_FLEET_CONNECT_TOKEN_FILE
        do
          if env "$forbidden_environment=must-not-reach-legacy" \
            ${testAccessPoint}/bin/ah-legacy-access-point \
            --fleet-listen 127.0.0.1:4433 --server-identity files \
            --server-cert /run/credentials/fleet.crt \
            --server-key /run/credentials/fleet.key \
            --server-ca /run/credentials/fleet-ca.crt >/dev/null 2>&1; then
            echo "accepted forbidden serving environment: $forbidden_environment" >&2
            exit 1
          fi
        done
        if ${testAccessPoint}/bin/ah-legacy-access-point >/dev/null 2>&1; then
          echo "accepted access-point startup without an explicit fleet listener" >&2
          exit 1
        fi
        if ${testAccessPoint}/bin/ah-legacy-access-point \
          --fleet-listen 127.0.0.1:4433 >/dev/null 2>&1; then
          echo "accepted serving startup with implicit development identity" >&2
          exit 1
        fi
        if ${testAccessPoint}/bin/ah-legacy-access-point \
          --fleet-listen 127.0.0.1:4433 --server-identity dev >/dev/null 2>&1; then
          echo "accepted explicit development identity" >&2
          exit 1
        fi
        if ${testAccessPoint}/bin/ah-legacy-access-point \
          --fleet-listen 127.0.0.1:4433 --server-identity= >/dev/null 2>&1; then
          echo "accepted empty server identity mode" >&2
          exit 1
        fi
        if ${testAccessPoint}/bin/ah-legacy-access-point \
          --fleet-listen= --server-identity files >/dev/null 2>&1; then
          echo "accepted empty fleet listener" >&2
          exit 1
        fi
        if ${testAccessPoint}/bin/ah-legacy-access-point \
          --fleet-listen 127.0.0.1:4433 --fleet-listen=127.0.0.1:4434 \
          --server-identity files >/dev/null 2>&1; then
          echo "accepted duplicate fleet listeners" >&2
          exit 1
        fi
        if ${testExecutorGateway}/bin/ah-legacy-executor-gateway \
          --fleet-listen 127.0.0.1:4433 \
          --server-identity files --server-identity spiffe >/dev/null 2>&1; then
          echo "accepted duplicate server identity modes" >&2
          exit 1
        fi
        for hostile_identity in \
          '--server-identity files' \
          '--server-identity files --server-cert /run/credentials/fleet.crt --server-key /run/credentials/fleet.key --server-ca /run/credentials/fleet-ca.crt --server-cert /run/credentials/second.crt' \
          '--server-identity files --server-cert /run/credentials/fleet.crt --server-key /run/credentials/fleet.key --server-ca /run/credentials/fleet-ca.crt --server-spiffe-id spiffe://hostile.invalid/server' \
          '--server-identity spiffe --server-spiffe-socket /run/spire/agent.sock' \
          '--server-identity spiffe --server-spiffe-socket /run/spire/agent.sock --server-spiffe-id spiffe://agent-harbor.prod/server/gateway-001 --server-ca /run/credentials/fleet-ca.crt'
        do
          read -r -a hostile_arguments <<< "$hostile_identity"
          if ${testExecutorGateway}/bin/ah-legacy-executor-gateway \
            --fleet-listen 127.0.0.1:4433 \
            "''${hostile_arguments[@]}" >/dev/null 2>&1; then
            echo "accepted incomplete, duplicate, or cross-mode identity: $hostile_identity" >&2
            exit 1
          fi
        done
        if env -u AH_NODE_ID ${testExecutorGateway}/bin/ah-legacy-executor-gateway \
          --fleet-listen 127.0.0.1:4433 --server-identity files >/dev/null 2>&1; then
          echo "accepted missing stable node identity" >&2
          exit 1
        fi
        if AH_NODE_ID='invalid node id' \
          ${testExecutorGateway}/bin/ah-legacy-executor-gateway \
          --fleet-listen 127.0.0.1:4433 --server-identity files >/dev/null 2>&1; then
          echo "accepted invalid stable node identity" >&2
          exit 1
        fi
        oversized_node_id="$(head -c 129 /dev/zero | tr '\0' a)"
        if AH_NODE_ID="$oversized_node_id" \
          ${testExecutorGateway}/bin/ah-legacy-executor-gateway \
          --fleet-listen 127.0.0.1:4433 --server-identity files >/dev/null 2>&1; then
          echo "accepted oversized stable node identity" >&2
          exit 1
        fi

        ${testMigrator}/bin/ah-migrate preflight \
          --migration-environment-file /run/credentials/migration.env \
          --serving-environment-file /run/credentials/serving.env
        diff -u <(printf '%s\n' preflight --migration-environment-file \
          /run/credentials/migration.env --serving-environment-file \
          /run/credentials/serving.env) "$AHPR_CAPTURE"
        ${testMigrator}/bin/ah-migrate run --phase legacy-signed-context
        diff -u <(printf '%s\n' run --phase legacy-signed-context) "$AHPR_CAPTURE"

        for hostile_phase in schema-only-expansion full-current; do
          if ${testMigrator}/bin/ah-migrate run --phase "$hostile_phase" >/dev/null 2>&1; then
            echo "accepted forbidden migration phase: $hostile_phase" >&2
            exit 1
          fi
        done
        if ${testMigrator}/bin/ah-migrate run >/dev/null 2>&1; then
          echo "accepted migration without explicit policy-only phase" >&2
          exit 1
        fi
        for hostile_migrator in \
          'run --phase=legacy-signed-context' \
          'run --phase legacy-signed-context --phase legacy-signed-context' \
          'preflight --serving-environment-file /run/credentials/serving.env --migration-environment-file /run/credentials/migration.env' \
          'preflight --migration-environment-file=/run/credentials/migration.env --serving-environment-file=/run/credentials/serving.env' \
          'preflight --migration-environment-file /run/credentials/migration.env --serving-environment-file /run/credentials/serving.env extra'
        do
          read -r -a hostile_arguments <<< "$hostile_migrator"
          if ${testMigrator}/bin/ah-migrate "''${hostile_arguments[@]}" >/dev/null 2>&1; then
            echo "accepted alternate migrator argument shape: $hostile_migrator" >&2
            exit 1
          fi
        done

        # This intentionally realizes the production bridge and therefore the
        # exact historical ah plus current restricted migrator closures.  The
        # fake targets above test delegation observably; they are not a build
        # substitute for the real artifact.
        test -x ${bridge}/bin/ah-legacy-access-point
        test -x ${bridge}/bin/ah-legacy-executor-gateway
        test -x ${bridge}/bin/ah-migrate
        test "$(find ${bridge}/bin -mindepth 1 -maxdepth 1 | wc -l)" = 3
        test ! -e ${bridge}/bin/ah
        test ! -e ${bridge}/bin/ah-rest-server
        test ! -e ${bridge}/bin/ah-platform-access-point
        test "$(find ${bridge}/share/agent-harbor -mindepth 1 -maxdepth 1 | wc -l)" = 1
        test -L ${bridge}/share/agent-harbor/ahpr-m01-bridge-artifact.json

        # Drive the real historical binary far enough to prove its files and
        # SPIFFE material loaders are present behind the wrapper. These fail
        # before the intentionally unreachable test database is opened.
        mkdir -p "$TMPDIR/home" "$TMPDIR/runtime"
        export HOME="$TMPDIR/home"
        if XDG_RUNTIME_DIR="$TMPDIR/runtime" \
          ${bridge}/bin/ah-legacy-executor-gateway \
          --fleet-listen 127.0.0.1:4433 --server-identity spiffe \
          --server-spiffe-socket "$TMPDIR/missing-spire-agent.sock" \
          --server-spiffe-id spiffe://agent-harbor.prod/server/gateway-001 \
          >"$TMPDIR/real-spiffe.stdout" 2>"$TMPDIR/real-spiffe.stderr"; then
          echo "real legacy gateway accepted an unavailable SPIFFE Workload API" >&2
          exit 1
        fi
        grep -Fq 'load SPIFFE TLS materials from Workload API' \
          "$TMPDIR/real-spiffe.stderr"
        printf '%s\n' not-a-certificate > "$TMPDIR/invalid-cert.pem"
        printf '%s\n' not-a-private-key > "$TMPDIR/invalid-key.pem"
        printf '%s\n' not-a-ca > "$TMPDIR/invalid-ca.pem"
        if XDG_RUNTIME_DIR="$TMPDIR/runtime" \
          ${bridge}/bin/ah-legacy-executor-gateway \
          --fleet-listen 127.0.0.1:4433 --server-identity files \
          --server-cert "$TMPDIR/invalid-cert.pem" \
          --server-key "$TMPDIR/invalid-key.pem" \
          --server-ca "$TMPDIR/invalid-ca.pem" \
          >"$TMPDIR/real-pem.stdout" 2>"$TMPDIR/real-pem.stderr"; then
          echo "real legacy gateway accepted invalid PEM identity" >&2
          exit 1
        fi
        grep -Fq 'load TLS materials from --server-cert/--server-key/--server-ca' \
          "$TMPDIR/real-pem.stderr"

        mkdir -p "$out"
        cp "$manifest" "$out/contract.json"
      '';
in
{
  package = bridge;
  check = bridgeContractCheck;
}
