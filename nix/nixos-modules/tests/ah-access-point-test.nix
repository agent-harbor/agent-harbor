# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# NixOS VM test for Agent Harbor Access Point service
#
# This test verifies that the access point service:
# 1. Starts successfully in both single-user and multi-tenant modes
# 2. Creates necessary database files and directories
# 3. Responds to health check endpoints
# 4. Enforces security policies correctly
# 5. Handles PostgreSQL backend (if available)
#
# Run this test with:
#   nix build .#checks.x86_64-linux.ah-access-point-test
#
# Or run interactively:
#   nix run .#checks.x86_64-linux.ah-access-point-test.driverInteractive

{
  pkgs ? import <nixpkgs> { },
  system ? builtins.currentSystem,
  ah-rest-server ? null,
  ah-migrate ? null,
}:

let
  # Import the nixosTest function from nixpkgs
  makeTest = import (pkgs.path + "/nixos/tests/make-test-python.nix");

  # Test JWT secret for multi-tenant mode
  testJwtSecret = "test-secret-key-for-testing-only-do-not-use-in-production";

  # Test-only 32-byte hex key for hosted PostgreSQL org-context signing
  testOrgContextHmacKey = "1111111111111111111111111111111111111111111111111111111111111111";
  # The deployment-shared SDK token signing key and executor credential key
  # (exactly 32 bytes as hex); the real-hosted server refuses to start
  # without either.
  testSdkTokenHmacKey = "2222222222222222222222222222222222222222222222222222222222222222";
  testExecutorCredentialKey = "3333333333333333333333333333333333333333333333333333333333333333";

  # Fixed VM-test credentials. These are committed test data, never production
  # values, and let the real hosted units connect through separate principals.
  testMigrationPassword = "test-migration-password";
  testRequestPassword = "test-request-password";
  testWorkerPassword = "test-worker-password";
  testMaintenancePassword = "test-maintenance-password";
  testSsoKek = "2222222222222222222222222222222222222222222222222222222222222222";
  testMigrationSecretsPath = "/run/agent-harbor/test-migration.env";
  testServingSecretsPath = "/run/agent-harbor/test-serving.env";

  # The managed-PostgreSQL bootstrap runs outside the access-point process with
  # the database administrator identity. Reproduce that boundary here: pgcrypto
  # objects remain owned by the uncontrolled bootstrap identity, the stable
  # crypto executor receives only its two exact privileges, and the migration
  # principal can administer the four per-deployment roles without becoming a
  # member of the crypto executor. The product delivery login is deliberately
  # absent: production creates it later through the restricted application
  # CREATEROLE identity, not through this PostgreSQL administrator.
  testPostgresBootstrap = pkgs.writeText "test-postgres-bootstrap.sql" ''
    \set ON_ERROR_STOP on

    DO $$
    BEGIN
      IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'ah_crypto_executor') THEN
        CREATE ROLE ah_crypto_executor
          NOLOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE NOREPLICATION;
      END IF;
      IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'ah_schema_owner') THEN
        CREATE ROLE ah_schema_owner
          NOLOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE NOREPLICATION;
      END IF;
      IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'ah_request') THEN
        CREATE ROLE ah_request
          LOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE NOREPLICATION;
      END IF;
      IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'ah_worker') THEN
        CREATE ROLE ah_worker
          LOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE NOREPLICATION;
      END IF;
      IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'ah_maintenance') THEN
        CREATE ROLE ah_maintenance
          NOLOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE NOREPLICATION;
      END IF;
      IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'ah_maintenance_login') THEN
        CREATE ROLE ah_maintenance_login
          LOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE NOREPLICATION;
      END IF;
    END
    $$;

    ALTER ROLE "agent-harbor" PASSWORD '${testMigrationPassword}';
    ALTER ROLE ah_request PASSWORD '${testRequestPassword}';
    ALTER ROLE ah_worker PASSWORD '${testWorkerPassword}';
    ALTER ROLE ah_maintenance_login PASSWORD '${testMaintenancePassword}';

    GRANT ah_schema_owner TO "agent-harbor"
      WITH ADMIN TRUE, SET TRUE, INHERIT FALSE;
    GRANT ah_request TO "agent-harbor"
      WITH ADMIN TRUE, SET TRUE, INHERIT FALSE;
    GRANT ah_worker TO "agent-harbor"
      WITH ADMIN TRUE, SET TRUE, INHERIT FALSE;
    GRANT ah_maintenance TO "agent-harbor"
      WITH ADMIN TRUE, SET TRUE, INHERIT FALSE;
    GRANT ah_request TO ah_schema_owner
      WITH ADMIN FALSE, SET TRUE, INHERIT FALSE;
    GRANT ah_maintenance TO ah_schema_owner
      WITH ADMIN FALSE, SET TRUE, INHERIT FALSE;
    GRANT ah_maintenance TO ah_maintenance_login
      WITH ADMIN FALSE, SET TRUE, INHERIT FALSE;
    GRANT ah_crypto_executor TO ah_schema_owner
      WITH ADMIN FALSE, SET TRUE, INHERIT TRUE;

    GRANT CONNECT, TEMPORARY ON DATABASE "agent-harbor"
      TO ah_request, ah_worker, ah_maintenance_login;

    CREATE SCHEMA IF NOT EXISTS ah_crypto;
    CREATE EXTENSION IF NOT EXISTS pgcrypto WITH SCHEMA ah_crypto;
    REVOKE ALL ON SCHEMA ah_crypto FROM PUBLIC;
    REVOKE CREATE ON SCHEMA ah_crypto FROM ah_crypto_executor;
    GRANT USAGE ON SCHEMA ah_crypto TO ah_crypto_executor;
    REVOKE ALL ON FUNCTION ah_crypto.hmac(BYTEA, BYTEA, TEXT) FROM PUBLIC;
    GRANT EXECUTE ON FUNCTION ah_crypto.hmac(BYTEA, BYTEA, TEXT)
      TO ah_crypto_executor;
  '';

  # The production database operator connects with the restricted application
  # login after the administrator-owned crypto/platform foundation is ready.
  # PostgreSQL 16 grants that role one implicit, non-inheritable administrator
  # edge over the new LOGIN; the product migrator needs precisely that edge to
  # converge the role without superuser privileges. Fail closed if an earlier
  # administrator (or another fixture step) created the delivery role instead.
  testProductWorkerBootstrap = pkgs.writeText "test-product-worker-bootstrap.sql" ''
    \set ON_ERROR_STOP on

    DO $$
    BEGIN
      IF EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = 'ah_session_delivery_worker') THEN
        RAISE EXCEPTION 'delivery worker must be created by the restricted application principal';
      END IF;
    END
    $$;

    CREATE ROLE ah_session_delivery_worker
      LOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE NOREPLICATION;
    ALTER ROLE ah_session_delivery_worker PASSWORD '${testWorkerPassword}';
    GRANT CONNECT, TEMPORARY ON DATABASE "agent-harbor"
      TO ah_session_delivery_worker;
  '';

  testMigrationSecrets = pkgs.writeText "test-migration.env" ''
    AH_MIGRATION_DATABASE_URL=postgresql://agent-harbor:${testMigrationPassword}@127.0.0.1/agent-harbor?sslmode=disable
    AH_ORG_CONTEXT_HMAC_KEY=${testOrgContextHmacKey}
  '';

  testServingSecrets = pkgs.writeText "test-serving.env" ''
    AH_SERVING_DATABASE_URL=postgresql://ah_request:${testRequestPassword}@127.0.0.1/agent-harbor?sslmode=disable
    AH_WORKER_DATABASE_URL=postgresql://ah_session_delivery_worker:${testWorkerPassword}@127.0.0.1/agent-harbor?sslmode=disable
    AH_MAINTENANCE_DATABASE_URL=postgresql://ah_maintenance_login:${testMaintenancePassword}@127.0.0.1/agent-harbor?sslmode=disable
    AH_ORG_CONTEXT_HMAC_KEY=${testOrgContextHmacKey}
    AH_SDK_TOKEN_HMAC_KEY=${testSdkTokenHmacKey}
    AH_EXECUTOR_CREDENTIAL_KEY=${testExecutorCredentialKey}
    AH_JWT_SECRET=${testJwtSecret}
    SSO_SECRETS_KEK=${testSsoKek}
    SSO_SECRETS_KEK_ID=vm-test-kek-v1
  '';

  # Create a secrets file for testing
  testSecretsFile = pkgs.writeText "test-secrets.env" ''
    AH_JWT_SECRET=${testJwtSecret}
    AH_API_KEY=test-api-key
  '';

  # Overlay to make ah-rest-server available as pkgs.ah-rest-server in test nodes
  ahOverlay =
    _final: _prev:
    pkgs.lib.optionalAttrs (ah-rest-server != null) {
      inherit ah-rest-server;
    }
    // pkgs.lib.optionalAttrs (ah-migrate != null) {
      inherit ah-migrate;
    };

