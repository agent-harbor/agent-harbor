# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# NixOS module for Agent Harbor PostgreSQL database service
#
# This module provides a production-ready PostgreSQL deployment optimized
# for Agent Harbor with multi-tenant support, connection pooling, automated
# backups, and monitoring integration.
#
# Features:
# - PostgreSQL 16 with production-optimized settings
# - PgBouncer for connection pooling (transaction mode)
# - pgBackRest for automated backups with retention policies
# - postgres_exporter for Prometheus metrics integration
# - Automated schema initialization via sqlx migrations
# - Support for tenant-scoped data partitioning
# - SSL/TLS configuration for secure connections
# - Health check integration for monitoring
#
# PostgreSQL Production Settings:
# - max_connections = 200 (supports PgBouncer pooling)
# - shared_buffers = 4GB (configurable for available RAM)
# - effective_cache_size = 12GB (assumes 16GB RAM server)
# - work_mem = 64MB (per query operation)
# - maintenance_work_mem = 512MB (for VACUUM, CREATE INDEX)
# - wal_level = replica (enables streaming replication)
# - max_wal_senders = 3 (supports up to 3 standby servers)
# - wal_keep_size = 1GB (retains WAL for replication lag)
#
# Connection Pooling (PgBouncer):
# - pool_mode = transaction (optimal for stateless REST APIs)
# - max_client_conn = 1000 (handles burst traffic)
# - default_pool_size = 20 (connections per database)
#
# Backup Strategy (pgBackRest):
# - Full backup: Weekly on Sunday
# - Differential backup: Daily
# - Incremental backup: Every 6 hours
# - Retention: 14 days of incremental backups
# - WAL archiving enabled for point-in-time recovery (PITR)
#
# Recovery Procedures:
#
#   1. Point-in-Time Recovery (PITR):
#      sudo -u postgres pgbackrest --stanza=agent-harbor --delta \
#        --type=time --target="2026-02-09 12:30:00" restore
#
#   2. Latest Backup Restore:
#      systemctl stop agent-harbor-postgresql
#      sudo -u postgres pgbackrest --stanza=agent-harbor --delta restore
#      systemctl start agent-harbor-postgresql
#
#   3. Verify Backup Integrity:
#      sudo -u postgres pgbackrest --stanza=agent-harbor info
#
#   4. Manual Full Backup:
#      sudo -u postgres pgbackrest --stanza=agent-harbor --type=full backup
#
# See specs/Multi-Tenant-Access-Point.status.org M9 for design details.

