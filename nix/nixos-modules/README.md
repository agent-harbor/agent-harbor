# Agent Harbor NixOS Modules

This directory contains NixOS modules for deploying Agent Harbor services in production.

## Available Modules

### `ah-postgresql` - PostgreSQL Database Service

Production-ready PostgreSQL database with connection pooling, backups, and monitoring for Agent Harbor.

**Features:**

- PostgreSQL 16 with production-optimized settings
- PgBouncer connection pooling (transaction mode)
- pgBackRest automated backups with PITR support
- postgres_exporter for Prometheus metrics
- Automated schema initialization via sqlx migrations
- Support for tenant-scoped data partitioning
- SSL/TLS configuration for secure connections
- Comprehensive backup retention policies

### `ah-hub-database`, `ah-hub-etcd`, `ah-hub-database-router` - the hub's HA PostgreSQL pair

The hub's highly available database (specs/Durable-Execution-State-and-HA.md
§ 10, FHA-M6): PostgreSQL 17 under Patroni with etcd, synchronous replication
that degrades to asynchronous while the standby is away, TLS with
`verify-full` and a `hostssl`-only `pg_hba`, pgBackRest with an encrypted
off-host repository and continuous WAL archiving, a monthly restore drill,
volume options with a separate-and-encrypted check, and Prometheus alert
rules (`monitoring.rulesFile`). `ah-hub-etcd` is the etcd member that the
database hosts and a witness run. `ah-hub-database-router` is the HAProxy
on a hub replica host that follows Patroni's `GET /primary`. The fleet hub
turns it on with `database.backend = "postgresql-cluster"`. Point-in-time
restores bootstrap a new cluster behind a restore-barrier hook. Topology,
certificates, secrets and the restore procedure:
[docs/PostgreSQL-Deployment.md § High availability](../../docs/PostgreSQL-Deployment.md#high-availability-the-nixos-database-pair).

```nix
services.agent-harbor.hub-database = {
  enable = true;
  name = "db-a";
  members = { db-a.address = "10.0.0.11"; db-b.address = "10.0.0.12"; };
  hub.clientNetworks = [ "10.0.1.21/32" "10.0.1.22/32" ];
  hub.passwordFile = "/run/secrets/hub-db/hub-password";
  secrets = { replicationPasswordFile = ...; rewindPasswordFile = ...; restApiPasswordFile = ...; };
  tls = { caFile = ...; certFile = ...; keyFile = ...; };   # names the node and the router's serviceName
  etcd = { endpoints = [ "10.0.0.11:2379" "10.0.0.12:2379" "10.0.0.13:2379" ]; tls = { ... }; };
  backup = {
    repository = { type = "s3"; path = "/hub"; s3-bucket = "..."; s3-endpoint = "..."; s3-region = "..."; };
    environmentFile = "/run/secrets/hub-db/pgbackrest.env";   # PGBACKREST_REPO1_S3_KEY=...
    cipherPassFile = "/run/secrets/hub-db/repo-cipher-pass";
  };
};
```

Tests: `just test-nixos-hub-pg-failover`, `just test-nixos-hub-pg-backup-restore`,
`just test-hub-database-modules-nix`.

### `ah-access-point` - Access Point Service

Production-ready systemd service for the Agent Harbor REST API server with multi-tenant support.

**Features:**

- Multi-tenant or single-user deployment modes
- PostgreSQL or SQLite database backends
- TLS/ACME integration for HTTPS endpoints
- Security hardening with systemd sandboxing
- Health check endpoints
- Secrets management via sops-nix
- Agent Client Protocol (ACP) gateway support

### `ah-breakage-ingest` - Breakage Ingestion Service

The breakage report ingest service (`specs/Breakage-Ingestion-API.md`
§ Deployment): `serve-ingest` behind an nginx origin whose access log has no
client address, `serve-triage` on an internal operator origin, the hourly
retention job, the migrations, and a dedicated database whose four logins
authenticate by peer credentials. No host name is built in (the hosted origin
is the spec's Open Question 1), and `package` must be supplied until a
`pkgs.ah-breakage-ingest` derivation exists.

```nix
services.agent-harbor.breakage-ingest = {
  enable = true;
  package = ah-breakage-ingest; # built from the platform workspace
  triage.jwtIssuer = "https://platform.example.com";
  triage.secretsFile = "/run/agent-harbor/breakage-triage.env"; # AH_JWT_SECRET=...
  frontProxy.ingest = { enable = true; domain = "breakage-ingest.example.com"; };
  frontProxy.triage = {
    enable = true;
    domain = "breakage-triage.ops.example.internal";
    listenAddresses = [ "10.0.0.5" ];
    allowedNetworks = [ "10.0.0.0/8" ];
  };
};
```

### `ah-user-daemon` - Per-User Daemon

The standard per-user daemon (`services.agent-harbor.user-daemon`): one
system-wide systemd user unit, `agent-harbor-daemon`, that runs
`ah server start --no-access-point-loop --at-startup` for every account whose
`daemon.autostart` is on, plus the hot-upgrade activation hook.
`accounts.<account>` declares a headless enrollment that account's daemon
keeps with an API key, with no `ah login` and no service of its own
([Self-Hosted-Fleet.md §3.2.1](../../specs/Self-Hosted-Fleet.md#321-headless-enrollment-through-the-per-user-daemon)):
the module writes `/etc/agent-harbor/users/<account>.toml` (paths only), turns
on lingering, and hands the daemon the vault passphrase file through
`/etc/agent-harbor/users/<account>.env`. A server with `joinVault = true` also
makes the daemon join the account's vault as a new device, waiting only for
`ah credentials device approve <FP>` on a trusted device
([§3.2.2](../../specs/Self-Hosted-Fleet.md#322-declared-vault-device-enrollment-through-the-per-user-daemon)).

```nix
services.agent-harbor.user-daemon = {
  enable = true;
  accounts.alice = {
    servers.hub = {
      url = "https://hub.example.com";
      apiKeyFile = "/run/secrets/agent-harbor-hub.key"; # outside the store
      joinVault = true; # optional: join the vault; needs vaultPassphraseFile
    };
    vaultPassphraseFile = "/run/secrets/agent-harbor-vault-passphrase";
  };
};
```

Operator-enrolled hosts using one-time bootstrap tokens keep using
`ah-enrollment-daemon` (`services.agent-harbor.enrollment-daemon.enrollments`).
Evaluation test: `just test-user-daemon-module-nix`.

### `ah-load-balancer` - Load Balancer (nginx Reverse Proxy)

Production-ready nginx reverse proxy with load balancing across multiple access point instances.

**Features:**

- HTTP/HTTPS load balancing with health checks
- Sticky sessions for SSE/WebSocket connections (ip_hash)
- Rate limiting at proxy level
- ACME/Let's Encrypt TLS automation
- Security headers (HSTS, X-Frame-Options, etc.)
- Prometheus metrics via nginx-prometheus-exporter
- TLS 1.2+ only (rejects older versions)
- Strong cipher suites with forward secrecy
- Backend connection pooling and keepalive

### `ah-fleet-hub` - Hub behind its own nginx

With `services.agent-harbor.fleet-hub.tls.enable`, nginx connects to the hub from
a loopback address of its own (`tls.proxyAddress`, `127.65.72.1` by default).
The hub believes `X-Forwarded-For` and `X-Forwarded-Proto` from that address
alone, and `ah-hub-proxy-address.service` lets only nginx's user send from it.
The description of `tls.proxyAddress` says what this protects. The hub runs only
while that unit does. If the unit's process dies, the hub stops, and both start
again once the rule is loaded; a restart of the unit restarts the hub. If the
process dies, or the rule fails to load, several times within two minutes, the
unit stays failed and the hub down. After fixing the cause
(`journalctl -u ah-hub-proxy-address`), run
`systemctl reset-failed ah-hub-proxy-address.service` and start the hub.

A hub stopped with `systemctl stop ah-fleet-hub.service` starts again when that
unit is started or restarted, also after its process died. To keep the hub down
until the next boot or `nixos-rebuild switch`, run
`systemctl stop ah-hub-proxy-address.service`, which stops both;
`systemctl start ah-fleet-hub.service` starts both.

**Upgrading a hub that has `tls.enable`:**

- The module writes `/etc/agent-harbor/users/<user>.toml` for the hub's account
  and pins `webui.trusted-proxies` in it. If your configuration declares that
  file too, evaluation fails with a conflicting definition: move your settings
  to `<stateDir>/config.toml`. A `trusted-proxies` there no longer has an effect.
- If you added a `proxy_bind` of your own to the hub's nginx location, remove
  it: nginx refuses a second one. Set `tls.proxyAddress` to choose the address.
- The kernel must be Linux 5.12 or newer; an older `boot.kernelPackages` is
  refused at evaluation. In a container the host's kernel counts, which the
  evaluation cannot see (nor can it with `boot.kernel.enable = false`): on an
  older one the hub does not start.
- A `rest.host` of `::1` or `localhost` is refused at evaluation. Use
  `127.0.0.1`.

Evaluation test: `ah-fleet-hub-proxy-address-eval-test`; VM test:
`just test-nixos-fleet-hub-proxy-address`.

### OSS Hub appliance image

`nix/ah-oss-hub-appliance.nix` composes `ah-fleet-hub` (with the load balancer
and PostgreSQL it configures), cloud-init and sshd into the NixOS image the
one-click cloud launchers boot (20 GiB root, `/var/lib/ah` from the volume
labelled `ah-data`). `nix/ah-oss-hub-images.nix` exposes it:

```bash
# x86_64-linux host: the x86_64 UEFI qcow2 image; an aarch64-linux host builds the arm64 one
nix build .#ah-oss-hub-image
# another architecture, given a builder for it
nix build .#nixosConfigurations.ah-oss-hub-aarch64-linux.config.system.build.image
# evaluation-only check of the configurations
nix eval --raw .#checks.x86_64-linux.ah-oss-hub-appliance-eval-test.EVAL_PROBLEMS
```

#### Runtime TLS and database selection (specified; stage 2 of the selector implemented)

_Amended 2026-11-21 (decision A):_ there is one image per architecture. The
earlier `ah-oss-hub-postgresql-<system>` configurations and
`ah-oss-hub-image-postgresql` packages are retired by the specification, so
the build commands above name only the default image. The TLS mode and the
database are not fixed when the image is built. A first-boot unit of the hub
module reads `/etc/ah/hub-launcher.env`, which cloud-init writes from the
launcher document, and chooses at boot:

- the TLS mode: `AH_TLS_MODE` (`auto`, `acme`, `internal-ca` or `custom`) with
  `AH_PUBLIC_DOMAIN`, `AH_ACME_EMAIL`, `AH_TLS_CUSTOM_CERT_FILE` and
  `AH_TLS_CUSTOM_KEY_FILE`. With `auto` the precedence is the module's: an
  operator certificate, else a public domain (ACME), else the internal CA.
  `AH_TLS_SANS` stays in `/etc/ah/hub-tls.env` and is not part of the choice;
- the database: `AH_DATABASE_BACKEND` (`sqlite`, the default when the key is
  absent, or `postgresql`).

The unit runs once the volume at `/var/lib/ah` is mounted and before nginx,
the ACME and certificate units, PostgreSQL, the first-boot token unit, the hub
and the bootstrap-payload consumer, all of which require it. It records the
result on the volume, and every later boot applies the record: a reboot never
changes the choice, and a changed env file is ignored with a logged warning
that `ah server status` also shows. An invalid or contradictory file (ACME
without a domain or email, custom mode with a missing or mismatched
certificate or key, an unknown value or key, a missing file, or a volume that
holds the other database's data) makes the unit fail closed with a message that
names the key: nothing listens, the hub does not start, and there is no
fallback to a weaker mode. The options `tls.mode` and `database.backend` still
configure a hub in your own NixOS configuration at build time, as described
below; only the appliance image selects at runtime. The contract is
`specs/One-Click-Cloud-Launchers.md`, section "Runtime Selection of TLS Mode
and Database (Appliance Image)".

**What exists.** The selection logic is the hidden command
`ah server hub-select`. The hub module has the option
`services.agent-harbor.fleet-hub.runtimeSelection.enable` (default `false`: a
hub you configure yourself is unchanged, and so are the module's own tests);
the appliance turns it on. Enabled, the module adds `ah-hub-selection.service`
(a root oneshot, ordered after the volume mount and cloud-init's config stage,
with its message on the journal and the serial console) and gates the units
that depend on the choice: each requires and follows it and runs only when the
selector left the marker of the choice it implements under
`/run/ah-hub/selection/` (`ConditionPathExists=`). Gated: the internal CA and
its renewal timer, the ACME service and timer, PostgreSQL's units, the SQLite
snapshot service and timer, nginx, the first-boot token unit and the hub (which
also reads `hub.env` from there), plus the payload consumer and the
gateway-environment unit in the appliance. nginx reads its certificate from one
slot, `/run/ah-hub/tls/`, which `ah-hub-tls-slot.service` points at the selected
mode's files.

In `acme` mode `ah-hub-acme.service` runs `lego` (HTTP-01 only), started by
`ah-hub-acme.timer` 30 seconds after boot and an hour after each run, which is
also how a failed order is retried. The challenge is answered by nginx on port
80 from `/run/ah-hub/acme-challenge`; lego keeps its account and certificates
under `/var/lib/ah/acme/`. Until the first certificate exists nginx serves a
self-signed placeholder certificate, never the internal CA's. The ACME
directory is the module option
`services.agent-harbor.fleet-hub.acme.directoryUrl` (Let's Encrypt production by
default, pebble in the VM test); it is not a launcher key. A refused selection
leaves sshd and cloud-init running; the hub, nginx, the certificate and token
units and the payload consumer do not start, nothing listens on 80, 443 or
9443, and the message is `journalctl -u ah-hub-selection`. The build-time
PostgreSQL profile configuration is gone: PostgreSQL is the runtime choice
`AH_DATABASE_BACKEND=postgresql` of the one image.

The recorded choice survives reboots and edits of the launcher file. To change
it on purpose, stop the hub (`systemctl stop ah-fleet-hub`) and run
`ah server hub-select --reset` as root: it removes the record (it refuses while
the hub runs) and nothing else, and the next boot, or
`systemctl restart ah-hub-selection.service`, selects again from the launcher
file. Data of another database than the one requested still refuses the choice;
no database is migrated.

## Quick Start

### 1. Add to your NixOS configuration

```nix
# In your configuration.nix or flake.nix
{
  inputs.agent-harbor.url = "github:agent-harbor/agent-harbor";

  # ... in your NixOS configuration:
  imports = [
    agent-harbor.nixosModules.default
  ];
}
```

### 2. Basic single-user configuration (SQLite)

```nix
services.agent-harbor.access-point = {
  enable = true;
  settings = {
    port = 3000;
    databaseUrl = "/var/lib/agent-harbor/db.sqlite";
    deploymentMode = "single-user";

    execution = {
      allowedWorkspacePrefixes = [ "/tmp/" "/var/lib/agent-harbor/workspaces/" ];
      sandboxEnabled = true;
      fsSnapshotsEnabled = true;
    };
  };
};

# Optional: serve other machines. A single-user server binds a non-loopback
# address only with a credential: set settings.bindAddress = "0.0.0.0:3000",
# put AH_API_KEY (or AH_JWT_SECRET) in secretsFile, and open the port.
networking.firewall.allowedTCPPorts = [ 3000 ];
```

### 3. Production configuration (PostgreSQL + PgBouncer + Backups)

```nix
# Enable PostgreSQL with production features
services.agent-harbor.postgresql = {
  enable = true;

  database = {
    maxConnections = 200;
    sharedBuffers = "4GB";
    effectiveCacheSize = "12GB";
    workMem = "64MB";
    maintenanceWorkMem = "512MB";
  };

  # Connection pooling for better performance
  pgbouncer = {
    enable = true;
    poolMode = "transaction";
    maxClientConn = 1000;
    defaultPoolSize = 20;
  };

  # Automated backups with retention
  backup = {
    enable = true;
    retentionFull = 2;  # Keep 2 weekly full backups
    retentionDiff = 7;  # Keep 7 daily differential backups
  };

  # Prometheus monitoring
  monitoring = {
    enable = true;
    port = 9187;
  };
};

# Configure secrets with sops-nix
sops.secrets."agent-harbor/secrets" = {
  format = "dotenv";
  owner = "agent-harbor";
  group = "agent-harbor";
  mode = "0400";
};

# Enable access point service
services.agent-harbor.access-point = {
  enable = true;
  settings = {
    port = 3000;
    # Connect via PgBouncer for connection pooling
    databaseUrl = "postgresql://agent_harbor@/agent_harbor?host=/run/pgbouncer";
    deploymentMode = "multi-tenant";

    execution = {
      allowedWorkspacePrefixes = [ "/var/lib/agent-harbor/workspaces/" ];
      sandboxEnabled = true;
    };

    acp = {
      enable = true;
      port = 8081;
    };
  };

  secretsFile = config.sops.secrets."agent-harbor/secrets".path;
};

# Set up load balancer with TLS (recommended for production)
services.agent-harbor.load-balancer = {
  enable = true;
  domain = "api.example.com";

  # Multiple access point backends for load balancing
  backends = [
    { address = "127.0.0.1"; port = 3000; }
    { address = "127.0.0.1"; port = 3001; }
  ];

  # Health checks to remove unhealthy backends
  healthCheck = {
    enable = true;
    timeout = "2s";
    unhealthyThreshold = 3;
  };

  # Sticky sessions for SSE/WebSocket connections
  stickySession.enable = true;

  # Rate limiting at proxy level
  rateLimit = {
    enable = true;
    requestsPerSecond = 100;
    burst = 200;
  };

  # TLS with Let's Encrypt
  tls = {
    enable = true;
    acmeEmail = "admin@example.com";
    minVersion = "TLSv1.2";
  };

  # Security headers
  securityHeaders = {
    enable = true;
    hsts = true;
  };

  # Prometheus metrics
  monitoring = {
    enable = true;
    port = 9113;
  };
};
```

### 4. Secrets file format

Create a secrets file at `/etc/secrets/agent-harbor.env` (encrypted with sops):

```bash
AH_JWT_SECRET=your-secret-key-here
AH_API_KEY=your-api-key-here
```

The secrets file does not name the database: the server reads it from
`settings.databaseUrl` alone, and that value is also what decides the
default `deploymentMode`. The generated configuration lives in the
world-readable Nix store, so `settings.databaseUrl` carries no password:
connect over the Unix socket with peer authentication, as the example
above does.

## Configuration Options

### `services.agent-harbor.postgresql`

| Option                        | Type    | Default              | Description                          |
| ----------------------------- | ------- | -------------------- | ------------------------------------ |
| `enable`                      | bool    | false                | Enable the PostgreSQL service        |
| `package`                     | package | `pkgs.postgresql_16` | PostgreSQL package to use            |
| `database.name`               | string  | "agent_harbor"       | Database name                        |
| `database.user`               | string  | "agent-harbor"       | PostgreSQL user                      |
| `database.port`               | port    | 5432                 | PostgreSQL port                      |
| `database.maxConnections`     | int     | 200                  | Maximum connections                  |
| `database.sharedBuffers`      | string  | "4GB"                | Shared buffers (25% of RAM)          |
| `database.effectiveCacheSize` | string  | "12GB"               | Effective cache size (50-75% of RAM) |
| `database.workMem`            | string  | "64MB"               | Work memory per operation            |
| `database.maintenanceWorkMem` | string  | "512MB"              | Maintenance work memory              |
| `database.enableSSL`          | bool    | false                | Enable SSL/TLS                       |
| `database.sslCert`            | path    | null                 | SSL certificate path                 |
| `database.sslKey`             | path    | null                 | SSL private key path                 |

#### PgBouncer Options

| Option                      | Type | Default          | Description                                                             |
| --------------------------- | ---- | ---------------- | ----------------------------------------------------------------------- |
| `pgbouncer.enable`          | bool | false            | Enable PgBouncer connection pooling                                     |
| `pgbouncer.port`            | port | 6432             | PgBouncer port                                                          |
| `pgbouncer.poolMode`        | enum | "transaction"    | Pool mode (session/transaction/statement)                               |
| `pgbouncer.maxClientConn`   | int  | 1000             | Maximum client connections                                              |
| `pgbouncer.defaultPoolSize` | int  | 20               | Connections per database                                                |
| `pgbouncer.reservePoolSize` | int  | 5                | Reserved connections                                                    |
| `pgbouncer.peerClients`     | list | ["agent-harbor"] | OS accounts admitted by `peer` on the pool's socket, as `database.user` |

Each hop to the database is protected on its own. PgBouncer reaches
PostgreSQL over the local Unix socket. A client reaches PgBouncer over its
Unix socket or loopback, which `pgbouncer.listenAddress` (default
`127.0.0.1`) gives. A non-loopback `pgbouncer.listenAddress` requires client
TLS on the pool's own listener: a certificate and key for PgBouncer,
`client_tls_sslmode = require` or stricter, and `hostssl` rules with
`scram-sha-256` for the admitted networks in the pool's HBA file. The module
refuses a non-loopback listener without them; PostgreSQL's
`database.enableSSL` does not satisfy this, because it protects only
PostgreSQL's own listener. Remote clients connect with `sslmode=verify-full`.

#### PgBouncer authentication

🚧 ([gap](../../issues/2026-12-07-the-postgresql-modules-pgbouncer-admits-no-login-for-the-application-role.org))

PgBouncer authenticates a client by how it connects:

- **Unix socket: `peer`.** The pool's HBA file admits
  `local <database.name> <database.user> peer map=ah-pool`. Its ident file
  (`auth_ident_file`) maps each operating-system account in
  `pgbouncer.peerClients` to `database.user`. The default is the access point's
  service account, `agent-harbor`. `postgres` keeps `peer` for the admin
  console. No other role logs in over the socket.
- **TCP (loopback, or a non-loopback listener with TLS as above):
  `scram-sha-256`.** PgBouncer reads the role's SCRAM verifier from PostgreSQL
  with `auth_query`. It calls `pgbouncer.get_auth($1)`, a `SECURITY DEFINER`
  function, as `auth_user = pgbouncer_auth`. The function returns a verifier
  only for a role that has `LOGIN` and is neither a superuser nor
  `pgbouncer_auth`. A role with no password has no verifier, so it cannot log in
  over TCP.

The module provisions `pgbouncer_auth` and the function. `pgbouncer_auth` has
`LOGIN`, no password, and no privilege except `EXECUTE` on that function. The
same unit that ensures the application role creates both, idempotently, at
every start, so a configuration applied to an existing cluster gets them as a
fresh install does.

PgBouncer runs as its own operating-system account, `pgbouncer`, and reaches
PostgreSQL over the local socket. PostgreSQL's HBA admits that account by
`peer` through the ident map `ah-pgbouncer`, as `pgbouncer_auth` and as
`database.user`. A connection for a SCRAM client authenticates with the keys
of the client's own SCRAM exchange.

Passwords:

- `database.user` needs no password for local use. The module never sets one,
  and the README's production example (a socket URL with no password) logs in
  as installed.
- A role that logs in over TCP gets its password in PostgreSQL. Run `psql` as
  `postgres` and use `\password <role>`, so the plaintext never reaches the
  server log. `auth_query` reads the verifier at each login, so a new or
  rotated password works at the next login, with no PgBouncer reload. Server
  connections that are already open stay until `server_lifetime`.
- On an existing cluster, a role keeps the password it has. Socket clients do
  not use it; TCP clients may.

#### Backup Options

| Option                         | Type   | Default                 | Description                    |
| ------------------------------ | ------ | ----------------------- | ------------------------------ |
| `backup.enable`                | bool   | false                   | Enable pgBackRest backups      |
| `backup.repositoryPath`        | string | "/var/lib/pgbackrest"   | Backup repository path         |
| `backup.retentionFull`         | int    | 2                       | Full backups to retain         |
| `backup.retentionDiff`         | int    | 7                       | Differential backups to retain |
| `backup.schedule.full`         | string | "Sun 02:00"             | Full backup schedule           |
| `backup.schedule.differential` | string | "Mon-Sat 02:00"         | Differential backup schedule   |
| `backup.schedule.incremental`  | string | "_-_-\* 02,08,14,20:00" | Incremental backup schedule    |

With `backup.encryption.enable` (the default), the repository is
encrypted with the passphrase in `backup.encryption.passphraseFile`.
Every pgBackRest process that reads or writes the repository receives
it: the stanza, full, differential and incremental units, and the
`archive-push` that PostgreSQL's `archive_command` runs inside
`postgresql.service`, so archived WAL is encrypted like the backups and
point-in-time recovery reaches past the last backup. A restore needs
the same passphrase; keep a copy outside the host.

#### Monitoring Options

| Option                     | Type   | Default     | Description              |
| -------------------------- | ------ | ----------- | ------------------------ |
| `monitoring.enable`        | bool   | false       | Enable postgres_exporter |
| `monitoring.port`          | port   | 9187        | Metrics endpoint port    |
| `monitoring.listenAddress` | string | "127.0.0.1" | Metrics listen address   |

postgres_exporter reads the database over the local Unix socket, never
over TCP to another host.

#### Streaming Replication

With `replication.enable`, this instance is a streaming-replication primary
for the hosts in `replication.replicas`.

Replication carries the WAL of every tenant, so it runs only over TLS.
`replication.enable` requires `database.enableSSL`. The `pg_hba.conf` rule
for each replica is `hostssl replication <replicationUser> <address>
scram-sha-256`, and no `host` rule admits the `replication` pseudo-database.
`<address>` is the replica's `host` in `pg_hba.conf` form: an IPv4 address
with `/32`, an IPv6 address with `/128`, a CIDR as written, and a host name as
written, with no mask.
A replica connects with `sslmode=verify-full` against the CA that signed
`database.sslCert`, so it refuses a primary it cannot authenticate.

The replication role's password comes from `replication.passwordFile`, which
`replication.enable` requires. The setup unit fails when the file is missing,
unreadable or empty. It runs every statement with `psql -X -v ON_ERROR_STOP=1`
and passes the password as a psql variable (`ALTER ROLE ... PASSWORD :'pw'`),
never spliced into the SQL text. It reports success only after an
authenticated replication connection as the replication user
(`IDENTIFY_SYSTEM` over `replication=database`) succeeds.

Each listed replica has one physical replication slot, named after it, so a
replica's `name` is a valid slot name: lowercase letters, digits and
underscores, at most 63 characters (`replica_01`). Evaluation fails, naming
the replica, when it is not. The
list is the set of slots the module owns: the setup unit creates the slot of
every listed replica, records the names it created, and drops each recorded
slot whose replica has left the list. It never drops a slot it did not create.
A slot retains at most `replication.maxSlotWalKeepSize` of WAL
(`max_slot_wal_keep_size`, finite by default): a replica that falls further
behind loses its slot and is re-seeded, instead of filling the primary's
disk. The lag alerts fire well before that limit.

### `services.agent-harbor.access-point`

| Option                    | Type    | Default                           | Description                                      |
| ------------------------- | ------- | --------------------------------- | ------------------------------------------------ |
| `enable`                  | bool    | false                             | Enable the service                               |
| `package`                 | package | `pkgs.ah-rest-server`             | Package to use                                   |
| `settings.port`           | port    | 3000                              | HTTP port                                        |
| `settings.bindAddress`    | string  | null                              | Full bind address (overrides port)               |
| `settings.databaseUrl`    | string  | `/var/lib/agent-harbor/db.sqlite` | Database URL                                     |
| `settings.deploymentMode` | enum    | auto-detected                     | "single-user" or "multi-tenant"                  |
| `settings.enableCors`     | bool    | false                             | Enable CORS headers                              |
| `secretsFile`             | path    | null                              | Path to secrets file (required for multi-tenant) |
| `tls.enable`              | bool    | false                             | Enable TLS/ACME                                  |
| `tls.acmeHost`            | string  | null                              | Domain for ACME certificate                      |

### Execution Settings

| Option                                        | Type   | Default | Description                 |
| --------------------------------------------- | ------ | ------- | --------------------------- |
| `settings.execution.allowedWorkspacePrefixes` | list   | []      | Allowed workspace paths (1) |
| `settings.execution.defaultAgent`             | string | null    | Default agent name          |
| `settings.execution.defaultModel`             | string | null    | Default model name          |
| `settings.execution.sandboxEnabled`           | bool   | true    | Enable sandbox execution    |
| `settings.execution.fsSnapshotsEnabled`       | bool   | true    | Enable filesystem snapshots |

(1) A service-wide bound on where the server may create or open a
workspace, against accidental damage to the host. It names no tenant,
so it does not separate one tenant's workspaces from another's: every
tenant may name any path under any prefix. So in `multi-tenant` mode the
server runs no task on its own filesystem, tenants' work runs on their
executors, and the list bounds single-user deployments only (☐ planned)
([Hosted-Tenant-Isolation.md](../../specs/Hosted-Tenant-Isolation.md#the-servers-own-filesystem)).
_Design choice, 2026-12-23._

### ACP Gateway Settings

| Option                | Type | Default | Description                                                |
| --------------------- | ---- | ------- | ---------------------------------------------------------- |
| `settings.acp.enable` | bool | false   | Enable ACP gateway (needs `AH_API_KEY` or `AH_JWT_SECRET`) |
| `settings.acp.port`   | port | 8081    | ACP WebSocket port                                         |

### Rate Limiting

| Option                                 | Type | Default | Description                |
| -------------------------------------- | ---- | ------- | -------------------------- |
| `settings.rateLimit.requestsPerSecond` | int  | 1       | Requests per second per IP |
| `settings.rateLimit.burstSize`         | int  | 10      | Burst size                 |

### Inbound Email (agent mailboxes)

Renders the server's `[inbound-email]` section
([specs/Configuration.md](../../specs/Configuration.md#inbound-email-section);
setup guide:
[docs/operations/inbound-email-self-hosted.md](../../docs/operations/inbound-email-self-hosted.md)).
Nothing is rendered unless `settings.inboundEmail.enable` is true, so existing
deployments are unchanged. Unset (null) keys are omitted and keep the server's
defaults; ranges are enforced by the option types.

| Option                                           | Type             | Default | Rendered key                                 |
| ------------------------------------------------ | ---------------- | ------- | -------------------------------------------- |
| `settings.inboundEmail.enable`                   | bool             | false   | renders `[inbound-email]`                    |
| `settings.inboundEmail.mailDomain`               | string           | null    | `mail-domain`                                |
| `settings.inboundEmail.addressTemplate`          | string           | null    | `address-template`                           |
| `settings.inboundEmail.maxMessageBytes`          | int              | null    | `max-message-bytes` (65536 to 104857600)     |
| `settings.inboundEmail.signatureWindowSeconds`   | int              | null    | `signature-window-seconds` (30 to 3600)      |
| `settings.inboundEmail.adapterRequestsPerMinute` | int              | null    | `adapter-requests-per-minute` (1 to 1000000) |
| `settings.inboundEmail.imap`                     | null / submodule | null    | `[inbound-email.imap]` table                 |
| `settings.inboundEmail.imap.host` / `.username`  | string           | —       | `host` / `username` (required)               |
| `settings.inboundEmail.imap.port`                | int              | null    | `port` (1 to 65535)                          |
| `settings.inboundEmail.imap.tls`                 | bool             | null    | `tls`                                        |
| `settings.inboundEmail.imap.mailbox`             | string           | null    | `mailbox`                                    |
| `settings.inboundEmail.imap.recipientHeader`     | enum             | null    | `recipient-header`                           |
| `settings.inboundEmail.imap.pollIntervalSeconds` | int              | null    | `poll-interval-seconds` (5 to 3600)          |

The secrets are never configuration keys and never enter the Nix store. Each
`inboundEmailSecrets.*File` option names a runtime file (absolute, outside
`/nix/store`) holding the **raw value** of one variable (not a `NAME=value`
line). The unit loads the files with systemd `LoadCredential=` and a small
start wrapper exports them before it execs the server:

| Option                                            | Exported as                                  |
| ------------------------------------------------- | -------------------------------------------- |
| `inboundEmailSecrets.adapterKeysFile`             | `AH_INBOUND_EMAIL_KEYS`                      |
| `inboundEmailSecrets.revokedKeyIdsFile`           | `AH_INBOUND_EMAIL_REVOKED_KEY_IDS`           |
| `inboundEmailSecrets.loginMailKeyFile`            | `AH_INBOUND_LOGIN_MAIL_KEY`                  |
| `inboundEmailSecrets.imapPasswordFile`            | `AH_INBOUND_EMAIL_IMAP_PASSWORD`             |
| `inboundEmailSecrets.mailgunSigningKeyFile`       | `AH_INBOUND_EMAIL_MAILGUN_SIGNING_KEY`       |
| `inboundEmailSecrets.sendgridVerificationKeyFile` | `AH_INBOUND_EMAIL_SENDGRID_VERIFICATION_KEY` |
| `inboundEmailSecrets.postmarkBasicAuthFile`       | `AH_INBOUND_EMAIL_POSTMARK_BASIC_AUTH`       |

A deployment that already carries a variable in its serving EnvironmentFile
(`servingSecretsFile` on a real-hosted deployment, `secretsFile` otherwise; the
real-hosted preflight allowlists every `AH_INBOUND_*` name) lists it in
`inboundEmailSecrets.fromEnvironmentFile` instead. The module cannot read that
file; the declaration only satisfies the checks below.

Hosted note (agent-harbor/infra `services/agent-harbor/default.nix`): in its
`unified-hosted` access-point mode infra keeps this module's ExecStart and
rendered TOML and sets `servingSecretsFile` to its runtime-rendered serving
EnvironmentFile, so hosted enablement sets `settings.inboundEmail` here and
either adds the `AH_INBOUND_*` values to that rendered file (declaring them in
`fromEnvironmentFile`) or uses the `*File` options. Its other modes force
their own ExecStart with infra's own `ah-access-point.toml`, which bypasses
both the `[inbound-email]` section rendered here and the start wrapper that
exports `LoadCredential=` secrets; there the section must be added to infra's
TOML and the secrets delivered through `secretsFile` (`fromEnvironmentFile`).

Evaluation fails, rather than the service at start, when:

- `enable` is set without exactly one of `mailDomain` and `addressTemplate`;
- inbound options are set while `enable` is false;
- agent mailboxes are enabled on PostgreSQL (a `postgres*` `databaseUrl`, or
  any real-hosted deployment) without `AH_INBOUND_LOGIN_MAIL_KEY`
  (`loginMailKeyFile` or `fromEnvironmentFile`) — the server refuses to start
  without it there;
- `imap` is set without `AH_INBOUND_EMAIL_IMAP_PASSWORD`;
- a secret file is relative or in the Nix store, a variable is given both as a
  file and in `fromEnvironmentFile`, or `fromEnvironmentFile` is used without a
  serving EnvironmentFile.

```nix
services.agent-harbor.access-point = {
  settings.inboundEmail = {
    enable = true;
    mailDomain = "mail.example.com";   # or: addressTemplate = "agents+{slug}.{purpose}@example.com";
  };
  inboundEmailSecrets = {
    loginMailKeyFile = config.sops.secrets."agent-harbor/inbound-login-mail-key".path;
    adapterKeysFile = config.sops.secrets."agent-harbor/inbound-email-keys".path;
  };
};
```

### `services.agent-harbor.load-balancer`

| Option              | Type   | Default | Description                |
| ------------------- | ------ | ------- | -------------------------- |
| `enable`            | bool   | false   | Enable the load balancer   |
| `domain`            | string | -       | Domain name (required)     |
| `backends`          | list   | []      | Backend servers (required) |
| `clientMaxBodySize` | string | "10m"   | Maximum request body size  |

#### Backend Transport Options

🚧 (internal issue record)
The transports a backend may use are owned by
[Durable-Execution-State-and-HA.md §4](../../specs/Durable-Execution-State-and-HA.md)
("Load-balancer-to-replica transport"): loopback, mutual TLS, or a named
WireGuard network. The module enforces them with an assertion per backend.
A backend whose `address` is not loopback (`localhost`, `127.0.0.0/8`, `::1`)
is refused unless it sets `wireguardInterface` or `backendTls` is configured.
With `backendTls` the upstream is `https://`, and nginx sets
`proxy_ssl_verify on`, `proxy_ssl_trusted_certificate`,
`proxy_ssl_certificate`, `proxy_ssl_certificate_key`, `proxy_ssl_name`,
`proxy_ssl_server_name on` and `proxy_ssl_protocols TLSv1.3`
(<https://nginx.org/en/docs/http/ngx_http_proxy_module.html#proxy_ssl_verify>).
The key reaches nginx as a systemd credential, as the custom certificate's
key does.

| Option                          | Type        | Default | Description                                                                                                                         |
| ------------------------------- | ----------- | ------- | ----------------------------------------------------------------------------------------------------------------------------------- |
| `backends.*.serverName`         | string      | address | Name the backend's certificate must carry (mutual TLS)                                                                              |
| `backends.*.wireguardInterface` | null/string | null    | A `networking.wireguard.interfaces` name on this host; the address must lie within a peer's `allowedIPs`, and the hop is plain HTTP |
| `backendTls.caFile`             | null/path   | null    | The deployment's backend CA (PEM); the replica certificates are verified against it only                                            |
| `backendTls.clientCertFile`     | null/path   | null    | The load balancer's client certificate, issued by that CA                                                                           |
| `backendTls.clientKeyFile`      | null/path   | null    | Its key                                                                                                                             |

`backendTls` is configured when all three files are set; setting only some
of them is refused. nginx proxies the one upstream with one scheme, so the
backends are either all on mutual TLS or all plain (loopback or WireGuard):
a list that mixes the two is refused.

#### Health Check Options

| Option                           | Type   | Default   | Description                       |
| -------------------------------- | ------ | --------- | --------------------------------- |
| `healthCheck.enable`             | bool   | true      | Enable health checks              |
| `healthCheck.timeout`            | string | "2s"      | Fail timeout (time before retry)  |
| `healthCheck.unhealthyThreshold` | int    | 3         | Failures before marking unhealthy |
| `healthCheck.path`               | string | "/health" | Health check endpoint path        |

#### Sticky Session Options

| Option                     | Type   | Default      | Description                      |
| -------------------------- | ------ | ------------ | -------------------------------- |
| `stickySession.enable`     | bool   | true         | Enable sticky sessions (ip_hash) |
| `stickySession.cookieName` | string | "ah_backend" | Cookie name (for future use)     |
| `stickySession.ttl`        | int    | 3600         | Cookie TTL in seconds            |

#### Rate Limiting Options

| Option                        | Type   | Default              | Description                |
| ----------------------------- | ------ | -------------------- | -------------------------- |
| `rateLimit.enable`            | bool   | true                 | Enable rate limiting       |
| `rateLimit.requestsPerSecond` | int    | 100                  | Requests per second per IP |
| `rateLimit.burst`             | int    | 200                  | Burst size                 |
| `rateLimit.zoneName`          | string | "agent_harbor_limit" | Rate limit zone name       |
| `rateLimit.zoneSize`          | string | "10m"                | Rate limit zone size       |

#### TLS Options

| Option           | Type   | Default        | Description                                       |
| ---------------- | ------ | -------------- | ------------------------------------------------- |
| `tls.enable`     | bool   | true           | Enable TLS/HTTPS                                  |
| `tls.acmeEmail`  | string | null           | Email for Let's Encrypt (required if TLS enabled) |
| `tls.minVersion` | enum   | "TLSv1.2"      | Minimum TLS version (TLSv1.2 or TLSv1.3)          |
| `tls.ciphers`    | string | strong-default | TLS cipher suite configuration                    |

#### Security Header Options

| Option                                | Type   | Default  | Description                   |
| ------------------------------------- | ------ | -------- | ----------------------------- |
| `securityHeaders.enable`              | bool   | true     | Enable security headers       |
| `securityHeaders.hsts`                | bool   | true     | Enable HSTS header            |
| `securityHeaders.hstsMaxAge`          | int    | 31536000 | HSTS max-age (1 year)         |
| `securityHeaders.xFrameOptions`       | string | "DENY"   | X-Frame-Options value         |
| `securityHeaders.xContentTypeOptions` | bool   | true     | Enable X-Content-Type-Options |
| `securityHeaders.xXssProtection`      | bool   | true     | Enable X-XSS-Protection       |

The load balancer sets no `Content-Security-Policy` on a proxied response, and
no `X-Content-Security-Policy`, which current browsers do not enforce. The hub sets each
route's policy itself (`crates/ah-rest-server/src/webui_assets.rs`, the badge,
feedback and handoff-view handlers), and a browser enforces every policy a
response carries, so a second one at the proxy would block what the route's
own policy allows, such as the WebUI's inline hydration script.

#### Monitoring Options

| Option                     | Type   | Default     | Description                      |
| -------------------------- | ------ | ----------- | -------------------------------- |
| `monitoring.enable`        | bool   | true        | Enable nginx-prometheus-exporter |
| `monitoring.port`          | port   | 9113        | Metrics endpoint port            |
| `monitoring.listenAddress` | string | "127.0.0.1" | Metrics listen address           |

### `services.agent-harbor.observability`

The observability stack (Prometheus, Alertmanager, Grafana, Loki, Promtail and
Tempo) holds every tenant's metrics, logs and traces, and Loki, Tempo,
Prometheus and Alertmanager have no authentication of their own. So every
listener the module starts binds `127.0.0.1` unless the operator sets that
component's listen address: Prometheus, Alertmanager, Grafana, Loki's HTTP and
gRPC ports, Promtail, and Tempo's HTTP port and each trace receiver it enables.
The firewall is not the boundary. A component bound to another address is
exposed on purpose, and its operator puts authentication and TLS in front of
it. The stack is the operator's: no tenant is given access to Grafana or to
a store behind it, because a tenant filter in a dashboard query is
presentation, not access control, and whoever can query a datasource reads
every tenant's data. The module's VM test asserts that no listener of the stack is bound to a
non-loopback address in the default configuration.

The module's dashboards and alert rules read the hub's request families,
`ah_hub_http_requests_total{method,route,status_class}` and
`ah_hub_http_request_duration_seconds` (`crates/ah-rest-server/src/perf.rs`).
Every query aggregates explicitly; a legend never stands in for it. A ratio
sums its numerator and its denominator over the same labels
(`sum(rate(ah_hub_http_requests_total{status_class="5xx"}[5m])) / sum(rate(ah_hub_http_requests_total[5m]))`),
so over no traffic it returns no series and its alert does not fire. A quantile
sums its buckets by `le` before `histogram_quantile`. The VM test evaluates the
error-rate rule over one `5xx` response in 1000 and asserts 0.001.

## Security Considerations

### Single-User Mode

- No JWT authentication required for default tenant
- All requests scoped to tenant zero
- Suitable for personal/development use
- Should not be exposed to public internet

### Multi-Tenant Mode

- Requires JWT authentication for all endpoints
- Tenant ID extracted from JWT claims
- Must configure `secretsFile` with `AH_JWT_SECRET`
- Runs tenants' work on their executors, never on the server's own
  filesystem (☐ planned; see note (1) under the execution settings)
- Recommended for production deployments

### Hardening

The service runs with extensive systemd security hardening:

- DynamicUser disabled (uses dedicated service user)
- NoNewPrivileges enabled
- ProtectSystem=strict
- Private /tmp and /dev
- Restricted system calls
- No capabilities
- Read-only root filesystem (except state directory)

## PostgreSQL Backup and Recovery

### Backup Types

The module configures three types of backups:

- **Full backup**: Complete database backup (weekly on Sunday)
- **Differential backup**: Changes since last full backup (daily Mon-Sat)
- **Incremental backup**: Changes since last backup (every 6 hours)

### Recovery Procedures

#### Point-in-Time Recovery (PITR)

Restore database to a specific timestamp:

```bash
# Stop PostgreSQL service
sudo systemctl stop postgresql.service

# Restore to specific point in time
sudo -u postgres pgbackrest --stanza=agent-harbor --delta \
  --type=time --target="2026-02-09 12:30:00" restore

# Start PostgreSQL
sudo systemctl start postgresql.service
```

#### Latest Backup Restore

Restore from the most recent backup:

```bash
# Stop PostgreSQL
sudo systemctl stop postgresql.service

# Restore latest backup
sudo -u postgres pgbackrest --stanza=agent-harbor --delta restore

# Start PostgreSQL
sudo systemctl start postgresql.service
```

#### Verify Backup Integrity

Check backup status and history:

```bash
# Show backup information
sudo -u postgres pgbackrest --stanza=agent-harbor info

# Verify backup can be restored (without actually restoring)
sudo -u postgres pgbackrest --stanza=agent-harbor check
```

#### Manual Backup

Trigger a manual backup:

```bash
# Full backup
sudo -u postgres pgbackrest --stanza=agent-harbor --type=full backup

# Differential backup
sudo -u postgres pgbackrest --stanza=agent-harbor --type=diff backup

# Incremental backup
sudo -u postgres pgbackrest --stanza=agent-harbor --type=incr backup
```

### Monitoring Backups

Check backup timers:

```bash
# List backup timers
systemctl list-timers | grep pgbackrest

# Check specific timer status
systemctl status pgbackrest-full.timer
systemctl status pgbackrest-diff.timer
systemctl status pgbackrest-incr.timer
```

View backup logs:

```bash
# View backup service logs
journalctl -u pgbackrest-full.service
journalctl -u pgbackrest-diff.service
journalctl -u pgbackrest-incr.service
```

## Testing

### NixOS VM Test - PostgreSQL Module

Run the PostgreSQL module test:

```bash
# Build the test
nix build .#checks.x86_64-linux.ah-postgresql-test

# Run interactively
nix run .#checks.x86_64-linux.ah-postgresql-test.driverInteractive
```

The PostgreSQL test verifies:

- PostgreSQL installation and configuration
- Database and user creation
- Schema migrations
- Production performance settings
- PgBouncer connection pooling
- pgBackRest automated backups
- postgres_exporter monitoring
- SSL/TLS configuration
- WAL archiving and PITR support
- Data persistence across restarts

### NixOS VM Test - Access Point Module

Run the access point module test:

```bash
# Build the test
nix build .#checks.x86_64-linux.ah-access-point-test

# Run interactively
nix run .#checks.x86_64-linux.ah-access-point-test.driverInteractive
```

The access point test verifies:

- Service starts in both single-user and multi-tenant modes
- Database files are created correctly
- Health check endpoints respond
- JWT authentication is enforced in multi-tenant mode
- PostgreSQL backend works correctly
- PostgreSQL 16's administrator-owned pgcrypto foundation stays separate from
  the restricted application login that creates the product delivery worker;
  the VM requires its exact inert creator edge and only one worker-parent edge
- ACP gateway is accessible when enabled

### Evaluation Test - Access Point Inbound Email Options

```bash
nix build .#checks.x86_64-linux.ah-access-point-inbound-email-eval-test
```

Evaluates the module (no VM, a stub server binary) and checks that the
`[inbound-email]` section is absent by default, that `mailDomain` and
`addressTemplate` (with the API limits and the IMAP table) render with the
server's kebab-case keys, the evaluation-time refusals listed above, and that
no secret value or path reaches the rendered TOML or the start wrapper while the
wrapper exports each credential file as its variable.

### Evaluation Test - Breakage Ingestion Service Module

```bash
nix build .#checks.x86_64-linux.ah-breakage-ingest-eval-test
# without a Linux builder, evaluate its findings (empty output passes):
nix eval --raw .#checks.x86_64-linux.ah-breakage-ingest-eval-test.EVAL_PROBLEMS
```

Evaluates `ah-breakage-ingest.nix` (no VM, a stub binary) and checks that the
four units (`migrate`, `serve-ingest`, `serve-triage`, the hourly `retention`)
run as four distinct users, that the ingest unit holds no JWT secret, triage
login or shared secrets file, that each unit's database URL names its own role
over the UNIX socket with peer authentication (or its own EnvironmentFile with
an external database), that the public ingest origin's access log records no
client address, forwarded-for header or query string and routes only the three
ingest routes, that the internal operator origin binds internal addresses only
and never routes `/metrics`, and the evaluation-time refusals.

### NixOS VM Test - Load Balancer Module

Run the load balancer module test:

```bash
# Build the test
nix build .#checks.x86_64-linux.ah-load-balancer-test

# Run interactively
nix run .#checks.x86_64-linux.ah-load-balancer-test.driverInteractive
```

The load balancer test verifies:

- nginx installation and configuration
- Load balancing across multiple backends
- Health checks remove unhealthy backends
- Sticky sessions (ip_hash) for stateful connections
- TLS termination with self-signed certificates
- TLS 1.2+ only (older versions rejected)
- HTTP to HTTPS redirect
- Security headers (HSTS, X-Frame-Options, etc.)
- Rate limiting configuration
- Prometheus metrics via nginx-prometheus-exporter
- WebSocket/SSE proxy configuration
- Backend connection keepalive

### Manual Testing

Start the service:

```bash
sudo systemctl start agent-harbor-access-point.service
```

Check status:

```bash
sudo systemctl status agent-harbor-access-point.service
```

View logs:

```bash
sudo journalctl -u agent-harbor-access-point.service -f
```

Test health endpoint:

```bash
curl http://localhost:3000/healthz
```

## Building the Package

Build the ah-rest-server binary:

```bash
nix build .#ah-rest-server
```

Run directly:

```bash
nix run .#ah-rest-server -- --help
```

## Deployment Examples

### Single Server Deployment

```nix
{
  services.agent-harbor.access-point = {
    enable = true;
    settings = {
      port = 3000;
      deploymentMode = "multi-tenant";
      execution.allowedWorkspacePrefixes = [ "/var/lib/agent-harbor/workspaces/" ];
    };
    secretsFile = config.sops.secrets."agent-harbor/secrets".path;
  };

  # Automatic workspace cleanup
  systemd.tmpfiles.rules = [
    "d /var/lib/agent-harbor/workspaces 0750 agent-harbor agent-harbor - -"
    "Z /var/lib/agent-harbor/workspaces 0750 agent-harbor agent-harbor - -"
  ];
}
```

### With Monitoring

```nix
{
  services.agent-harbor.access-point.enable = true;

  # Prometheus metrics (if implemented)
  services.prometheus.scrapeConfigs = [{
    job_name = "agent-harbor";
    static_configs = [{
      targets = [ "localhost:3000" ];
    }];
  }];
}
```

## Troubleshooting

### Service won't start

Check logs:

```bash
sudo journalctl -u agent-harbor-access-point.service -n 100
```

Verify configuration:

```bash
nix eval .#nixosConfigurations.yourhost.config.services.agent-harbor.access-point
```

### Database connection errors

Check database permissions:

```bash
ls -la /var/lib/agent-harbor/
sudo -u agent-harbor psql -d agent_harbor -c '\dt'
```

### JWT authentication errors

Verify secrets file is loaded:

```bash
sudo systemctl show agent-harbor-access-point.service --property=EnvironmentFile
```

Check if secret is accessible:

```bash
sudo -u agent-harbor cat /path/to/secrets/file
```

## References

- [Multi-Tenant Access Point Specification](../../../specs/Multi-Tenant-Access-Point.status.org)
- [Database Schema Documentation](../../../specs/Proposed-Database-Schema.md)
- [Agent Harbor Documentation](../../../README.md)
- [NixOS Module Options](https://search.nixos.org/options)

## Contributing

When modifying the NixOS module:

1. Update the module code in `ah-access-point.nix`
2. Add/update tests in `tests/ah-access-point-test.nix`
3. Update this README with new options/examples
4. Run the VM test to verify changes
5. Test deployment on a real NixOS system

## License

Copyright 2025 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