in
makeTest {
  name = "agent-harbor-access-point";

  nodes = {
    # Test single-user mode with SQLite
    singleUser =
      { config, pkgs, ... }:
      {
        imports = [ ../ah-access-point.nix ];
        nixpkgs.overlays = [ ahOverlay ];

        services.agent-harbor.access-point = {
          enable = true;
          package = pkgs.ah-rest-server;
          settings = {
            port = 3000;
            databaseUrl = "/var/lib/agent-harbor/test.sqlite";
            deploymentMode = "single-user";
            enableCors = true;
            execution = {
              sandboxEnabled = false; # Disable sandbox for VM testing
              fsSnapshotsEnabled = false;
              allowedWorkspacePrefixes = [ "/tmp/" ];
            };
            acp = {
              enable = false;
            };
          };
        };
      };

    # Test multi-tenant mode with SQLite and JWT auth
    multiTenant =
      { config, pkgs, ... }:
      {
        imports = [ ../ah-access-point.nix ];
        nixpkgs.overlays = [ ahOverlay ];

        services.agent-harbor.access-point = {
          enable = true;
          package = pkgs.ah-rest-server;
          settings = {
            port = 3000;
            databaseUrl = "/var/lib/agent-harbor/test.sqlite";
            deploymentMode = "multi-tenant";
            enableCors = false;
            execution = {
              sandboxEnabled = false;
              fsSnapshotsEnabled = false;
              allowedWorkspacePrefixes = [
                "/tmp/"
                "/var/lib/agent-harbor/workspaces/"
              ];
            };
            acp = {
              enable = true;
              port = 8081;
            };
          };
          secretsFile = testSecretsFile;
        };
      };

    # Test the production PostgreSQL migration/serving credential split.
    withPostgres =
      { config, pkgs, ... }:
      {
        imports = [ ../ah-access-point.nix ];
        nixpkgs.overlays = [ ahOverlay ];

        # Enable PostgreSQL
        services.postgresql = {
          enable = true;
          # Keep the VM's implicit creator-edge semantics aligned with the
          # production PostgreSQL major version and the catalog assertion.
          package = pkgs.postgresql_16;
          ensureDatabases = [ "agent-harbor" ];
          ensureUsers = [
            {
              name = "agent-harbor";
              ensureDBOwnership = true;
              # Match the constrained one-shot production migrator: it can
              # administer the pre-created per-deployment roles but is neither
              # a superuser nor able to bypass row-level security.
              ensureClauses.createrole = true;
            }
          ];
        };

        systemd.tmpfiles.rules = [
          # PID 1 injects each root-only file into only its designated unit.
          # The shared service account must never be able to reopen the
          # migration-owner credential from the filesystem after startup.
          "d /run/agent-harbor 0700 root root -"
          "C ${testMigrationSecretsPath} 0400 root root - ${testMigrationSecrets}"
          "C ${testServingSecretsPath} 0400 root root - ${testServingSecrets}"
        ];

        systemd.services.agent-harbor-test-postgres-bootstrap = {
          description = "Prepare the Agent Harbor PostgreSQL security foundation for the VM test";
          requires = [
            "postgresql.service"
            "postgresql-setup.service"
          ];
          after = [
            "postgresql.service"
            "postgresql-setup.service"
          ];
          before = [
            "agent-harbor-migrate.service"
            "agent-harbor-access-point.service"
          ];
          serviceConfig = {
            Type = "oneshot";
            User = "postgres";
            Group = "postgres";
            ExecStart = "${config.services.postgresql.package}/bin/psql --dbname=agent-harbor --file=${testPostgresBootstrap}";
            RemainAfterExit = true;
          };
        };

        systemd.services.agent-harbor-test-product-worker-bootstrap = {
          description = "Create the delivery login as the restricted application principal";
          requires = [ "agent-harbor-test-postgres-bootstrap.service" ];
          after = [ "agent-harbor-test-postgres-bootstrap.service" ];
          before = [
            "agent-harbor-migrate.service"
            "agent-harbor-access-point.service"
          ];
          # Fixed committed VM-test data, never a production credential. This
          # environment belongs only to the disposable one-shot bootstrap.
          environment.PGPASSWORD = testMigrationPassword;
          serviceConfig = {
            Type = "oneshot";
            User = "agent-harbor";
            Group = "agent-harbor";
            ExecStart = "${config.services.postgresql.package}/bin/psql --host=127.0.0.1 --username=agent-harbor --dbname=agent-harbor --file=${testProductWorkerBootstrap}";
            RemainAfterExit = true;
          };
        };

        systemd.services.agent-harbor-migrate = {
          requires = [ "agent-harbor-test-product-worker-bootstrap.service" ];
          after = [ "agent-harbor-test-product-worker-bootstrap.service" ];
        };

        systemd.services.agent-harbor-access-point = {
          requires = [ "agent-harbor-test-product-worker-bootstrap.service" ];
          after = [ "agent-harbor-test-product-worker-bootstrap.service" ];
        };

        services.agent-harbor.access-point = {
          enable = true;
          package = pkgs.ah-rest-server;
          migratePackage = pkgs.ah-migrate;
          migrationSecretsFile = testMigrationSecretsPath;
          servingSecretsFile = testServingSecretsPath;
          migrationPhase = "full-current";
          settings = {
            port = 3000;
            deploymentMode = "multi-tenant";
            jwtIssuer = "https://agent-harbor.test";
            jwtAudience = "agent-harbor-vm-test";
            canonicalOrigin = "https://agent-harbor.test";
            execution = {
              sandboxEnabled = false;
              fsSnapshotsEnabled = false;
              allowedWorkspacePrefixes = [ "/var/lib/agent-harbor/workspaces/" ];
            };
            acp.enable = false;
            platform.enable = true;
          };
        };
      };
  };

  testScript = ''
    # Test 1: Single-user mode with SQLite
    start_all()

    singleUser.wait_for_unit("agent-harbor-access-point.service")
    singleUser.wait_for_open_port(3000)

    # Verify service is running
    singleUser.succeed("systemctl status agent-harbor-access-point.service")

    # Verify database file was created
    singleUser.succeed("test -f /var/lib/agent-harbor/test.sqlite")

    # Test health check endpoint
    singleUser.succeed("curl -fsS http://localhost:3000/api/v1/healthz")

    # Test readiness check endpoint
    singleUser.succeed("curl -fsS http://localhost:3000/api/v1/readyz")

    # Test version endpoint
    version_output = singleUser.succeed("curl -fsS http://localhost:3000/api/v1/version")
    print(f"Version info: {version_output}")

    # Verify CORS headers in single-user mode (should be enabled)
    cors_headers = singleUser.succeed(
        "curl -fsS -D - -o /dev/null -H 'Origin: https://example.test' http://localhost:3000/api/v1/healthz"
    )
    cors_header_lines = {line.strip().lower() for line in cors_headers.splitlines()}
    assert "access-control-allow-origin: *" in cors_header_lines, (
        f"CORS response must allow any origin, got headers: {cors_headers}"
    )
    print("CORS check passed")

    # Verify state directory permissions
    singleUser.succeed("test -d /var/lib/agent-harbor")
    singleUser.succeed("test -d /var/lib/agent-harbor/logs")

    # Test 2: Multi-tenant mode with JWT auth
    multiTenant.wait_for_unit("agent-harbor-access-point.service")
    multiTenant.wait_for_open_port(3000)

    # Verify service is running
    multiTenant.succeed("systemctl status agent-harbor-access-point.service")

    # Health check should work without auth
    multiTenant.succeed("curl -fsS http://localhost:3000/api/v1/healthz")

    # Test that ACP port is open
    multiTenant.wait_for_open_port(8081)
    print("ACP gateway is accessible on port 8081")

    # Verify secretsFile values reached the running service process.
    multiTenant.succeed(
        "main_pid=$(systemctl show --property=MainPID --value agent-harbor-access-point.service); "
        "grep -zFxq 'AH_JWT_SECRET=${testJwtSecret}' /proc/$main_pid/environ"
    )

    # Test that tenant-scoped endpoints require authentication
    # This should return 401 Unauthorized in multi-tenant mode
    auth_status = multiTenant.succeed(
        "curl -sS -o /dev/null -w '%{http_code}' http://localhost:3000/api/v1/tasks"
    )
    assert auth_status.strip() == "401", (
        f"Unauthenticated task listing must return 401, got: {auth_status}"
    )
    print("Multi-tenant mode correctly rejects unauthenticated requests")

    # Test 4: real-hosted PostgreSQL backend
    withPostgres.wait_for_unit("postgresql.service")
    withPostgres.wait_for_unit("agent-harbor-test-postgres-bootstrap.service")
    withPostgres.wait_for_unit("agent-harbor-test-product-worker-bootstrap.service")
    withPostgres.wait_for_unit("agent-harbor-access-point-preflight.service")
    withPostgres.wait_for_unit("agent-harbor-migrate.service")
    withPostgres.wait_for_unit("agent-harbor-access-point.service")
    withPostgres.wait_for_open_port(3000)

    # Verify service is running
    withPostgres.succeed("systemctl status agent-harbor-access-point.service")

    # The real-hosted public probe must pass through the canonical front door.
    withPostgres.succeed(
        "curl -fsS -H 'Host: agent-harbor.test' http://localhost:3000/healthz"
    )

    # The long-running process receives each least-privilege serving identity,
    # but never inherits the one-shot migration credential.
    withPostgres.succeed(
        "main_pid=$(systemctl show --property=MainPID --value agent-harbor-access-point.service); "
        "grep -zFxq 'AH_SERVING_DATABASE_URL=postgresql://ah_request:${testRequestPassword}@127.0.0.1/agent-harbor?sslmode=disable' /proc/$main_pid/environ; "
        "grep -zFxq 'AH_WORKER_DATABASE_URL=postgresql://ah_session_delivery_worker:${testWorkerPassword}@127.0.0.1/agent-harbor?sslmode=disable' /proc/$main_pid/environ; "
        "grep -zFxq 'AH_MAINTENANCE_DATABASE_URL=postgresql://ah_maintenance_login:${testMaintenancePassword}@127.0.0.1/agent-harbor?sslmode=disable' /proc/$main_pid/environ; "
        "grep -zFxq 'AH_ORG_CONTEXT_HMAC_KEY=${testOrgContextHmacKey}' /proc/$main_pid/environ; "
        "! grep -zq '^AH_MIGRATION_DATABASE_URL=' /proc/$main_pid/environ"
    )
    serving_database_variables = withPostgres.succeed(
        "main_pid=$(systemctl show --property=MainPID --value agent-harbor-access-point.service); "
        "tr '\\0' '\\n' < /proc/$main_pid/environ | sed -n 's/=.*//p' | grep 'DATABASE_URL$' | sort"
    )
    assert serving_database_variables.splitlines() == [
        "AH_MAINTENANCE_DATABASE_URL",
        "AH_SERVING_DATABASE_URL",
        "AH_WORKER_DATABASE_URL",
    ], f"unexpected serving database variables: {serving_database_variables}"
    withPostgres.succeed(
        "systemctl cat agent-harbor-migrate.service | grep -Fqx 'EnvironmentFile=${testMigrationSecretsPath}'; "
        "! systemctl cat agent-harbor-migrate.service | grep -Fq 'EnvironmentFile=${testServingSecretsPath}'; "
        "systemctl cat agent-harbor-access-point.service | grep -Fqx 'EnvironmentFile=${testServingSecretsPath}'; "
        "! systemctl cat agent-harbor-access-point.service | grep -Fq 'EnvironmentFile=${testMigrationSecretsPath}'"
    )
    withPostgres.succeed(
        "sudo -u agent-harbor test ! -r ${testMigrationSecretsPath}"
    )
    withPostgres.succeed(
        "sudo -u agent-harbor test ! -r ${testServingSecretsPath}; "
        "test \"$(stat -c '%a:%U:%G' ${testMigrationSecretsPath})\" = '400:root:root'; "
        "test \"$(stat -c '%a:%U:%G' ${testServingSecretsPath})\" = '400:root:root'"
    )

    # The external database bootstrap, not an application-controlled role,
    # must retain ownership of pgcrypto and its schema/HMAC function. The only
    # non-owner ACLs are USAGE/EXECUTE for the narrow NOLOGIN executor role.
    crypto_posture = withPostgres.succeed(
        "sudo -u postgres psql -XAtqc \""
        "SELECT "
        "pg_get_userbyid(n.nspowner) || '|' || "
        "pg_get_userbyid(e.extowner) || '|' || "
        "pg_get_userbyid(p.proowner) || '|' || "
        "e.extnamespace::regnamespace::text || '|' || "
        "(SELECT string_agg(pg_get_userbyid(a.grantee) || ':' || a.privilege_type || ':' || a.is_grantable::text || ':' || pg_get_userbyid(a.grantor), ',' ORDER BY 1) FROM pg_catalog.aclexplode(n.nspacl) a WHERE a.grantee <> n.nspowner) || '|' || "
        "(SELECT string_agg(pg_get_userbyid(a.grantee) || ':' || a.privilege_type || ':' || a.is_grantable::text || ':' || pg_get_userbyid(a.grantor), ',' ORDER BY 1) FROM pg_catalog.aclexplode(p.proacl) a WHERE a.grantee <> p.proowner) "
        "FROM pg_namespace n "
        "JOIN pg_extension e ON e.extname = 'pgcrypto' AND e.extnamespace = n.oid "
        "JOIN pg_proc p ON p.pronamespace = n.oid AND p.proname = 'hmac' AND p.proargtypes = '17 17 25'::oidvector "
        "WHERE n.nspname = 'ah_crypto'\" agent-harbor"
    )
    assert crypto_posture.strip() == (
        "postgres|postgres|postgres|ah_crypto|"
        "ah_crypto_executor:USAGE:false:postgres|"
        "ah_crypto_executor:EXECUTE:false:postgres"
    ), f"unexpected pgcrypto ownership/ACL posture: {crypto_posture}"

    migration_crypto_memberships = withPostgres.succeed(
        "sudo -u postgres psql -XAtqc \""
        "SELECT count(*) FROM pg_auth_members m "
        "JOIN pg_roles parent ON parent.oid = m.roleid "
        "JOIN pg_roles member ON member.oid = m.member "
        "WHERE parent.rolname = 'ah_crypto_executor' AND member.rolname = 'agent-harbor'\" agent-harbor"
    )
    assert migration_crypto_memberships.strip() == "0", (
        "the migration login must not inherit or assume ah_crypto_executor"
    )

    migration_role_bits = withPostgres.succeed(
        "sudo -u postgres psql -XAtqc \""
        "SELECT concat_ws(':', "
        "CASE WHEN rolsuper THEN 'true' ELSE 'false' END, "
        "CASE WHEN rolbypassrls THEN 'true' ELSE 'false' END, "
        "CASE WHEN rolcreatedb THEN 'true' ELSE 'false' END, "
        "CASE WHEN rolcreaterole THEN 'true' ELSE 'false' END) "
        "FROM pg_roles WHERE rolname = 'agent-harbor'\" agent-harbor"
    )
    assert migration_role_bits.strip() == "false:false:false:true", (
        f"migration login must be constrained to CREATEROLE: {migration_role_bits}"
    )

    # This is not merely a role-exists check. An administrator-created
    # delivery login has no restricted-creator edge and must fail; any extra
    # membership or option drift must fail even if serving startup succeeds.
    delivery_role_authority = withPostgres.succeed(
        "sudo -u postgres psql -XAtqc \""
        "SELECT concat_ws('|', "
        "CASE WHEN role.rolcanlogin AND role.rolinherit "
        "AND NOT role.rolsuper AND NOT role.rolbypassrls "
        "AND NOT role.rolcreatedb AND NOT role.rolcreaterole "
        "AND NOT role.rolreplication THEN 'safe' ELSE 'unsafe' END, "
        "(SELECT count(*) FROM pg_auth_members membership "
        "JOIN pg_roles member ON member.oid = membership.member "
        "JOIN pg_roles grantor ON grantor.oid = membership.grantor "
        "WHERE membership.roleid = role.oid "
        "AND member.rolname = 'agent-harbor' AND grantor.rolsuper "
        "AND membership.admin_option "
        "AND NOT membership.inherit_option AND NOT membership.set_option), "
        "(SELECT count(*) FROM pg_auth_members membership "
        "JOIN pg_roles parent ON parent.oid = membership.roleid "
        "JOIN pg_roles grantor ON grantor.oid = membership.grantor "
        "WHERE membership.member = role.oid "
        "AND parent.rolname = 'ah_worker' "
        "AND grantor.rolname = 'agent-harbor' "
        "AND NOT membership.admin_option "
        "AND membership.inherit_option AND membership.set_option), "
        "(SELECT count(*) FROM pg_auth_members membership "
        "WHERE membership.roleid = role.oid OR membership.member = role.oid)) "
        "FROM pg_roles role WHERE role.rolname = 'ah_session_delivery_worker'\" agent-harbor"
    )
    assert delivery_role_authority.strip() == "safe|1|1|2", (
        f"delivery login must have exactly one inert restricted-creator edge "
        f"and one worker-parent edge, with no other memberships: {delivery_role_authority}"
    )

    request_identity = withPostgres.succeed(
        "PGPASSWORD=${testRequestPassword} psql -h 127.0.0.1 -U ah_request -XAtqc \"SELECT concat_ws('|', session_user, current_user)\" agent-harbor"
    )
    worker_identity = withPostgres.succeed(
        "PGPASSWORD=${testWorkerPassword} psql -h 127.0.0.1 -U ah_session_delivery_worker -XAtqc \"SELECT concat_ws('|', session_user, current_user)\" agent-harbor"
    )
    maintenance_identity = withPostgres.succeed(
        "PGPASSWORD=${testMaintenancePassword} psql -h 127.0.0.1 -U ah_maintenance_login -XAtqc \"SELECT concat_ws('|', session_user, current_user); SET ROLE ah_maintenance; SELECT concat_ws('|', session_user, current_user)\" agent-harbor"
    )
    assert request_identity.strip() == "ah_request|ah_request"
    assert worker_identity.strip() == "ah_session_delivery_worker|ah_session_delivery_worker"
    assert maintenance_identity.splitlines() == [
        "ah_maintenance_login|ah_maintenance_login",
        "ah_maintenance_login|ah_maintenance",
    ]

    # The canonical hosted API must reject unauthenticated tenant requests in
    # JSON instead of redirecting or accidentally serving them.
    hosted_auth_status = withPostgres.succeed(
        "curl -sS -o /tmp/hosted-auth-response -w '%{http_code}' -H 'Host: agent-harbor.test' http://localhost:3000/api/v1/tasks"
    )
    assert hosted_auth_status.strip() == "401", (
        f"Hosted unauthenticated task listing must return 401, got: {hosted_auth_status}"
    )
    withPostgres.succeed("grep -q '\"error\".*\"unauthorized\"' /tmp/hosted-auth-response")

    # Verify database connection and schema initialization.
    tasks_table_count = withPostgres.succeed(
        "sudo -u postgres psql -XAtqc \"SELECT count(*) FROM information_schema.tables WHERE table_schema = 'public' AND table_name = 'tasks'\" agent-harbor"
    )
    assert tasks_table_count.strip() == "1", (
        f"PostgreSQL must contain exactly one public.tasks table, got: {tasks_table_count}"
    )

    # A systemd-active process is not enough: background workers must not be
    # looping on RLS/function privilege failures after successful startup.
    withPostgres.succeed(
        "! journalctl -u agent-harbor-access-point.service --no-pager "
        "| grep -Ei '(^|[[:space:]])(error|fatal|panic)(:|[[:space:]])|permission denied|row-level security policy'"
    )

    # Test systemd service restart (should work cleanly)
    singleUser.succeed("systemctl restart agent-harbor-access-point.service")
    singleUser.wait_for_open_port(3000)
    singleUser.succeed("curl -fsS http://localhost:3000/api/v1/healthz")
    print("Service restart successful")

    # Test log output
    logs = singleUser.succeed("journalctl -u agent-harbor-access-point.service --no-pager")

    # Verify no critical errors in logs
    if "CRITICAL" in logs or "FATAL" in logs:
        raise Exception("Critical errors found in service logs")

    # Test security hardening
    # Verify service runs with restricted capabilities
    caps = singleUser.succeed(
        "systemctl show agent-harbor-access-point.service --property=CapabilityBoundingSet"
    )
    assert caps.strip() == "CapabilityBoundingSet=", (
        f"service capability bounding set must be empty, got: {caps}"
    )

    # Verify service runs with correct user/group
    user_check = singleUser.succeed(
        "systemctl show agent-harbor-access-point.service --property=User"
    )
    assert user_check.strip() == "User=agent-harbor", (
        f"service must run as exactly agent-harbor, got: {user_check}"
    )

    print("All tests passed successfully!")
  '';
} { inherit pkgs system; }