{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.services.agent-harbor.postgresql;

  # Default PostgreSQL settings optimized for 16GB RAM server
  # Users should tune these based on actual available resources
  defaultSharedBuffers = "4GB";
  defaultEffectiveCacheSize = "12GB";
  defaultWorkMem = "64MB";
  defaultMaintenanceWorkMem = "512MB";

  # PgBouncer configuration file
  # See: https://www.pgbouncer.org/config.html
  pgbouncerConfig = pkgs.writeText "pgbouncer.ini" ''
    [databases]
    agent_harbor = host=${cfg.database.socketDir} dbname=agent_harbor

    [pgbouncer]
    listen_addr = ${cfg.pgbouncer.listenAddress}
    listen_port = ${toString cfg.pgbouncer.port}
    unix_socket_dir = ${cfg.pgbouncer.socketDir}
    auth_type = hba
    auth_hba_file = ${pgbouncerHbaFile}
    pool_mode = ${cfg.pgbouncer.poolMode}
    max_client_conn = ${toString cfg.pgbouncer.maxClientConn}
    default_pool_size = ${toString cfg.pgbouncer.defaultPoolSize}
    reserve_pool_size = ${toString cfg.pgbouncer.reservePoolSize}
    reserve_pool_timeout = 5
    server_lifetime = 3600
    server_idle_timeout = 600
    server_connect_timeout = 15
    query_timeout = 0
    query_wait_timeout = 120
    client_idle_timeout = 0
    client_login_timeout = 60
    idle_transaction_timeout = 0
    log_connections = 1
    log_disconnections = 1
    log_pooler_errors = 1
    stats_period = 60
    admin_users = postgres
  '';

  # PgBouncer HBA configuration file
  # Use HBA-style authentication matching PostgreSQL pg_hba.conf
  # See: https://www.pgbouncer.org/config.html#auth_hba_file
  pgbouncerHbaFile = pkgs.writeText "pgbouncer_hba.conf" ''
    # TYPE  DATABASE   USER        ADDRESS        METHOD

    # Local connections via Unix socket
    # Use peer auth for postgres, password auth for other users
    local   all        postgres                   peer
    local   all        all                        scram-sha-256

    # IPv4 local connections
    host    all        all         127.0.0.1/32   scram-sha-256

    # IPv6 local connections
    host    all        all         ::1/128        scram-sha-256
  '';

  # pgBackRest configuration file
  # See: https://pgbackrest.org/configuration.html
  pgbackrestConfig = pkgs.writeText "pgbackrest.conf" ''
    [global]
    repo1-path=${cfg.backup.repositoryPath}
    repo1-retention-full=${toString cfg.backup.retentionFull}
    repo1-retention-diff=${toString cfg.backup.retentionDiff}
    ${
      lib.optionalString
        (cfg.backup.enable && cfg.backup.encryption.enable && cfg.backup.encryption.cipherType != "none")
        ''
          repo1-cipher-type=${cfg.backup.encryption.cipherType}
        ''
    }log-level-console=info
    log-level-file=debug
    start-fast=y

    [agent-harbor]
    pg1-path=${cfg.database.dataDir}
    pg1-port=${toString cfg.database.port}
    pg1-socket-path=${cfg.database.socketDir}
  '';

  # SQL script for initial schema setup
  # This creates the database and runs migrations
  initScript = pkgs.writeText "init-agent-harbor.sql" ''
    -- Create database if it doesn't exist
    SELECT 'CREATE DATABASE agent_harbor'
    WHERE NOT EXISTS (SELECT FROM pg_database WHERE datname = 'agent_harbor')\gexec

    -- Create role if it doesn't exist.
    --
    -- CREATEROLE is required: in hosted (multi-tenant) mode the application's
    -- migration step applies `rls.sql`, which emits `CREATE ROLE` for the four
    -- forced-RLS roles (ah_schema_owner / ah_request / ah_worker /
    -- ah_maintenance) and the per-role GRANTs. The migration connection runs as
    -- `agent_harbor`, so it must be able to create those roles. This mirrors the
    -- test bootstrap (`scripts/with-ephemeral-postgres.sh`), which connects with
    -- SUPERUSER/CREATEROLE to run the same migrations. Serving connections then
    -- `SET ROLE ah_request` (a NOSUPERUSER/NOBYPASSRLS role with no CREATEROLE),
    -- so every request is still executed under forced RLS — CREATEROLE here is
    -- exercised only during boot/migration, never on the served request path.
    DO $$
    BEGIN
      IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'agent_harbor') THEN
        CREATE ROLE "agent_harbor" WITH LOGIN CREATEROLE;
      ELSE
        ALTER ROLE "agent_harbor" WITH CREATEROLE;
      END IF;
    END
    $$;

    -- Grant privileges
    GRANT ALL PRIVILEGES ON DATABASE agent_harbor TO "agent_harbor";

    -- Connect to agent_harbor database for further setup
    \c agent_harbor

    -- Grant schema privileges
    GRANT ALL ON SCHEMA public TO "agent_harbor";
    GRANT ALL PRIVILEGES ON ALL TABLES IN SCHEMA public TO "agent_harbor";
    GRANT ALL PRIVILEGES ON ALL SEQUENCES IN SCHEMA public TO "agent_harbor";

    -- Set default privileges for future tables
    ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT ALL ON TABLES TO "agent_harbor";
    ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT ALL ON SEQUENCES TO "agent_harbor";

    -- Enable required extensions
    CREATE EXTENSION IF NOT EXISTS "uuid-ossp";
    CREATE EXTENSION IF NOT EXISTS "pg_stat_statements";

    -- Create tenant partitioning function (for future use)
    -- This allows efficient tenant isolation via PostgreSQL native partitioning
    -- See: https://www.postgresql.org/docs/current/ddl-partitioning.html
    CREATE OR REPLACE FUNCTION create_tenant_partition(org_id UUID)
    RETURNS void AS $$
    DECLARE
      partition_name TEXT;
    BEGIN
      partition_name := 'tasks_' || REPLACE(org_id::TEXT, '-', '_');

      -- Example: Create partition for tasks table
      -- Uncomment when table partitioning is enabled
      -- EXECUTE format('CREATE TABLE IF NOT EXISTS %I PARTITION OF tasks FOR VALUES IN (%L)',
      --                partition_name, org_id);
    END;
    $$ LANGUAGE plpgsql;

    -- Bootstrap default tenant (tenant zero)
    -- This is created by migration 20260208000002, but we ensure it exists
    INSERT INTO orgs (id, name, slug, status)
    VALUES ('00000000-0000-0000-0000-000000000000', 'Default', 'default', 'active')
    ON CONFLICT (id) DO NOTHING;
  '';

in
{
  options.services.agent-harbor.postgresql = {
    enable = lib.mkEnableOption "Agent Harbor PostgreSQL database service";

    package = lib.mkOption {
      type = lib.types.package;
      default = pkgs.postgresql_16;
      defaultText = lib.literalExpression "pkgs.postgresql_16";
      description = ''
        PostgreSQL package to use.

        PostgreSQL 14+ is recommended for improved partitioning and performance.
        PostgreSQL 16 is the default for latest features and security updates.
      '';
    };

    database = {
      name = lib.mkOption {
        type = lib.types.str;
        default = "agent_harbor";
        description = ''
          Name of the Agent Harbor database.

          This database will be created automatically if it doesn't exist.
        '';
      };

      peerAuthUsers = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [ ];
        example = [ "ah" ];
        description = ''
          PostgreSQL roles that authenticate with `peer` over the local Unix
          socket: the connecting operating-system account must have the role's
          name, so the role needs no password and none exists to leak. Each
          entry may connect only to the database of the same name
          (`local <role> <role> peer`); every other local role keeps
          `scram-sha-256`. The Agent Harbor fleet hub uses this for its own
          account (`database.backend = "postgresql"`).
        '';
      };

      user = lib.mkOption {
        type = lib.types.str;
        default = "agent_harbor";
        description = ''
          PostgreSQL user for Agent Harbor.

          This user will be created automatically with appropriate privileges.
        '';
      };

      port = lib.mkOption {
        type = lib.types.port;
        default = 5432;
        description = ''
          PostgreSQL server port.

          Default: 5432 (standard PostgreSQL port)
        '';
      };

      socketDir = lib.mkOption {
        type = lib.types.str;
        default = "/run/postgresql";
        description = ''
          Directory for PostgreSQL Unix domain sockets.

          PgBouncer and the application connect via Unix socket for security.
        '';
      };

      dataDir = lib.mkOption {
        type = lib.types.str;
        default = "/var/lib/postgresql/${cfg.package.psqlSchema}";
        defaultText = lib.literalExpression ''"/var/lib/postgresql/''${config.services.agent-harbor.postgresql.package.psqlSchema}"'';
        description = ''
          PostgreSQL data directory.

          This is where all database files are stored.
        '';
      };

      sharedBuffers = lib.mkOption {
        type = lib.types.str;
        default = defaultSharedBuffers;
        example = "8GB";
        description = ''
          PostgreSQL shared_buffers setting.

          Recommended: 25% of available RAM for dedicated database server.
          Default: 4GB (suitable for 16GB RAM server)
        '';
      };

      effectiveCacheSize = lib.mkOption {
        type = lib.types.str;
        default = defaultEffectiveCacheSize;
        example = "24GB";
        description = ''
          PostgreSQL effective_cache_size setting.

          Recommended: 50-75% of available RAM.
          Default: 12GB (suitable for 16GB RAM server)
          This helps the query planner make better decisions.
        '';
      };

      workMem = lib.mkOption {
        type = lib.types.str;
        default = defaultWorkMem;
        example = "128MB";
        description = ''
          PostgreSQL work_mem setting (per query operation).

          Used for sort and hash operations.
          Default: 64MB
          Warning: Set this carefully. Total memory = work_mem * max_connections
        '';
      };

      maintenanceWorkMem = lib.mkOption {
        type = lib.types.str;
        default = defaultMaintenanceWorkMem;
        example = "1GB";
        description = ''
          PostgreSQL maintenance_work_mem setting.

          Used for VACUUM, CREATE INDEX, and other maintenance operations.
          Default: 512MB
        '';
      };

      maxConnections = lib.mkOption {
        type = lib.types.int;
        default = 200;
        description = ''
          Maximum number of concurrent connections to PostgreSQL.

          Default: 200
          Note: PgBouncer pools these connections, so the application
          can handle many more concurrent clients.
        '';
      };

      enableSSL = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = ''
          Enable SSL/TLS for PostgreSQL connections.

          When true, PostgreSQL will require SSL for remote connections.
          Unix socket connections (local) remain unencrypted but use peer auth.

          You must provide SSL certificates via the sslCert and sslKey options.

          For production deployments, SSL is strongly recommended and enabled
          by default. Set to false only for development/testing environments.
        '';
      };

      sslCert = lib.mkOption {
        type = lib.types.nullOr lib.types.path;
        default = null;
        example = "/var/lib/acme/db.example.com/cert.pem";
        description = ''
          Path to SSL certificate file.

          Required when enableSSL is true.
        '';
      };

      sslKey = lib.mkOption {
        type = lib.types.nullOr lib.types.path;
        default = null;
        example = "/var/lib/acme/db.example.com/key.pem";
        description = ''
          Path to SSL private key file.

          Required when enableSSL is true.
        '';
      };
    };

    pgbouncer = {
      enable = lib.mkEnableOption ''
        PgBouncer connection pooling.

        Highly recommended for production deployments.
        PgBouncer reduces PostgreSQL connection overhead and improves
        performance for stateless REST API workloads.
      '';

      port = lib.mkOption {
        type = lib.types.port;
        default = 6432;
        description = ''
          PgBouncer listening port.

          Default: 6432 (standard PgBouncer port)
        '';
      };

      listenAddress = lib.mkOption {
        type = lib.types.str;
        default = "127.0.0.1";
        description = ''
          PgBouncer bind address.

          Default: 127.0.0.1 (localhost only)
          Use "0.0.0.0" to accept connections from all interfaces.
        '';
      };

      socketDir = lib.mkOption {
        type = lib.types.str;
        default = "/run/pgbouncer";
        description = ''
          Directory for PgBouncer Unix domain socket.

          The application should connect to PgBouncer via Unix socket
          for best performance and security.
        '';
      };

      poolMode = lib.mkOption {
        type = lib.types.enum [
          "session"
          "transaction"
          "statement"
        ];
        default = "transaction";
        description = ''
          PgBouncer pooling mode.

          - session: Connection released when client disconnects (safest)
          - transaction: Connection released after each transaction (recommended)
          - statement: Connection released after each statement (aggressive)

          Default: transaction (optimal for REST APIs with short transactions)
        '';
      };

      maxClientConn = lib.mkOption {
        type = lib.types.int;
        default = 1000;
        description = ''
          Maximum number of client connections to PgBouncer.

          Default: 1000 (handles burst traffic)
        '';
      };

      defaultPoolSize = lib.mkOption {
        type = lib.types.int;
        default = 20;
        description = ''
          Number of server connections to maintain per database.

          Default: 20
          These are the actual PostgreSQL connections.
        '';
      };

      reservePoolSize = lib.mkOption {
        type = lib.types.int;
        default = 5;
        description = ''
          Number of additional connections to reserve for emergencies.

          Default: 5
        '';
      };
    };

    backup = {
      enable = lib.mkEnableOption ''
        Automated backups via pgBackRest.

        Highly recommended for production deployments.
        Provides full, differential, and incremental backups with
        point-in-time recovery (PITR) capabilities.
      '';

      repositoryPath = lib.mkOption {
        type = lib.types.str;
        default = "/var/lib/pgbackrest";
        description = ''
          Path to pgBackRest backup repository.

          This directory will store all backup files.
          Ensure sufficient disk space for retention policy.
        '';
      };

      retentionFull = lib.mkOption {
        type = lib.types.int;
        default = 2;
        description = ''
          Number of full backups to retain.

          Default: 2 (keeps last 2 weekly full backups)
        '';
      };

      retentionDiff = lib.mkOption {
        type = lib.types.int;
        default = 7;
        description = ''
          Number of differential backups to retain.

          Default: 7 (keeps last 7 daily differential backups)
        '';
      };

      encryption = {
        enable = lib.mkOption {
          type = lib.types.bool;
          default = true;
          description = ''
            Enable encryption for backups.

            Strongly recommended for production deployments to protect
            backup data at rest. Requires encryption.passphraseFile to
            be set when enabled.

            Uses AES-256-CBC encryption by default.
          '';
        };

        cipherType = lib.mkOption {
          type = lib.types.enum [
            "aes-256-cbc"
            "none"
          ];
          default = "aes-256-cbc";
          description = ''
            Encryption cipher for backups.

            - aes-256-cbc: AES-256 encryption in CBC mode (recommended)
            - none: No encryption (not recommended for production)

            Default: aes-256-cbc
          '';
        };

        passphraseFile = lib.mkOption {
          type = lib.types.nullOr lib.types.path;
          default = null;
          example = "/run/secrets/pgbackrest-passphrase";
          description = ''
            Path to file containing the backup encryption passphrase.

            This file should contain a single line with the encryption passphrase.
            The file must be readable by the postgres user.

            IMPORTANT: Keep this passphrase secure and backed up separately.
            Without it, encrypted backups cannot be restored.

            Example with sops-nix:
              services.agent-harbor.postgresql.backup.encryption.passphraseFile =
                config.sops.secrets."pgbackrest-passphrase".path;

              sops.secrets."pgbackrest-passphrase" = {
                owner = "postgres";
                group = "postgres";
                mode = "0400";
              };
          '';
        };
      };

      schedule = {
        full = lib.mkOption {
          type = lib.types.str;
          default = "Sun 02:00";
          description = ''
            Schedule for full backups (systemd timer format).

            Default: Sunday at 2:00 AM
          '';
        };

        differential = lib.mkOption {
          type = lib.types.str;
          default = "Mon-Sat 02:00";
          description = ''
            Schedule for differential backups (systemd timer format).

            Default: Monday-Saturday at 2:00 AM
          '';
        };

        incremental = lib.mkOption {
          type = lib.types.str;
          default = "*-*-* 02,08,14,20:00";
          description = ''
            Schedule for incremental backups (systemd timer format).

            Default: Every 6 hours (2:00, 8:00, 14:00, 20:00)
          '';
        };
      };
    };

    monitoring = {
      enable = lib.mkEnableOption ''
        Prometheus monitoring via postgres_exporter.

        Exposes PostgreSQL metrics for Prometheus scraping.
        Includes database size, connection counts, query performance, etc.
      '';

      port = lib.mkOption {
        type = lib.types.port;
        default = 9187;
        description = ''
          Port for postgres_exporter metrics endpoint.

          Default: 9187 (standard postgres_exporter port)
          Prometheus should scrape http://localhost:9187/metrics
        '';
      };

      listenAddress = lib.mkOption {
        type = lib.types.str;
        default = "127.0.0.1";
        description = ''
          Listen address for postgres_exporter.

          Default: 127.0.0.1 (localhost only)
        '';
      };
    };

    replication = {
      enable = lib.mkEnableOption ''
        PostgreSQL streaming replication support (M13).

        Enables this PostgreSQL instance to act as a replication primary,
        allowing read replicas to stream WAL changes for horizontal read scaling.

        When enabled:
        - Replication slots are created for each configured replica
        - WAL archiving is configured for replica recovery
        - Monitoring metrics include replication lag per replica
      '';

      replicas = lib.mkOption {
        type = lib.types.listOf (
          lib.types.submodule {
            options = {
              name = lib.mkOption {
                type = lib.types.str;
                example = "replica-01";
                description = ''
                  Name of the replica (used for replication slot name).

                  Must be a valid PostgreSQL identifier (alphanumeric + underscore).
                '';
              };

              host = lib.mkOption {
                type = lib.types.str;
                example = "replica-01.internal.example.com";
                description = ''
                  Hostname or IP address of the replica server.

                  Used for monitoring and alerting (not for replication itself,
                  which uses streaming replication protocol).
                '';
              };

              connectionString = lib.mkOption {
                type = lib.types.str;
                example = "postgres://replica-01:5432/agent_harbor?sslmode=require";
                description = ''
                  Connection string to the replica (for monitoring purposes).

                  Used by monitoring systems to check replica lag and health.
                '';
              };

              maxLagBytes = lib.mkOption {
                type = lib.types.int;
                default = 10485760; # 10MB
                description = ''
                  Maximum acceptable replication lag in bytes (default: 10MB).

                  Alerts will be triggered if replication lag exceeds this threshold.
                '';
              };

              maxLagSeconds = lib.mkOption {
                type = lib.types.int;
                default = 60;
                description = ''
                  Maximum acceptable replication lag in seconds (default: 60s).

                  Alerts will be triggered if replica is more than this many
                  seconds behind the primary.
                '';
              };
            };
          }
        );
        default = [ ];
        description = ''
          List of read replicas to configure.

          Each replica will get:
          - A replication slot on the primary
          - Monitoring configuration
          - Alert rules for lag thresholds
        '';
      };

      replicationUser = lib.mkOption {
        type = lib.types.str;
        default = "replication";
        description = ''
          PostgreSQL user for replication connections.

          This user will be created automatically with REPLICATION privilege.
          Default: replication
        '';
      };

      maxWalSenders = lib.mkOption {
        type = lib.types.int;
        default = 10;
        description = ''
          Maximum number of concurrent WAL sender processes.

          Should be at least as large as the number of replicas + 1 for safety.
          Default: 10
        '';
      };

      walKeepSize = lib.mkOption {
        type = lib.types.str;
        default = "2GB";
        description = ''
          Amount of WAL to retain for replication.

          Larger values provide more buffer for replicas that fall behind,
          but consume more disk space.
          Default: 2GB
        '';
      };
    };
  };

  config = lib.mkIf cfg.enable {
    # Assertions for configuration validation
    assertions = [
      {
        assertion =
          !cfg.database.enableSSL || (cfg.database.sslCert != null && cfg.database.sslKey != null);
        message = ''
          PostgreSQL SSL is enabled but sslCert or sslKey is not set.
          Provide valid SSL certificate and key paths.
        '';
      }
      {
        assertion = cfg.pgbouncer.defaultPoolSize <= cfg.database.maxConnections;
        message = ''
          PgBouncer defaultPoolSize (${toString cfg.pgbouncer.defaultPoolSize}) exceeds
          PostgreSQL maxConnections (${toString cfg.database.maxConnections}).
          Increase maxConnections or reduce defaultPoolSize.
        '';
      }
      {
        assertion =
          !cfg.backup.enable
          || !cfg.backup.encryption.enable
          || cfg.backup.encryption.cipherType == "none"
          || cfg.backup.encryption.passphraseFile != null;
        message = ''
          Backup encryption is enabled but encryption.passphraseFile is not set.
          Provide a path to a file containing the encryption passphrase, or
          disable encryption by setting backup.encryption.enable = false.
        '';
      }
    ];

    # PostgreSQL service configuration
    services.postgresql = {
      enable = true;
      package = cfg.package;
      port = cfg.database.port;
      dataDir = cfg.database.dataDir;

      # Ensure database and user exist
      ensureDatabases = [ cfg.database.name ];
      ensureUsers = [
        {
          name = cfg.database.user;
          ensureDBOwnership = true;
        }
      ];

      # Production-optimized PostgreSQL settings
      # See: https://www.postgresql.org/docs/current/runtime-config.html
      settings = {
        # Connection settings
        max_connections = cfg.database.maxConnections;
        superuser_reserved_connections = 3;

        # Memory settings
        shared_buffers = cfg.database.sharedBuffers;
        effective_cache_size = cfg.database.effectiveCacheSize;
        work_mem = cfg.database.workMem;
        maintenance_work_mem = cfg.database.maintenanceWorkMem;

        # WAL settings (Write-Ahead Logging)
        # Enable for replication and PITR
        wal_level = "replica";
        max_wal_senders = if cfg.replication.enable then cfg.replication.maxWalSenders else 3;
        wal_keep_size = if cfg.replication.enable then cfg.replication.walKeepSize else "1GB";

        # Checkpoints and background writer
        checkpoint_completion_target = 0.9;
        wal_buffers = "16MB";
        bgwriter_delay = "200ms";
        bgwriter_lru_maxpages = 100;
        bgwriter_lru_multiplier = 2.0;

        # Query planner
        random_page_cost = 1.1; # Optimized for SSD storage
        effective_io_concurrency = 200;
        default_statistics_target = 100;

        # Logging
        log_statement = "ddl";
        log_connections = true;
        log_disconnections = true;
        log_duration = false;
        log_line_prefix = "%t [%p]: [%l-1] user=%u,db=%d,app=%a,client=%h ";
        log_lock_waits = true;
        log_temp_files = 0;
        log_autovacuum_min_duration = 0;

        # Autovacuum (automatic maintenance)
        autovacuum = true;
        autovacuum_max_workers = 3;
        autovacuum_naptime = "1min";

        # Performance monitoring
        shared_preload_libraries = "pg_stat_statements";
        "pg_stat_statements.track" = "all";
        "pg_stat_statements.max" = 10000;

        # Security
        password_encryption = "scram-sha-256";
      }
      // lib.optionalAttrs cfg.database.enableSSL {
        ssl = true;
        ssl_cert_file = cfg.database.sslCert;
        ssl_key_file = cfg.database.sslKey;
        ssl_prefer_server_ciphers = true;
        ssl_min_protocol_version = "TLSv1.2";
        ssl_ciphers = "HIGH:!aNULL:!MD5";
      }
      // lib.optionalAttrs cfg.backup.enable {
        # Enable WAL archiving for pgBackRest
        archive_mode = "on";
        # The server runs this with its own environment, which has neither the
        # binary on its PATH nor a config file at pgBackRest's default location,
        # so both are given explicitly.
        archive_command = "${pkgs.pgbackrest}/bin/pgbackrest --config=${pgbackrestConfig} --stanza=agent-harbor archive-push %p";
      };

      # PostgreSQL authentication configuration
      authentication = lib.mkOverride 10 (
        ''
          # TYPE  DATABASE        USER            ADDRESS                 METHOD

          # Local connections via Unix socket
          # Use peer auth for postgres superuser, scram-sha-256 for other users
          local   all             postgres                                peer
          ${lib.concatMapStringsSep "\n          " (u: "local   ${u}  ${u}  peer") cfg.database.peerAuthUsers}
          local   all             all                                     scram-sha-256

          # IPv4 local connections
          host    all             all             127.0.0.1/32            scram-sha-256

          # IPv6 local connections
          host    all             all             ::1/128                 scram-sha-256
        ''
        + lib.optionalString cfg.database.enableSSL ''

          # Remote connections (require SSL)
          hostssl all             all             0.0.0.0/0               scram-sha-256
          hostssl all             all             ::/0                    scram-sha-256
        ''
        + lib.optionalString cfg.replication.enable ''

          # Replication connections (M13)
          # Allow replication user to connect from replica hosts
          ${lib.concatMapStringsSep "\n" (
            replica:
            "host    replication     ${cfg.replication.replicationUser}             ${replica.host}/32            scram-sha-256"
          ) cfg.replication.replicas}
        ''
      );

      # Initial database setup
      initialScript = initScript;
    };

    # PgBouncer service (if enabled)
    systemd.services.pgbouncer = lib.mkIf cfg.pgbouncer.enable {
      description = "PgBouncer connection pooler for Agent Harbor PostgreSQL";
      after = [ "postgresql.service" ];
      wants = [ "postgresql.service" ];
      wantedBy = [ "multi-user.target" ];

      serviceConfig = {
        Type = "forking";
        User = "postgres";
        Group = "postgres";
        ExecStart = "${pkgs.pgbouncer}/bin/pgbouncer -d ${pgbouncerConfig}";
        ExecReload = "${pkgs.coreutils}/bin/kill -HUP $MAINPID";
        PIDFile = "${cfg.pgbouncer.socketDir}/pgbouncer.pid";
        RuntimeDirectory = "pgbouncer";
        RuntimeDirectoryMode = "0755";

        # Security hardening
        NoNewPrivileges = true;
        PrivateTmp = true;
        ProtectSystem = "strict";
        ProtectHome = true;
        ReadWritePaths = [ cfg.pgbouncer.socketDir ];
      };
    };

    # The operator's `pgbackrest` (info, restore) finds the same configuration
    # as the units, at the path pgBackRest reads by default.
    environment.etc."pgbackrest/pgbackrest.conf" = lib.mkIf cfg.backup.enable {
      source = pgbackrestConfig;
    };

    # pgBackRest backup service (if enabled)
    systemd.services.pgbackrest-stanza-create = lib.mkIf cfg.backup.enable {
      description = "Create pgBackRest stanza for Agent Harbor";
      after = [ "postgresql.service" ];
      wants = [ "postgresql.service" ];
      wantedBy = [ "multi-user.target" ];

      environment =
        lib.mkIf (cfg.backup.encryption.enable && cfg.backup.encryption.passphraseFile != null)
          {
            PGBACKREST_REPO1_CIPHER_PASS_FILE = cfg.backup.encryption.passphraseFile;
          };

      serviceConfig = {
        Type = "oneshot";
        User = "postgres";
        Group = "postgres";
        RemainAfterExit = true;
        ExecStart = pkgs.writeShellScript "pgbackrest-stanza-create" ''
          set -e
          export PGBACKREST_CONFIG=${pgbackrestConfig}

          # Create repository directory
          mkdir -p ${cfg.backup.repositoryPath}
          chown postgres:postgres ${cfg.backup.repositoryPath}

          # `stanza-create` is idempotent. (`info` exits 0 for a stanza that
          # does not exist, so it cannot decide whether to create one.) `check`
          # then proves that WAL archiving reaches the repository.
          ${pkgs.pgbackrest}/bin/pgbackrest --stanza=agent-harbor stanza-create
          ${pkgs.pgbackrest}/bin/pgbackrest --stanza=agent-harbor check
        '';
      };
    };

    # Backup timers and services
    systemd.services.pgbackrest-full = lib.mkIf cfg.backup.enable {
      description = "pgBackRest full backup for Agent Harbor";
      after = [
        "postgresql.service"
        "pgbackrest-stanza-create.service"
      ];
      wants = [ "postgresql.service" ];

      environment =
        lib.mkIf (cfg.backup.encryption.enable && cfg.backup.encryption.passphraseFile != null)
          {
            PGBACKREST_REPO1_CIPHER_PASS_FILE = cfg.backup.encryption.passphraseFile;
          };

      serviceConfig = {
        Type = "oneshot";
        User = "postgres";
        Group = "postgres";
        ExecStart = "${pkgs.pgbackrest}/bin/pgbackrest --config=${pgbackrestConfig} --stanza=agent-harbor --type=full backup";
      };
    };

    systemd.timers.pgbackrest-full = lib.mkIf cfg.backup.enable {
      description = "Timer for pgBackRest full backups";
      wantedBy = [ "timers.target" ];
      timerConfig = {
        OnCalendar = cfg.backup.schedule.full;
        Persistent = true;
      };
    };

    systemd.services.pgbackrest-diff = lib.mkIf cfg.backup.enable {
      description = "pgBackRest differential backup for Agent Harbor";
      after = [
        "postgresql.service"
        "pgbackrest-stanza-create.service"
      ];
      wants = [ "postgresql.service" ];

      environment =
        lib.mkIf (cfg.backup.encryption.enable && cfg.backup.encryption.passphraseFile != null)
          {
            PGBACKREST_REPO1_CIPHER_PASS_FILE = cfg.backup.encryption.passphraseFile;
          };

      serviceConfig = {
        Type = "oneshot";
        User = "postgres";
        Group = "postgres";
        ExecStart = "${pkgs.pgbackrest}/bin/pgbackrest --config=${pgbackrestConfig} --stanza=agent-harbor --type=diff backup";
      };
    };

    systemd.timers.pgbackrest-diff = lib.mkIf cfg.backup.enable {
      description = "Timer for pgBackRest differential backups";
      wantedBy = [ "timers.target" ];
      timerConfig = {
        OnCalendar = cfg.backup.schedule.differential;
        Persistent = true;
      };
    };

    systemd.services.pgbackrest-incr = lib.mkIf cfg.backup.enable {
      description = "pgBackRest incremental backup for Agent Harbor";
      after = [
        "postgresql.service"
        "pgbackrest-stanza-create.service"
      ];
      wants = [ "postgresql.service" ];

      environment =
        lib.mkIf (cfg.backup.encryption.enable && cfg.backup.encryption.passphraseFile != null)
          {
            PGBACKREST_REPO1_CIPHER_PASS_FILE = cfg.backup.encryption.passphraseFile;
          };

      serviceConfig = {
        Type = "oneshot";
        User = "postgres";
        Group = "postgres";
        ExecStart = "${pkgs.pgbackrest}/bin/pgbackrest --config=${pgbackrestConfig} --stanza=agent-harbor --type=incr backup";
      };
    };

    systemd.timers.pgbackrest-incr = lib.mkIf cfg.backup.enable {
      description = "Timer for pgBackRest incremental backups";
      wantedBy = [ "timers.target" ];
      timerConfig = {
        OnCalendar = cfg.backup.schedule.incremental;
        Persistent = true;
      };
    };

    # postgres_exporter monitoring service (if enabled)
    systemd.services.postgres-exporter = lib.mkIf cfg.monitoring.enable {
      description = "Prometheus PostgreSQL exporter for Agent Harbor";
      after = [ "postgresql.service" ];
      wants = [ "postgresql.service" ];
      wantedBy = [ "multi-user.target" ];

      environment = {
        DATA_SOURCE_NAME = "user=postgres host=${cfg.database.socketDir} sslmode=disable";
      };

      serviceConfig = {
        Type = "simple";
        User = "postgres";
        Group = "postgres";
        ExecStart = ''
          ${pkgs.prometheus-postgres-exporter}/bin/postgres_exporter \
            --web.listen-address=${cfg.monitoring.listenAddress}:${toString cfg.monitoring.port}
        '';
        Restart = "always";
        RestartSec = 5;

        # Security hardening
        NoNewPrivileges = true;
        PrivateTmp = true;
        ProtectSystem = "strict";
        ProtectHome = true;
      };
    };

    # Replication setup service (M13)
    systemd.services.postgresql-replication-setup = lib.mkIf cfg.replication.enable {
      description = "PostgreSQL replication setup for Agent Harbor";
      after = [ "postgresql.service" ];
      wants = [ "postgresql.service" ];
      wantedBy = [ "multi-user.target" ];

      serviceConfig = {
        Type = "oneshot";
        User = "postgres";
        Group = "postgres";
        RemainAfterExit = true;
        ExecStart = pkgs.writeShellScript "postgresql-replication-setup" ''
          set -e

          # Wait for PostgreSQL to be ready
          until ${cfg.package}/bin/psql -h ${cfg.database.socketDir} -U postgres -c "SELECT 1" &>/dev/null; do
            echo "Waiting for PostgreSQL to be ready..."
            sleep 1
          done

          # Create replication user if it doesn't exist
          ${cfg.package}/bin/psql -h ${cfg.database.socketDir} -U postgres -d postgres <<EOF
          DO \$\$
          BEGIN
            IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = '${cfg.replication.replicationUser}') THEN
              CREATE ROLE "${cfg.replication.replicationUser}" WITH REPLICATION LOGIN;
            END IF;
          END \$\$;
          EOF

          ${lib.concatMapStringsSep "\n" (replica: ''
            # Create replication slot for ${replica.name}
            ${cfg.package}/bin/psql -h ${cfg.database.socketDir} -U postgres -d postgres <<EOF
            SELECT pg_create_physical_replication_slot('${replica.name}')
            WHERE NOT EXISTS (
              SELECT 1 FROM pg_replication_slots WHERE slot_name = '${replica.name}'
            );
            EOF

            echo "Replication slot '${replica.name}' configured for replica at ${replica.host}"
          '') cfg.replication.replicas}

          echo "Replication setup completed successfully"
        '';
      };
    };

    # Directory for pgBackRest
    systemd.tmpfiles.rules = lib.mkIf cfg.backup.enable [
      "d ${cfg.backup.repositoryPath} 0750 postgres postgres -"
      # pgBackRest's own log directory (it continues without a log file, but the
      # file is what an operator reads after a failed archive or backup).
      "d /var/log/pgbackrest 0750 postgres postgres -"
    ];

    # Ensure required packages are available
    environment.systemPackages =
      with pkgs;
      [
        cfg.package
      ]
      ++ lib.optional cfg.pgbouncer.enable pkgs.pgbouncer
      ++ lib.optional cfg.backup.enable pkgs.pgbackrest
      ++ lib.optional cfg.monitoring.enable pkgs.prometheus-postgres-exporter;
  };
}
