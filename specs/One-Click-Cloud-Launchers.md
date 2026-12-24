---
title: 1-Click Cloud Launchers & IaC Modules (Self-Hosted OSS Edition)
status: Draft
last_updated: 2026-11-24
---

# 1-Click Cloud Launchers & IaC Modules (Self-Hosted OSS Edition)

## Summary

This specification defines pre-baked cloud appliance images, 1-click marketplace/console launch
stacks, and reusable Infrastructure-as-Code (Terraform / OpenTofu, CloudFormation, ARM/Bicep,
OCI Resource Manager, and Cloud-Init) modules for deploying the **self-hosted Agent Harbor OSS
edition** for a single organization or individual fleet owner.

While [`Self-Hosted-Fleet.md`](Self-Hosted-Fleet.md) defines how a self-hosted OSS fleet hub
authenticates (`ah login --server`), maintains a durable SVID CA identity, places sessions on
enrolled executors, and relays blind-vault credentials, operators previously had to assemble a
NixOS or systemd host, attach persistent storage, configure TLS, and wire initial API keys by
hand. This specification closes that deployment gap across six cloud providers:

1. **Amazon Web Services (AWS)** — Public AMIs (`x86_64` and `arm64`) + 1-Click CloudFormation
   Quick-Create Stack + Terraform module.
2. **Google Cloud Platform (GCP)** — Public GCE image family + Cloud Shell "Open in" button or
   Infrastructure Manager (replacing Deployment Manager, § 2 below) + Terraform module.
3. **Microsoft Azure** — Azure Community Gallery image + "Deploy to Azure" ARM / Bicep template +
   Terraform module.
4. **Hetzner Cloud** — `hcloud` 1-click Cloud-Init bundle + CLI one-liner + Terraform module.
5. **DigitalOcean** — DigitalOcean 1-Click Droplet image + doctl / Terraform module.
6. **Oracle Cloud Infrastructure (OCI)** — "Deploy to Oracle Cloud" OCI Resource Manager Stack
   (supporting both standard shapes and Ampere A1 `arm64` Always Free / low-cost shapes) +
   Terraform module.

---

## Goals

- Enable any developer or single organization to launch a production-hardened self-hosted Agent
  Harbor OSS fleet hub in under 3 minutes via a 1-click browser button or a 10-line Terraform
  module.
- Separate the immutable OS root filesystem from a dedicated persistent data volume mounted at
  `/var/lib/ah` so appliance upgrades replace the boot image without touching the database, SVID
  CA keys, blind vault blobs, or `.ahr` session recordings.
- Provide zero-touch HTTPS via automatic ACME (Let's Encrypt, HTTP-01 only) when a DNS
  domain is supplied, and automatic internal CA generation with SHA-256 certificate fingerprint
  pinning when launched on a raw public IP or private tailnet (Tailscale / NetBird / WireGuard).
- Replace manual API-key file editing over SSH with a single-use initial admin bootstrap token
  (`ah server bootstrap-token`) that `ah login --server <url> --bootstrap-token <token>` redeems
  once to mint the owner's durable credential and register the hub in `~/.config/agent-harbor/config.toml`.

## Non-Goals

- Multi-tenant commercial SaaS billing, Stripe metering, or cross-organization RLS hosting
  (those belong exclusively to the hosted platform in `platform/`).
- Managing dynamic ephemeral VM worker pools inside the hub launcher templates themselves (cloud
  worker execution uses the existing `ah-cloud-vm` adapter protocol defined in
  [`Cloud-VM-Adapter-Protocol.md`](Cloud-VM-Adapter-Protocol.md) once the hub is running).

---

## Appliance Architecture & Persistent Volume Layout

Every cloud image and 1-click stack provisions two storage volumes:

1. **Root OS Volume (`/`, 20 GiB)**:
   Immutable or replaceable NixOS appliance closure built from `nix/nixos-modules/ah-fleet-hub.nix`,
   `nix/nixos-modules/ah-load-balancer.nix`, and `nix/nixos-modules/ah-postgresql.nix` (or the
   equivalent Ubuntu LTS + `.deb` systemd appliance for cloud marketplaces that mandate Debian/Ubuntu
   base images).
2. **Persistent Data Volume (`/var/lib/ah`, default 100 GiB, extensible online)**:
   Formatted with `ext4` (`label = ah-data`) on first attachment and mounted at `/var/lib/ah`
   with `nosuid,nodev` before any Agent Harbor systemd unit starts
   (`RequiresMountsFor=/var/lib/ah`).

### Directory Hierarchy on `/var/lib/ah`

```
/var/lib/ah/
├── config/                  (0700, ah:ah)
│   └── hub.toml             # Operator overrides (domain, storage quotas, retention)
├── identity/                (0700, ah:ah)
│   ├── ca.crt               # Durable SVID CA certificate (--server-ca-cert)
│   ├── ca.key               # Durable SVID CA private key (--server-ca-key, 0600)
│   ├── token.key            # Durable HS256 JWT/recording signing key (--server-token-key, 0600)
│   └── tls-internal/        # Auto-generated TLS leaf + CA when running without a public domain
├── bootstrap/               (0700, ah:ah)
│   ├── bootstrap-token.hash # SHA-256 verifier of the unredeemed initial bootstrap secret
│   └── redeemed.marker      # Written atomically when initial admin claims the server
├── api-keys/                (0700, ah:ah)
│   └── owner.hash           # SHA-256 verifier of the owner's durable API key (minted at redemption)
├── db/                      (0700, ah:ah)
│   ├── daemon.sqlite        # Default single-org SQLite WAL database
│   ├── daemon.sqlite-wal
│   └── backups/             # Hourly zstd-compressed online SQLite snapshots (sqlite only)
├── postgresql/              (0700, postgres:postgres)
│   ├── 16/                  # Populated when database_backend = "postgresql" is selected
│   └── pgbackrest/          # The pgBackRest repository (postgresql only; § Backups of the PostgreSQL profile)
├── recordings/              (0750, ah:ah)
│   └── <session-id>/        # Uploaded events.ahr session archives & snapshot indexes
│       └── events.ahr
├── vault/                   (0700, ah:ah)
│   └── blobs/               # Blind-vault E2EE credential ciphertext blobs (Self-Hosted-Fleet.md §3.7)
└── acme/                    (0700, nginx/caddy)
    └── certificates/        # Let's Encrypt ACME account keys and issued certificates
```

### Database Profile Selection (`sqlite` vs `postgresql`)

- **`sqlite` (Default for 1–10 executors, ≥ 2 vCPU / 4 GiB RAM)**:
  Uses `/var/lib/ah/db/daemon.sqlite` in `WAL` mode and automated hourly `VACUUM INTO` + `zstd`
  snapshots under `/var/lib/ah/db/backups/` (`ah-hub-sqlite-backup.timer`; the newest 48 are kept,
  `services.agent-harbor.fleet-hub.database.sqlite.backup.keep`). _Amended 2026-11-14:_ the
  durability level is `synchronous = FULL`, as `ah-local-db` sets it for every daemon database
  (`crates/ah-local-db/src/connection.rs`, which explains why `NORMAL` can lose a committed
  transaction on power loss); this spec previously said `NORMAL`.
- **`postgresql` (Recommended for single-org teams with 10–250 executors, ≥ 4 vCPU / 8 GiB RAM)**:
  _(Amended 2026-11-26, decision K: the 8 GiB is enforced at boot, § Runtime Selection §6.)_
  Enables `services.agent-harbor.postgresql` (`nix/nixos-modules/ah-postgresql.nix`) storing
  PostgreSQL 16 data under `/var/lib/ah/postgresql/16/` with PgBouncer transaction pooling and
  `pgBackRest` backups (§ Backups of the PostgreSQL profile). PostgreSQL is reachable only over its local socket, so the appliance
  defaults `database.enableSSL` to `false` (_amended 2026-11-14_; the module's own default of
  `true` cannot evaluate without a certificate, and an operator who exposes PostgreSQL sets it back
  with certificate paths). The units are ordered after the volume
  (`RequiresMountsFor=/var/lib/ah`) and the hub starts after PostgreSQL.
  _Amended 2026-11-15 (operator decision):_ with `database.backend =
"postgresql"` the hub's own state lives in that PostgreSQL, through the explicitly selected
  **single-owner PostgreSQL** deployment mode described below. (The 2026-11-14 text said the hub's
  state stayed on SQLite pending this decision.)

_Amended 2026-11-21 (M6; decision A):_ on the appliance image the choice between these two profiles
is made at boot from `AH_DATABASE_BACKEND` in `/etc/ah/hub-launcher.env` (absent means `sqlite`),
not at image build time, and one image serves both; an operator's own NixOS configuration still sets
`database.backend` as before. The rules, including what a volume that already holds the other
database's data does, are in § Runtime Selection of TLS Mode and Database (Appliance Image) §2.

#### Backups of the PostgreSQL profile

_Added 2026-11-26 (M6; J, approved 2026-11-26 by operator; the earlier text only
said that "pgBackRest keeps the backups"). The encryption choice below is approved 2026-11-27 by
operator._ In PostgreSQL mode, and only then (the units
are gated on the `db-postgresql` selection marker, so in SQLite mode none of them exists as a running
unit and `postgresql/pgbackrest/` is never created), the appliance keeps its backups with
[pgBackRest](https://pgbackrest.org/):

- **Repository.** `/var/lib/ah/postgresql/pgbackrest/` on the data volume (`0700`,
  `postgres:postgres`), next to the cluster (`postgresql/16/`). It therefore follows a retained
  volume. It is seen by the units through the same bind view as the cluster
  (`/run/ah-postgresql/pgbackrest`) because the volume's root is the hub account's private
  directory. A backup on the same volume does not protect against losing the volume; copying the
  repository elsewhere is the operator's job and is not built.
- **WAL archiving.** `archive_mode = on`; every WAL segment is pushed to the repository
  (`archive-push`), so a restore can replay to the end of the archive.
- **Schedule and retention** (the module's defaults, `services.agent-harbor.postgresql.backup`):
  a full backup on Sunday 02:00, a differential one Monday to Saturday 02:00, an incremental one at
  02:00, 08:00, 14:00 and 20:00 (`pgbackrest-full|diff|incr.timer`, `Persistent`); two full and
  seven differential backups are kept, and pgBackRest expires the WAL of the backups it expires.
  `pgbackrest-stanza-create.service` creates the stanza `agent-harbor` once PostgreSQL runs and
  checks that archiving reaches the repository.
- **Encryption.** The repository is not encrypted by pgBackRest (the module's option is set to
  `false` on the appliance): an appliance has no operator-held secret at first boot, and a
  passphrase stored beside the repository on the same volume would add nothing. At-rest protection
  is the cloud volume's. An operator who wants it sets the module's `backup.encryption` options. Revisit when a
  copy-off-volume feature is specified.
- **Restore.** `sudo ah-hub-pgbackrest <pgbackrest arguments>` runs pgBackRest as `postgres` in the
  view of the volume the units use. `sudo ah-hub-pgbackrest --stanza=agent-harbor info` lists the
  backups. To inspect a backup without touching the live cluster, restore into a fresh directory
  with `--pg1-path=/run/ah-postgresql/<new-directory> restore` and start a second server on it. To
  replace the live cluster: stop `ah-fleet-hub.service` and `postgresql.service`, run
  `sudo ah-hub-pgbackrest --stanza=agent-harbor --delta restore` (add `--type=time
--target='<timestamp>'` for point-in-time recovery), then start PostgreSQL and the hub. The
  VM test restores a backup, with WAL written after it, into a fresh directory and a second
  server and checks the data.

#### Single-owner PostgreSQL mode

The OSS hub is one owner's hub. Before this mode, `ah server start` accepted a PostgreSQL URL only
as the shared fleet-gateway database (`--db-url`, `AH_GATEWAY_DATABASE_URL`); on the REST server a
PostgreSQL `database_path` meant the hosted multi-tenant plane (`DeploymentMode::from_database_url`
makes it `MultiTenant`: JWT required, row-level-security pools). Single-owner PostgreSQL mode is the
third combination: **the single-owner hub's own database, on PostgreSQL.**

- **Selection is explicit and never inferred.** The mode is selected by one setting of the hub's
  configuration, the environment variable `AH_HUB_POSTGRES_URL` of `ah server start` (specified in
  [`CLI/server.md`](CLI/server.md#ah-server-start)), whose value is the hub database's PostgreSQL
  URL. No PostgreSQL URL anywhere else selects it: `DeploymentMode::from_database_url` is
  unchanged (a PostgreSQL URL still means `MultiTenant`), the daemon's database path
  (`AH_DAEMON_DB_PATH`, `--db-path`) always names a file, and `--db-url` stays the gateway
  database. A deployment that does not set `AH_HUB_POSTGRES_URL` behaves exactly as before.
- **Auth model: the owner principal.** In this mode the REST server runs with the single-user
  semantics of the SQLite hub: one owner, every request scoped to the default tenant, no JWT
  tenancy and no `org_id` claims, and no row-level security. Callers authenticate as they do
  against the SQLite hub: the shared API key, the named per-client keys and the owner key minted by
  the bootstrap-token redemption, with the session an `ah login` exchange mints
  (`POST /api/v1/auth/bootstrap-token/redeem`, [`CLI/login.md`](CLI/login.md)). The database
  connection's own role is the owner of every table; it is the only database principal, and no
  hosted `ah_request` / `ah_worker` / `ah_jit` roles exist.
- **The database never carries the hosted security layer.** Opening refuses, before changing
  anything, a database that has the `ah_security` schema or any row-level-security policy in its
  current schema: serving such a database without an org context would see no rows, and as the
  table owner would bypass isolation the hosted plane relies on. The hub needs an empty database of
  its own.
- **Migrations.** Every start migrates the database to the current schema with the PostgreSQL
  migration set, serialized by SQLx's PostgreSQL advisory lock (a start against a current database
  changes nothing), by the same `ah-local-db` runner the SQLite hub uses, with the same rule for a
  legacy generation ([`docs/Database-Migrations.md`](../docs/Database-Migrations.md)). The hub's
  database role therefore needs the right to create tables in its own database, which it has as the
  database's owner.
- **What lives in PostgreSQL.** Everything the hub stores through `ah-local-db` in `daemon.sqlite`
  on the SQLite hub: the REST server's own database and every store the daemon opens on its own
  database (the executor lease, presence and gateway stores, the shard coordinator, the command
  worker, the reconcilers, the pre-warm pool), and the fleet QUIC service's durable state
  (`executor_gateways`, `issued_svids`, which share `--db-path`'s file on the SQLite hub). Each
  opens the same database. With the mode selected, `--db-path` therefore no longer names a
  database; it only locates the directory of the files below, and `--db-url` (the shared
  fleet-gateway database of a different deployment) is refused beside it.
- **What stays on the volume.** The files beside the database (`webui-password.json`, the passkey
  and step-up factor files, the connector proposal directory), the bootstrap and owner-key state
  (`bootstrap/`, `api-keys/`), the identity, recordings and the vault. They are not database
  content on the SQLite hub either.
- **Failure behaviour.** The hub does not start, and does not fall back to SQLite, when: the
  setting is set but empty or not a `postgres://` / `postgresql://` URL; the database cannot be
  reached or authenticated to; the database carries the hosted security layer; or the migration
  fails. Each failure is a startup error that names the cause, with any password in the URL
  masked. A connection lost while serving fails the requests that need it, and the pool
  reconnects when PostgreSQL returns; `ah-fleet-hub.service` is ordered after PostgreSQL, so the
  usual cause of a failed start (PostgreSQL not up yet) is not a race.
- **How the NixOS module selects it.** With `database.backend = "postgresql"` the hub unit sets
  `AH_HUB_POSTGRES_URL` to `postgresql:///<name>?host=/run/postgresql&port=<port>&user=<user>`, where
  `<user>` is the hub's account (`ah` on the volume appliance) and `<name>` is a database of the
  same name. The module sets `services.agent-harbor.postgresql.database.{name,user}` to that
  account so `ensureDatabases` / `ensureUsers` create the role as the database's owner, and adds
  that role to `services.agent-harbor.postgresql.database.peerAuthUsers`, which makes
  `ah-postgresql.nix` authenticate it with `peer` over the local socket: the connection needs no
  password, and no secret exists to leak. The volume's root stays the hub account's private `0700` directory, which `postgres` cannot traverse, so PostgreSQL's unit bind-mounts `/var/lib/ah/postgresql` at `/run/ah-postgresql` in its own mount namespace and keeps its cluster there (`database.dataDir = /run/ah-postgresql/16`); `ah-hub-postgres-dir.service` creates the directories after the mount, because tmpfiles rules run before a late-attaching volume is mounted. PostgreSQL's data stays under `/var/lib/ah/postgresql/16/`
  and nothing listens on TCP for the hub. An operator who sets `database.backend = "postgresql"`
  and also overrides `AH_HUB_POSTGRES_URL` through `environment` (a remote PostgreSQL, a password
  in a file-backed URL) is on their own for that connection; the mode and its checks are the same.

**Where each store lives in this mode** (operator decisions 2026-11-17; `approval: approved 2026-11-17` in the milestone's Spec Changes):

- **The notification-routing store and the notification inbox are in the hub's
  PostgreSQL.** They are hub state: what the hub routes, what it told its owner and
  what the owner answered. The routing configuration behind
  `/api/v1/notification-routes` (the `notification_routes` table; the resolver reads
  it too) and the inbox tables behind `/api/v1/notifications` (`notifications` and
  `notification_deliveries`) are tables of the single-owner PostgreSQL database,
  split out of the agent-notification queue's SQLite file. The route and inbox
  endpoints answer as they do on SQLite instead of `503`, every query keeps the
  mandatory `org_id` predicate, and the SQLite copies of these three tables are
  never read or written (they remain in the per-host file only because its
  genesis migration creates them, empty). The crate that owns the tables
  (`ah-notification-routing`) creates and validates them itself on every start
  (`pg-migrations/`, under a PostgreSQL advisory lock, refusing a table that lost
  a column), so the hosted multi-tenant schema and its tenant-isolation
  classification are unchanged. A hub that cannot create them stops the start; it
  never falls back to SQLite. Nothing flows from the per-host queue into the hub
  inbox: the router writes the inbox itself when a notification is published, and
  the agent-session sink writes the queue as one of that notification's
  deliveries.
- **Per-host daemon state stays on local SQLite, by design.** The
  agent-notification queue writer (`agent_session_events` and its reader cursors),
  the recorder's own database and the account-limits snapshot import address a
  file path on the machine that runs the daemon: they describe that machine (its
  agent sessions, its recordings, the accounts logged in on it), not the hub's
  shared configuration, so they are per-machine state by design and an intended
  property of the profile, not a gap in it. The file is the daemon database
  path (`--db-path` / `AH_DAEMON_DB_PATH`); the server refuses to build in this
  mode without it.

The NixOS module `services.agent-harbor.fleet-hub` selects the profile and the layout with
`dataVolume.enable`, `dataVolume.device` (declares the `ext4`, `nosuid,nodev` mount),
`database.backend` and `bootstrap.enable`. Every hub unit that touches the volume carries
`RequiresMountsFor=/var/lib/ah`, and the hub additionally refuses to start (`ExecStartPre`, as root)
unless `/var/lib/ah` is a mountpoint of its own, so a volume that failed to attach cannot make the
hub create a second, empty identity and database on the replaceable root volume. The same
pre-start step re-asserts the hierarchy above with its owners and modes on every start. Formatting
a blank volume on first attachment (`ah-hub-volume-mount.service`) belongs to the provider
launchers and is not part of the base module.

---

## Automatic TLS Provisioning

A self-hosted hub requires TLS on both its HTTPS REST/WebUI endpoint (default port `443`) and its
QUIC fleet gateway (default UDP port `9443`, authenticated via the hub's SVID CA). The appliance
supports three TLS modes selected automatically from first-boot parameters (`cloud-init` / stack
inputs):

### Mode selection

The mode is chosen once, from the first-boot parameters, and is an option of the
hub's NixOS module (`services.agent-harbor.fleet-hub.tls`), which a launcher's
stack parameters set (`AH_PUBLIC_DOMAIN` becomes `tls.publicDomain`,
`AH_ACME_EMAIL` becomes `tls.acmeEmail`, the certificate and key paths or
secrets become `tls.custom.certificateFile` / `tls.custom.keyFile`). With
`tls.mode` left unset the module selects: **custom** when an operator
certificate is given, else **acme** when a public domain is given, else
**internal-ca**. `tls.mode` forces one. The load balancer module
(`ah-load-balancer.nix`, nginx) implements all three as `tls.mode`; the hub
module turns it on in front of the loopback REST listener
(`rest.host = "127.0.0.1"`, which the module requires with TLS), so HTTPS is the
only way in.

_Amended 2026-11-21 (M6; decision A):_ the paragraph above describes the module
configured at build time, which stays true for an operator's own NixOS
configuration. On the appliance image the mode is **not** an option fixed when
the image is built: the image carries all three modes, and a first-boot unit of
the hub module resolves the mode, by the same precedence, from
`/etc/ah/hub-launcher.env` at boot and records it on the volume. The inputs,
rules, ordering and failure behaviour are specified in § Runtime Selection of
TLS Mode and Database (Appliance Image) below. In Mode 2, "on first boot
`ah-hub-tls-internal.service` ..." therefore applies when, and only when, that
selection resolved to the internal CA.

### Mode 1: Public Domain with Automatic ACME (`tls_mode = "acme"`)

Activated whenever the operator provides a public DNS hostname (`AH_PUBLIC_DOMAIN=ah.example.com`)
and an ACME contact email (`AH_ACME_EMAIL=ops@example.com`):

1. The reverse proxy (`ah-load-balancer`, nginx) binds TCP ports `80` and `443`.
2. Port `80` serves ACME HTTP-01 challenges and redirects all other traffic (`308 Permanent Redirect`)
   to `https://<AH_PUBLIC_DOMAIN>`.
3. Port `443` negotiates TLS 1.3 / TLS 1.2 with a Let's Encrypt certificate (HTTP-01, ordered by an
   ACME client: `lego`, run by the hub module's `ah-hub-acme.service`, on the appliance image; NixOS's
   ACME module in an operator's own build-time configuration) and proxies `/api/*`, `/badges/*`, and WebUI routes (including SSE and WebSocket
   attach upgrades) to the local `ah server start` listener on `127.0.0.1:3001` (the module's
   `rest.port`).

The contact email is required (amended M2): NixOS's ACME module refuses to register an account
without one, and the appliance's `lego` unit keeps that rule, so a launcher whose user supplies none
must supply its own address. TLS-ALPN-01 is not offered (amended M2; reworded 2026-11-24): both the
appliance's `lego` unit, which is configured for HTTP-01 only, and NixOS's ACME path validate by
HTTP-01 only.

_Amended 2026-11-23 (M6; approved 2026-11-23 by operator; the wording, `lego` from
the hub module's own unit, confirmed as written: approved 2026-11-27 by operator):_ on the appliance image the
certificate is issued by `lego`, the ACME client, run from the hub module's own unit with the domain
and the email of the recorded choice, not by NixOS's `security.acme` module. That module's domain,
virtual host and certificate paths are evaluated into the Nix store at build time, while on the image
they are values known only at boot (§ Runtime Selection of TLS Mode and Database (Appliance Image)
§1). The unit validates by HTTP-01 and serves the challenge on port `80` as item 2 says. The ACME
directory URL (Let's Encrypt production by default) is an **option of the hub's NixOS module**, so a
NixOS VM test points it at pebble; it is **not** a launcher key, is not in `hub-launcher.env`, and
setting it there is an unknown key (§1). The statements above about the ACME module's email
requirement describe an operator's own NixOS configuration; the launcher still requires the email, so
the same input is refused in both. In every mode other than `acme` the ACME units and timers exist in
the image but are inactive and never started: nothing renews, requests or contacts an ACME directory.

_Amended 2026-11-24 (M6; stage 5 of the runtime selector; approved 2026-11-26 by operator):_ how the appliance's unit
behaves, as implemented. `ah-hub-acme.service` is a oneshot started by `ah-hub-acme.timer`, 30 seconds
after boot and then one hour after each run (a failed order is retried by the same timer; Let's
Encrypt allows five failed validations per hour for one name), and it orders with `lego run` when
`acme/certificates/<domain>.crt` is absent and checks with `lego renew --days 30` otherwise. The
challenge is written to a webroot on tmpfs (`/run/ah-hub/acme-challenge`) and answered by nginx on port
`80`; every other path there is the `308`. lego's account and certificates live under `acme/` on the
data volume, so a retained volume keeps them. Until the first certificate exists, port `443` serves a
self-signed placeholder certificate for the domain (valid for 30 days, a new key at every boot, named
"ACME placeholder", never the internal CA's); a successful run points the TLS slot at the issued
certificate and restarts nginx onto it, a run that changes nothing restarts nothing. A failed order
fails the unit, is logged with its reason and leaves the slot as it was.

### Mode 2: Raw IP or Tailnet Hostname with Internal CA (`tls_mode = "internal-ca"`)

Activated automatically when no public domain and no operator certificate is given (for example,
launching on a raw EC2 / Hetzner IP address or a Tailscale / NetBird tailnet IP):

1. On first boot, `ah-hub-tls-internal.service` (a oneshot as the hub's account, ordered before
   `ah-hub-first-boot.service` and `nginx.service`, which require it) runs `ah server tls-internal`,
   which generates a dedicated TLS root CA in `/var/lib/ah/identity/tls-internal/` (`root-ca.crt`,
   `root-ca.key`) and a server certificate carrying Subject Alternative Names for the machine's host
   name, the global addresses of its network interfaces (private VPC IP, tailnet IP) and the
   addresses the launcher passes (`tls.internalCa.extraSans`, or `AH_TLS_SANS` in
   `/etc/ah/hub-tls.env`): the public IPv4/IPv6 address a cloud NATs to the instance is on no
   interface, so the launcher supplies it. The server certificate and its key are
   `server-chain.crt` (the certificate followed by the root) and `server.key`. nginx serves that
   chain, handed to it as systemd credentials because the files are the hub account's, so the TLS
   server presents the root and a client can pin it without a second request.
2. The root is never replaced while its files exist (replacing it would invalidate every pinned
   client). The server certificate is valid two years and is re-issued, by the same command run
   weekly by `ah-hub-tls-internal-renew.timer` (which restarts nginx onto the new certificate), when
   it is within 60 days of expiry or when the machine's addresses changed.
3. The SHA-256 SPKI fingerprint of `root-ca.crt` is encoded directly into the initial bootstrap
   token (`bootstrap_v1_<token>_fp_<sha256>`; `ah server bootstrap-token --init --tls-ca-cert-file
root-ca.crt`) so `ah login --server https://<ip> --bootstrap-token ...` verifies and pins the
   hub's TLS root certificate on first contact without insecure `--insecure-skip-tls-verify` flags.
   `ah login` verifies the server's certificate for the address it was given against that root, as
   specified in § CLI & WebUI Redemption below.

### Mode 3: Operator-Supplied Certificate (`tls_mode = "custom"`)

Activated when TLS certificate and private key PEM paths or cloud secret ARNs are passed via
stack parameters. The files are handed to nginx as systemd credentials (they may be readable by
root only), and the certificate is served as given. No CA is generated and the bootstrap token
carries no `_fp_` suffix; the operator's certificate must be trusted by the clients' system store.

## Runtime Selection of TLS Mode and Database (Appliance Image)

_Amended 2026-11-21 (M6; decision A; approved 2026-11-26 by operator):_ the section is new. The operator decided
on 2026-11-21 that the OSS Hub appliance is **one image per architecture**,
and that a first-boot unit of the hub module reads `/etc/ah/hub-launcher.env` and selects, at
boot, the TLS mode (ACME, operator certificate, internal CA) and the database (SQLite or
PostgreSQL). This section states the behaviour; how NixOS units, nginx configuration and the
PostgreSQL cluster achieve it is the implementer's choice (see the open questions in the
milestone file's Implementation Notes). The words MUST, MUST NOT and MAY are normative. The
sections above (Mode selection, Modes 1 to 3, Database Profile Selection) say what each mode and
each profile _is_; this section says _when and how one is chosen on the image_. A hub module
configured directly by a NixOS operator (`tls.mode`, `database.backend` set in the operator's own
configuration, as in `nix/nixos-modules/README.md`) is unchanged: those options remain build-time
choices of that configuration, and nothing in this section applies to it.

### 1. Input contract

The selection inputs are the launcher document's two environment files, written by cloud-init
(`render_launcher_cloud_config`, `crates/ah-cloud-bootstrap/src/launcher.rs`):

- `/etc/ah/hub-launcher.env` (root-owned, `0644`; carries no secret, only a domain, an email
  address and file paths) is the **selection input**. Its keys are:

  | Key                       | Allowed values                                                      | Absent or empty means |
  | ------------------------- | ------------------------------------------------------------------- | --------------------- |
  | `AH_TLS_MODE`             | `auto`, `acme`, `internal-ca`, `custom`                             | `auto`                |
  | `AH_PUBLIC_DOMAIN`        | a DNS name: ASCII letters, digits, `.`, `-`; at most 253 characters | no domain             |
  | `AH_ACME_EMAIL`           | one address: ASCII letters, digits and `@ . + _ -`, exactly one `@` | no email              |
  | `AH_TLS_CUSTOM_CERT_FILE` | an absolute path: ASCII letters, digits and `/ . - _`               | no certificate        |
  | `AH_TLS_CUSTOM_KEY_FILE`  | an absolute path, same characters                                   | no key                |
  | `AH_DATABASE_BACKEND`     | `sqlite`, `postgresql`                                              | `sqlite`              |

- `/etc/ah/hub-tls.env` carries `AH_TLS_SANS` (comma-separated addresses and names, ASCII letters,
  digits and `. : - _`). It is **not** a selection input and is not part of the recorded choice (§5):
  it names the addresses the internal-CA certificate must cover and the address the hub advertises
  to executors, so it is read again on every boot by the certificate unit, as today. The selector
  reads it only to check its characters and refuses a malformed value in the same way as §6.

What the launcher document guarantees: it writes `hub-launcher.env` in every launch, with the five
TLS keys and `AH_DATABASE_BACKEND` always present (a parameter the user did not give is written as
an empty value, `AH_TLS_MODE` as `auto` when no mode was forced and `AH_DATABASE_BACKEND` as
`sqlite` when no database was chosen), one `KEY=value` per line, each value restricted to
the characters above so that no value can inject a line or a variable. It refuses, before any
instance exists, what the selector refuses: ACME without both a domain and an email, a certificate
without a key or the reverse, a relative path. `AH_DATABASE_BACKEND` is a new key of this contract.
The launcher of this repository writes it in every document (the launcher's database parameter,
written as one of the two values), but the selector MUST still treat its absence as `sqlite`, which
is what every launcher document written before the key existed means. The file format the selector accepts is strict: blank lines and
lines starting with `#` are ignored; every other line is `KEY=value` with no quoting, no `export`
and no whitespace around `=`; a malformed line, a duplicate key or a key not listed above is a
refusal (§6), because a newer launcher's key that this image does not understand must not be
silently dropped.

Valid combinations. The selector first resolves the mode as § Mode selection says: `AH_TLS_MODE`
forces a mode unless it is `auto`; with `auto` the mode is **custom** when a certificate and key
are given, else **acme** when a public domain is given, else **internal-ca**. Then:

- `acme` needs `AH_PUBLIC_DOMAIN` and `AH_ACME_EMAIL`.
- `custom` needs `AH_TLS_CUSTOM_CERT_FILE` and `AH_TLS_CUSTOM_KEY_FILE`. `AH_PUBLIC_DOMAIN` is
  optional and, when given, is the name nginx answers to.
- `internal-ca` needs nothing from this file.
- A certificate without a key, or a key without a certificate, is invalid in every mode.
- A parameter that does not belong to the resolved mode (a domain or an email in `internal-ca`, an
  email in `custom`, certificate files when a mode other than `custom` is forced) is not an error:
  as in the module, a forced mode wins, and the selector logs each ignored parameter and records it
  (§5). This is deliberate: a launcher must not be refused for sending its full parameter set.
- `AH_DATABASE_BACKEND` combines with every TLS mode.

### 2. Selection rules

- **TLS mode precedence** is exactly the one in § Mode selection: custom files, else a public
  domain, else the internal CA; `AH_TLS_MODE` other than `auto` forces one.
- **Database**: `sqlite` is the default; `postgresql` only when `AH_DATABASE_BACKEND=postgresql`.
  Both are the profiles of § Database Profile Selection, unchanged.
- **What the database choice implies on `/var/lib/ah`.** With `sqlite`, the hub's own state is
  `/var/lib/ah/db/daemon.sqlite` (WAL) with the hourly snapshot timer under `db/backups/`; no
  PostgreSQL process runs and no `postgresql/16` directory is created or populated. With
  `postgresql`, PostgreSQL 16 data lives under `/var/lib/ah/postgresql/16/` (`0700`,
  `postgres:postgres`), the hub runs in single-owner PostgreSQL mode (§ Single-owner PostgreSQL
  mode), `db/daemon.sqlite` holds only the per-host state that section keeps on SQLite, and the
  SQLite snapshot timer is not active (pgBackRest keeps the PostgreSQL backups in
  `/var/lib/ah/postgresql/pgbackrest/`, § Backups of the PostgreSQL profile).
- **What the TLS choice implies on `/var/lib/ah`.** `internal-ca` creates and renews
  `identity/tls-internal/`; `acme` populates `acme/certificates/`; `custom` creates neither. A mode
  that is not selected leaves its directory absent or untouched (an `identity/tls-internal/` that a
  previous choice left on a retained volume is not deleted and not served).
- **A volume that already holds data.** If the volume holds hub data for a database other than the
  one the file requests (a non-empty `db/daemon.sqlite` carrying hub state while `postgresql` is
  requested, or `postgresql/16/PG_VERSION` while `sqlite` is requested) and no recorded choice
  exists (§5), the selector refuses (§6). It never starts an empty database next to existing data,
  and it never migrates data between backends. A volume that was used by an image that predates this
  section has no record; its data decides the only acceptable database, and the TLS mode is chosen
  freely.

### 3. Observable outcomes

Per TLS mode:

|                                | `acme`                                                                                                                   | `custom`                                                                               | `internal-ca`                                                                      |
| ------------------------------ | ------------------------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------- |
| Port `443` certificate         | issued by the ACME directory for `AH_PUBLIC_DOMAIN`                                                                      | the operator's certificate chain, served as given                                      | the server certificate under the hub's own root (`server-chain.crt`)               |
| Port `80`                      | answers the HTTP-01 challenge path, and `308` to `https://<domain>` for everything else                                  | `308` to HTTPS                                                                         | `308` to HTTPS                                                                     |
| Certificate source and renewal | `lego`, run from the hub module's own unit (§ Mode 1, amended 2026-11-23); its renewal timer is active only in this mode | the files named by the two paths, read at each nginx start; the operator replaces them | `ah-hub-tls-internal.service`, renewed weekly by `ah-hub-tls-internal-renew.timer` |
| Initial bootstrap token        | no `_fp_` suffix                                                                                                         | no `_fp_` suffix                                                                       | `_fp_<sha256>` of `root-ca.crt`                                                    |
| `ah server status`             | `tls: acme`, the domain and the certificate's expiry                                                                     | `tls: custom`, the certificate's subject and expiry                                    | `tls: internal-ca`, the root's fingerprint and expiry                              |

In `acme` mode, while issuance is pending or has failed, port `443` MUST NOT serve a certificate of
the internal CA or of any other mode; a clearly placeholder certificate that no client trusts MAY be
served so that nginx can start (NixOS's own ACME module does this; the image does the equivalent in
`ah-hub-tls-slot.service`, a self-signed certificate generated for the purpose and not issued by the
internal CA), so a
client either verifies the ACME certificate or fails to verify, never connects to a weaker mode. A failed issuance is not a
selection failure (§6): the mode was validly selected, and the ACME unit's own failure is reported
by `ah server status` and the journal.

Per database: `ah server status` confirms connectivity to the selected database only (SQLite file
integrity for `sqlite`; a connection over the local socket as the hub's role for `postgresql`) and
reports `database: sqlite` or `database: postgresql`. `GET /api/v1/healthz` keeps the shape in
§ Health Check & Operational Verification: this section adds no field to an unauthenticated
endpoint, and the endpoint answers only when the hub runs, which (§4, §6) it does only after a
successful selection. `ah server status` also prints the recorded choice, its source (the launcher
document, or a volume adopted without a record) and any drift (§5).

_Amended 2026-11-24 (M6; stage 6 of the runtime selector; wording proposed by the implementer, the
operator reviews it):_ the lines are, in this order, each one `label: value` (the `tls` lines repeat
once per fact of the mode):

```text
tls: acme | custom | internal-ca
tls domain: <domain>                                (acme)
tls certificate subject: <subject>                  (custom)
tls root fingerprint: <sha256 of the root's SPKI>   (internal-ca)
tls root expires: <RFC 3339> (in N days)            (internal-ca)
tls certificate expires: <RFC 3339> (in N days | EXPIRED N days ago)
tls certificate: none issued yet (port 443 serves a placeholder)   (acme, before the first issuance)
acme: last run ok|failed at <time>: <message> | no run has finished yet   (acme)
database: sqlite | postgresql
database connectivity: ok (<detail>) | FAILED (<reason>)
selection: recorded <time>, from the launcher document | from a volume adopted without a record
selection drift: none | changed <KEY>...; the recorded choice stays in force | the launcher file is invalid now (<reason>); ...
```

A refused selection (§6) replaces all of it with `selection: refused` and the message of the refusal
on the next line. The drift is computed when `status` runs, from the launcher file as it is now
against the record (so an edit made after the boot shows at once, not only after the next boot);
without the privilege to read the record, `status` falls back to the tmpfs outputs of the selection
unit and says that the record is not readable. The `acme:` line reports the last run of
`ah-hub-acme.service` from the one-line file `/run/ah-hub/acme-status` that the unit writes
(`<ok|failed> <RFC 3339 time> <message>`; it lives on tmpfs, so after a boot it reads "no run has
finished yet" until the unit has run). The exit status is `1` when the hub is not running, when the
selection was refused, or when the selected database does not answer; a failed ACME run alone does
not change it (above). The SQLite check is `PRAGMA quick_check` on a read-only connection; an
encrypted `daemon.sqlite` (no plain SQLite header) is reported as not checked here, because its key
is the hub's. When `status` runs as root it makes the database probes as the account that owns the
file (SQLite) or as the role named by the URL (PostgreSQL, whose `peer` authentication needs that
account), never as root, so a probe cannot leave root-owned files in the hub's data.

### 4. Ordering

Selection runs **once per boot of an instance** as one oneshot unit of the hub module (proposed
name `ah-hub-selection.service`), and the choice is made on the first boot that has a valid input:

1. After `/var/lib/ah` is mounted: the unit carries `RequiresMountsFor=/var/lib/ah`, is ordered
   after `ah-hub-volume-mount.service` and after cloud-init's config stage (the unit that writes
   `hub-launcher.env`), and, like every hub unit, refuses to run unless `/var/lib/ah` is a
   mountpoint of its own.
2. Before everything that depends on the choice, each of which `Requires=` it so that its failure
   stops them: nginx and the ACME units and timers (which are inactive and never started unless the
   resolved mode is `acme`), `ah-hub-tls-internal.service` and its renewal
   timer, PostgreSQL and its data-directory unit (`ah-hub-postgres-dir.service`) and its backup
   timers, the SQLite snapshot timer, `ah-hub-first-boot.service`, `ah-fleet-hub.service`,
   `ah-enrollment-daemon.service`, and
3. before `ah-bootstrap-from-carrier.service`, the consumer of the bootstrap payload: the payload
   enrolls over loopback and carries no TLS pin, so it does not depend on the mode, but the enrolling
   part must not start in a boot whose selection was refused, and the first-boot token's `_fp_` suffix
   depends on the mode. The creator's break-glass key is **not** part of the enrolling part: it is
   installed by its own unit (`ah-hub-creator-key.service`, `ah server bootstrap-from-carrier
--creator-key-only`) that runs after cloud-init and the data volume's mount and does not wait for,
   or require, the selection, so it runs whatever the selection did.
   _Amended 2026-11-26 (decision G; approved 2026-11-26 by operator):_ item 3 narrows
   from "the consumer must not start" to "the enrolling part must not start", and the creator-key step
   is split out of the consumer as above. The key unit installs the key and nothing else: it stages
   no payload, seeds no registry and leaves the carrier for the enrolling step.

### 5. Idempotence, reboot and late changes

- **Recorded on the volume.** A successful selection writes its result to a file under
  `/var/lib/ah/config/` (proposed `hub-selection.toml`; `0600`, owned by the hub's account), written
  atomically (temporary file, `fsync`, rename) as the **last** step of the unit, so a crash leaves
  either no record or a complete one. The record holds a schema version, the resolved TLS mode, the
  domain, email and certificate and key paths that mode uses, the parameters it ignored, the database
  backend, the time, and a digest of the normalised input. It holds no secret. Because it lives on the
  volume, it follows a retained volume to a new instance.
- **A retained volume with a different payload.** The volume is the identity: when a new instance
  attaches a retained volume whose staged bootstrap payload differs from the new launcher document's
  payload (another `vm_id`, creator key or token), the volume keeps its staged state and its enrollment
  registry, the new document's creator key is still installed (so the operator who launched the new
  instance can log in), the new document's root-owned handoff is scrubbed, its enrollment token is
  not used, and the payload consumer succeeds; it does not fail on that boot or on any later one. The
  key is taken only from the root-owned handoff that this launch's cloud-init wrote, never from the
  service-owned staged copy. _Amended 2026-11-26 (decision L; approved 2026-11-26 by operator):_ this replaces the earlier behaviour, a failed unit and no key, and settles the
  silence of this section about the payload. A scrub-and-re-enroll of the inherited identity
  (Cloud-VM-Bootstrap-Wire.md § 4.1) is not done by the appliance.
- **A recorded choice is authoritative.** On every later boot the unit reads the record and applies
  it; it does not resolve the inputs again, so a reboot never changes the TLS mode or the database.
  A record that cannot be read, has an unknown schema or holds a value outside §1 makes the unit fail
  closed (§6): it never re-selects from the env file in its place.
- **A changed env file after first boot is ignored, with a logged reason** (proposal; the operator
  reviews the wording). Every boot compares the input's digest with the record's; when they differ
  the unit logs, at warning level and in the journal, which keys differ and that the recorded choice
  stays in force, `ah server status` shows the drift, and the unit succeeds. An env file that is
  invalid at that point is likewise ignored and logged, not refused. The reasons: (a) refusing would
  turn a harmless edit, or a retained volume attached to a new instance whose launcher sent other
  parameters, into the outage of a hub that is serving owners and executors; (b) silently applying
  would orphan the database or invalidate the clients that pinned the old root; (c) ignoring with a
  visible reason is safe because the recorded state is complete and valid by construction. Changing
  the choice on purpose is an explicit operator action that the logged message names: with the hub
  stopped, run `ah server hub-select --reset`, which removes the record and nothing else and MUST
  refuse to run while the hub runs (its PID file names a live process, or exists and cannot be
  read). After it the next boot (or a restart of `ah-hub-selection.service`, then of the hub)
  selects again under §2, including the rule that data of
  another database refuses the choice. The database is never migrated by this path.
  _Amended 2026-11-24 (M6, `--reset`; approved 2026-11-26 by operator):_ the command is `ah server hub-select
--reset` (specs/CLI/server.md § `ah server hub-select`). Chosen where this section was silent: with
  no record it succeeds and says there is nothing to remove; an unparsable record is removed (it is
  the remedy of its refusal); a PID file that cannot be read counts as a running hub; the state
  directory must be the mounted volume; the tmpfs outputs of the current boot are left in place.
- **What is not frozen.** The contents of the custom certificate and key files (read at each nginx
  start), `AH_TLS_SANS` (the internal-CA certificate is re-issued when the machine's addresses
  change, as § Mode 2 says), and the ACME certificate (renewed by its timer).

### 6. Failure behaviour

The selection unit MUST fail closed, and the unit exits non-zero with a message that names the key
and the problem, on the journal and the serial console (so a cloud console log shows it), when:

- `hub-launcher.env` does not exist after cloud-init's config stage (an operator who wants the
  defaults writes an empty file; the absence of the document is not read as a request for the
  weakest mode), or is unreadable, has a malformed line, a duplicate key or an unknown key;
- a value is outside §1 (an unknown mode or database, a character that is not allowed, a domain
  longer than 253 characters, a relative path);
- `acme` resolves without a domain or an email; `custom` resolves without both files; only one of
  the two files is given in any mode;
- in `custom` mode a file is missing, empty or unreadable by root, the certificate file holds no PEM
  certificate, the key file holds no PEM private key, or the key does not belong to the first
  certificate of the chain (checked at selection, so a mismatch is found at first boot rather than as
  a failed nginx start);
- `AH_TLS_SANS` is malformed;
- a **new** selection resolves to `postgresql` on an instance whose `MemTotal` (the kernel's report,
  `/proc/meminfo`) is below 7 GiB, or cannot be read (decision K, approved 2026-11-26 by operator): the PostgreSQL profile needs an instance of at least 8 GiB, and the 8 GiB
  instance class reports 7.4 to 7.9 GiB of `MemTotal`, so the threshold is 7168 MiB
  (`ah server hub-select --postgres-min-memory-mib`, the module option
  `runtimeSelection.postgresMinMemoryMiB`; 0 turns the check off). The message names the key
  `AH_DATABASE_BACKEND`, the memory the instance has, and the remedy (`sqlite` or a larger instance).
  A recorded `postgresql` choice is not refused for lack of memory (§5: the record is authoritative,
  and a serving hub is not taken down because its instance was resized); the unit logs a warning;
- the volume holds data for another database than the requested one and no record exists (§2), or
  the record is unusable (§5).

While the unit has failed: nothing listens on `80`, `443`, `9443` or the PostgreSQL socket; the hub,
nginx, the ACME and certificate units, PostgreSQL and the enrolling bootstrap consumer do not start; no
PostgreSQL cluster is initialised, no certificate or CA is created, no bootstrap token is generated
and no record is written. Nor does the boot create anything else on the data volume: apart from the
empty `config/` directory the selection unit prepares and the launcher's `bootstrap.json` handoff
(§4), the volume holds afterwards exactly what it held before the boot, so a retained volume does not
gain the hub's directory layout, and a volume holding one database's data does not gain the other's
directories. sshd and cloud-init are unaffected, and the creator-key unit of §4 item 3
has run, so the operator can log in as `admin` and read the message (`ah server status` also prints
it); the bootstrap consumer's enrolling part does not start. There is no fallback to `internal-ca`,
`sqlite` or any other weaker or different choice. The failure is repeated on every boot until the
input is corrected, because no record was written. After correcting the file the operator restarts
the unit or reboots.

### 7. Launchers and the release pipeline

A launcher passes the document it already renders (the payload and the two environment files, §
First-boot UserData; it includes `AH_DATABASE_BACKEND`). It chooses no
image by TLS mode or database: **one image per architecture** serves every launch, so the release
manifest has one row per provider and architecture (as `image-manifest.json` already has) and the
release job builds exactly one NixOS configuration per architecture, the `x86_64-linux` and `aarch64-linux` UEFI images and their plain file conversions to the provider formats (§ Release Pipeline & Documentation). The
separate PostgreSQL image variant (`ah-oss-hub-postgresql-<system>` configurations and
`ah-oss-hub-image-postgresql` packages) is **retired by this spec**. No hard reason to keep it is
known; the candidates the implementer must check before deleting it are listed as open questions in
the milestone, and the decision to keep it is not the implementer's: a reason that holds is reported
to the operator, and until then no document, manifest row or launcher refers to such an image.
_Amended 2026-11-23 (M6; technical decision by the campaign manager; approved 2026-11-26 by operator):_ the retirement
stands. The candidates were checked and no hard reason to keep a separate PostgreSQL image was
found, so the `-postgresql` image is retired. _Amended 2026-11-24 (stage 7):_ the configurations and
packages named above are deleted from the flake, and the evaluation test and a Rust contract test
(`test_no_postgresql_image_variant_exists`) pin their absence.

### 8. Test obligations

Each is a NixOS VM test that boots the one image configuration (the appliance module with test
instrumentation, as `ah-oss-hub-appliance-boot-test` does) with a NoCloud seed holding a real
launcher document, and asserts the observable outcomes of §3:

- **acme**, against pebble (the ACME test server shipped with nixpkgs) as the ACME directory, set
  through the NixOS module's ACME directory option (not through the launcher document), with a
  test DNS name resolving to the instance: the certificate on `443` is the one pebble issued, port
  `80` redirects with `308` and still answers the challenge path, no internal-CA files exist;
- **custom**, with a test-generated certificate and key delivered by the seed: nginx serves that
  certificate byte for byte, no CA exists, the ACME units are inactive and were never started, the
  token has no `_fp_` suffix;
- **internal-ca** (also the default of an empty document): the root and server certificate exist, the
  token carries the root's fingerprint, and `ah login` pins it;
- **sqlite** and **postgresql**, each combined with at least one TLS mode: the backend of §2 runs
  and the other does not, the directories of §2 are as stated, and `ah server status` reports it;
- **idempotence**: a reboot keeps the choice; an env file changed between boots is ignored, logged
  and reported as drift; a record on a retained volume wins over a new instance's file; a retained
  volume whose staged payload differs from the new launch's keeps its staged state and registry, the
  new creator key logs in, and the payload consumer does not fail (§5);
- **refusals** (§6), each asserting the message, that no listener and no hub unit started and that no
  record, cluster, CA or token exists, and that `ssh admin@host` with the launcher's key works and `sudo ah server status` prints the
  refusal (asserted for an unknown key and an absent file; the other cases differ only in the
  message): ACME without an email, ACME without a domain, custom with a
  missing certificate, custom with a mismatched key, a lone certificate, an unknown mode, an unknown
  database, an unknown key, an absent file, PostgreSQL on an instance below the memory minimum (a VM
  with the module's default threshold and less than 7 GiB), and a volume holding the other database's data.

An evaluation-only check (as `ah-oss-hub-appliance-eval-test` is) additionally asserts that the
appliance has one configuration per architecture and no PostgreSQL-profile configuration.

---

## Initial Admin Bootstrap Token & `ah login --server` Onboarding

To eliminate manual SSH file editing while preventing unauthenticated takeover of newly booted
cloud instances, first-boot initialization uses a one-time cryptographic bootstrap token.

### 1. First-Boot Generation (`ah-hub-first-boot.service`)

When `/var/lib/ah/bootstrap/redeemed.marker` and `/var/lib/ah/api-keys/` are both empty,
`ah-hub-first-boot.service` (a oneshot the hub unit requires, run as the hub's account) does the
following. The command is specified in
[`CLI/server.md` § `ah server bootstrap-token`](CLI/server.md#ah-server-bootstrap-token); the hub
learns the state directory from `AH_HUB_STATE_DIR` and the tmpfs directory of the plaintext from
`AH_BOOTSTRAP_RUNTIME_DIR` (default `/run/ah-bootstrap`).

1. `ah server bootstrap-token --init --state-dir /var/lib/ah` generates:
   - The durable SVID CA (`/var/lib/ah/identity/ca.crt`, `ca.key`) and token signing key
     (`/var/lib/ah/identity/token.key`) if not already present.
   - A 256-bit cryptographically random one-time bootstrap secret formatted as:
     `bootstrap_v1_<base62_secret>[_fp_<tls_ca_sha256_hex>]`
2. Only the SHA-256 verifier hash (`bootstrap-token.hash`) of the secret is persisted to
   `/var/lib/ah/bootstrap/` for verification by `ah-rest-server`; the plaintext token is written with
   mode `0600` to `/run/ah-bootstrap/initial-token` (tmpfs) so `sudo ah server bootstrap-token` can
   display it. SHA-256 rather than Argon2id is deliberate (amended 2026-11-14): the secret is 256
   bits of cryptographically secure random output, so there is nothing to brute-force, and the owner key's verifier is
   evaluated on every authenticated request, where a memory-hard KDF would only add latency.
   The `_fp_` suffix is not part of the secret and is not hashed. The step is idempotent; a hub
   that has already been claimed refuses it. Because the plaintext lives on tmpfs, a reboot before
   redemption loses it, and the next first boot replaces the verifier with a new token's.
3. The token is **never** served over unauthenticated HTTP endpoints or published to world-readable
   cloud metadata. An operator retrieves it by running:
   ```bash
   ssh ubuntu@<host-or-ip> sudo ah server bootstrap-token
   ```
   (or, when the operator supplied an initial secret in Terraform / CloudFormation `NoEcho`
   parameters, that parameter pre-seeds the hash directly without needing SSH).

### 2. CLI & WebUI Redemption (`POST /api/v1/auth/bootstrap-token/redeem`)

From their workstation, the operator runs:

```bash
ah login --server https://ah.example.com --bootstrap-token bootstrap_v1_...
```

1. **TLS Pin Verification**: If the token contains an `_fp_<sha256>` suffix (`internal-ca` mode),
   `ah-cli` verifies the connection that carries the redemption against the pin and against nothing
   else: the chain the server presents must contain a certificate whose SHA-256 SPKI fingerprint is
   the pinned value, and the server's certificate must validate against that certificate as the sole
   trust anchor for the host or IP address the user gave (SAN match, validity, signature), so the
   system's roots play no part. A chain without the pinned certificate, a server certificate that
   does not validate against it for the address, a different fingerprint, or a malformed pin fails
   the TLS handshake before any HTTP request, so the token is never sent: the command exits non-zero
   naming the pin, the hub's token is unconsumed and nothing is written on the workstation. On
   success the pinned certificate is stored under `~/.config/agent-harbor/certs/<server>.crt` (the
   directory of the user configuration, `0600`) and the `[servers.<name>]` entry references it as
   `ca_cert_file`, which every later REST client of that server trusts in addition to the system
   roots ([Configuration.md](Configuration.md) § servers catalog). A token without `_fp_` (ACME or
   custom mode) is redeemed over a connection verified by the system's roots, as before.
2. **Atomic Redemption**: `ah-cli` calls `POST /api/v1/auth/bootstrap-token/redeem` with the
   bootstrap token and the workstation's hostname.
3. **Server State Transition**:
   - `ah-rest-server` verifies the token against `/var/lib/ah/bootstrap/bootstrap-token.hash` in
     constant time.
   - It mints the owner's durable `ApiKey` (`ahk_` plus 43 base62 characters), stores its SHA-256
     under `/var/lib/ah/api-keys/owner.hash`, writes `/var/lib/ah/bootstrap/redeemed.marker`, and
     unlinks `/var/lib/ah/bootstrap/bootstrap-token.hash` and `/run/ah-bootstrap/initial-token`.
     The owner key authenticates as the deployment owner from that moment, like the shared
     `AH_API_KEY`, with no restart. It is verified against its hash on every request.
   - Any subsequent call to `/api/v1/auth/bootstrap-token/redeem` returns `410 Gone`, and never
     a key.
   - The response (`200`, `Cache-Control: no-store`) returns the newly minted `api_key`, an initial
     HS256 `access_token` / `refresh_token` pair with `token_type`, `expires_in` and `user_id`
     (the shape of `Self-Hosted-Fleet.md` §3.1's exchange), and `fleet_url`, the hub's fleet QUIC
     gateway address (`AH_EXECUTOR_GATEWAY_URL`), when it advertises one.
   - Status codes (amended 2026-11-14, the spec said only `410`): `401` for a wrong or malformed
     token, which consumes nothing; `404` when the hub has no bootstrap state or no pending token;
     `410` when already redeemed (checked before the token, so a replay is `410` whatever it
     sends); `503` when the hub has no session signing key. The session is minted _before_ the
     token is consumed, so a `503` leaves the token redeemable.
   - The transaction is atomic against concurrent callers holding the same token: exactly one
     succeeds and every other gets `410`. The claim is a `rename(2)` of the verifier file; the
     owner verifier is written (temp file, `fsync`, `rename`) before anything is destroyed; any
     failure after the claim restores the unredeemed state, so a full disk cannot burn the token
     without minting the key. There is no throttle on wrong tokens, because a 256-bit secret is
     not guessable.
4. **Workstation Configuration & Auto-Enrollment**:
   - `ah login` saves the `[servers.<name>]` catalog entry in `~/.config/agent-harbor/config.toml`
     (`auth_mode = "api_key"`, with the owner key in `keys/<name>.apikey`, `0600`), stores the
     session in `SessionStore`, and triggers `ReconcileFleet` so the workstation's
     local daemon immediately self-enrolls (`POST /api/v1/executors/self-enroll`) as the hub's
     first executor. The command line, flag disambiguation against the executor enrollment token
     and failure messages are specified in
     [`CLI/login.md` § Claiming a new hub](CLI/login.md#claiming-a-new-hub).
   - `ah login` sends a token over plain `http://` only to a loopback host (an SSH tunnel to the
     hub's loopback listener); there is no TLS handshake to pin on that connection, so a `_fp_`
     suffix is validated but has nothing to verify, and no CA is stored.

---

## Container Form of the Hub (M7, approved 2026-11-29 by operator)

_Approved 2026-11-29 by operator, with the rulings below (M7; requested for the
hub's Docker image, whose own plan is outside this spec). Implementation is test-first, in slices._ The hub's container image runs
`ah server start` from the release's portable `ah`, as uid 65532, with one volume at
`/var/lib/ah` in the layout of § Directory Hierarchy (without `postgresql/` and `acme/`, which a
container does not use). It shares with the appliance the release tag, the `ah server start` flags,
the layout and the bootstrap-token flow; it does not share the build, and neither image replaces
the other. Its differences, all in `ah server start` ([CLI/server.md](CLI/server.md)):

1. **TLS in the process.** `--rest-tls-dir` serves the REST listener over HTTPS from the files of
   `ah server tls-internal`, so a published port never carries the token, the owner key or a session
   in clear text. The image's default is the internal-CA mode of § Mode 2: the same root, the same
   `server-chain.crt` and `server.key`, the same `_fp_` pin in the token, verified by `ah login` as in
   § CLI & WebUI Redemption. A custom certificate is mounted in the same layout (§ Mode 3). ACME is
   not available in the container. A non-loopback bind without TLS is refused unless
   `--rest-allow-plain-http` says otherwise.
2. **First start without a shell.** `ah server start` runs the step of § First-Boot Generation
   inside the process before it listens, whenever `AH_HUB_STATE_DIR` is set and the hub has not been
   claimed (after the certificate exists, so the pin is known; no flag). The
   plaintext token goes to `AH_BOOTSTRAP_RUNTIME_DIR`, which the image sets to `/dev/shm/ah-bootstrap`;
   the owner reads it with `docker exec <container> ah server bootstrap-token`, the counterpart of
   `ssh <host> sudo ah server bootstrap-token`. The ownership rules of § First-Boot Generation
   hold unchanged: only the verifier is persisted, a claimed hub is never re-initialised.
3. **The health probe** is `ah server healthcheck` (§ Health Check & Operational Verification).
4. **The database password** may stay out of the environment: with `AH_HUB_POSTGRES_URL` carrying no
   password, the hub's PostgreSQL client takes it from the libpq password file `PGPASSFILE` names
   (`host:port:database:user:password`). Verified 2026-11-29 by
   `test_hub_takes_the_postgres_password_from_pgpassfile`; no `_FILE` variable is needed.

The appliance does not pass `--rest-tls-dir`, and its `ah-hub-first-boot.service` has already run
the step when the hub starts, so the hub's own run changes nothing: its units and ordering
(`ah-hub-tls-internal.service`, `ah-hub-first-boot.service`, nginx) are unchanged.

## Provider-Specific 1-Click Launchers & IaC Modules

All provider templates live under `packaging/cloud-launchers/` and are tested in CI for schema
validity, Terraform `validate`/`plan` cleanliness, and end-to-end bootstrap payload rendering.

Each Terraform module commits a `.terraform.lock.hcl` whose entries are `registry.opentofu.org`
addresses, so OpenTofu runs are pinned (one exact version, checksums for Linux and macOS on `amd64`
and `arm64`) and Terraform, GCP Infrastructure Manager and OCI Resource Manager runs are not; the
user guide states this and shows how a Terraform user pins their own runs (_approved 2026-12-23 by
ZK (q-20261223T084607-f92b49)_).

### Recovering a hub onto a retained data volume

The data volume outlives its instance and the launcher's own state (a deleted stack, a lost
Terraform state file, a terminated VM). Every launcher, each template and each Terraform module,
therefore takes an optional input naming an existing data volume (`existing_data_volume_id` in the
modules, `ExistingDataVolumeId` or the provider's equivalent parameter in the templates). With it,
the launcher creates no data volume, attaches the named one at the device or by-id path that
§ First-boot UserData names for that provider, and checks before it creates the instance that the
volume is in the instance's region and zone. The appliance then treats the boot as a new instance on
a retained volume: § Runtime Selection §5 (the recorded choice wins, the new creator key is
installed) and § Initial Admin Bootstrap Token (a claimed hub is not bootstrapped again) apply
unchanged, and `fs_setup` leaves the existing file system alone.

The former instance is fenced by the attachment itself. Every launcher creates its data volume
single-attach, so the provider attaches it read-write to one instance at a time, and the launcher
never force-detaches. Each Terraform module (and the OCI stack, which is the OCI module) reads the
named volume when it plans and refuses, before it creates anything, a volume outside the instance's
region or zone (GCP: also a disk of another project) and, except on Azure, a volume that is still
attached to an instance (AWS: the volume's state is not `available`; GCP: the disk has `users`;
Hetzner: the volume, as listed among the project's volumes, has a `server_id`; DigitalOcean: the
volume has `droplet_ids`; OCI: the volume has an attachment that is not `DETACHED` in the volume's
own compartment or in the deployment's compartment, the two compartments the module lists
attachments in, since OCI lists a volume's attachments per compartment of the attaching instance; an
attachment by an instance in a third compartment is not seen, and the attachment then fails after
the instance is created). Two launchers
cannot read the attachment before the instance exists, and fail later with the provider's error
instead: the Azure module (the `azurerm` provider exposes no disk attachment state), whose data disk
attachment then fails after the VM is created; and the CloudFormation template (a rule reads only a
volume's zone and tags), whose attachment fails after the instance is launched, after which
CloudFormation rolls the stack back and terminates that instance. The ARM template reads the disk's
`diskState` where the VM is evaluated and refuses anything but `Unattached` before the VM is
created; the network resources the VM depends on are deployed before it and remain. DigitalOcean's
provider finds a volume by name and region only, not by ID, so its module also takes
`existing_data_volume_name` (default: the name the module gives its own volume, `<name>-data`) and
checks that the volume of that name in the Droplet's region has the given ID. The documented
procedure is to stop or terminate the former instance, detach the volume, then launch with the
input set.

A Terraform user who still has the volume, and wants the module to keep managing it, may instead
import it: leave the input unset and, before the first apply, `terraform import` the volume into the
module's own volume resource, which is the volume resource's index `[0]` (for example
`aws_ebs_volume.data[0]`), together with the resources it is defined against where they exist
outside the configuration (AWS: its KMS key, `aws_kms_key.data[0]`; Azure: the resource group
`azurerm_resource_group.hub`). The imported volume must match the module's configuration in every
attribute the provider cannot change in place (its name `<name>-data` where the provider cannot
rename a volume, its region, zone or availability domain, and its encryption key on AWS), or the
plan replaces it and `prevent_destroy` refuses that plan; the guide gives the inputs to set so that
it matches. The two routes differ in who owns the volume afterwards: with the import route the
module manages it, `prevent_destroy` protects it and the module's outputs and later plans include
it; with the input the volume stays outside the module's state, so no apply or destroy of the
module ever changes or deletes it. The guide gives both routes for each provider.

### 1. Amazon Web Services (AWS)

- **Artifacts**:
  - Pre-baked NixOS / systemd AMIs for `x86_64` (`t3.medium`, `m7i.large`) and `arm64`
    (`t4g.medium`, `m7g.large`) built via `nix/sc27-base-images.nix` + `ah-fleet-hub`.
  - CloudFormation template: `packaging/cloud-launchers/aws/cloudformation.yaml` (supports the
    **Launch Stack** 1-click button in `README.md` and `docs.agent-harbor.com`).
  - Terraform module: `packaging/cloud-launchers/terraform/aws/`.
- **Provisioned Resources**:
  - EC2 instance with IMDSv2 enforced (`HttpTokens = required`, `HttpPutResponseHopLimit = 1`).
  - Dedicated GP3 EBS volume (`100 GiB`, encrypted with KMS) attached as `/dev/sdf` (`/var/lib/ah`)
    with `DeletionPolicy: Retain` on stack deletion.
  - Security Group opening TCP `22` (configurable CIDR), TCP `80`/`443` (HTTPS/ACME), and UDP
    `9443` (QUIC fleet gateway).
  - Elastic IP, always allocated and associated (amended M3): its address is the public address
    the internal-CA certificate must cover (see Mode 2), and it survives a stop/start, so a
    `DomainName` record (Route 53 or other) can point at it. A stack output names it.
- **Image import** (_amended 2026-11-23, M6; technical decision by the campaign manager; approved 2026-11-26 by operator; specified, not yet implemented_): the primary route from the raw disk to an AMI is the
  EBS direct APIs (`StartSnapshot`, `PutSnapshotBlock`, `CompleteSnapshot`, which a snapshot-uploader
  tool uses), then `RegisterImage` on the snapshot with UEFI boot mode and the architecture of the row.
  It needs no VM Import service role and accepts the `arm64` image. `ec2 import-image` is only an `x86_64`
  fallback and is documented as such: Amazon documents no ARM64 and no NixOS support for it, so it
  may refuse the image and is not relied on.
- **Image mapping**: the template resolves the AMI through the public SSM parameter
  `/agent-harbor/oss-hub/ami/<arch>/latest` (`x86_64` or `arm64`), which the image-publishing
  pipeline maintains (amended M3; a template cannot carry a current per-region AMI table). The
  default instance type per architecture is `t3.medium` / `t4g.medium`. The mapping is
  `LAUNCHER_IMAGES` in `crates/ah-cloud-bootstrap/src/launcher.rs`, and the validation test
  checks the templates against it.

### 2. Google Cloud Platform (GCP)

- **Artifacts**:
  - Public GCE image families `agent-harbor-oss-hub` (`x86_64`) and `agent-harbor-oss-hub-arm64`
    (T2A) in the image project `agent-harbor-images` (amended M3: an image family holds one
    architecture, so the two architectures are two families; the project name is provisional).
  - Terraform module: `packaging/cloud-launchers/terraform/gcp/`, which is the one definition of the
    resources. _Amended 2026-11-23 (M6; operator decision, item B; the drafted
    wording approved 2026-11-26 by operator; **implemented 2026-11-23**, the Cloud Shell button was chosen):_ Google Cloud
    Deployment Manager is replaced before M3 completes, because its support ended on 2026-04-01
    (Google's documentation, re-verified 2026-11-23: see the milestone). The Deployment Manager
    template `packaging/cloud-launchers/gcp/deployment.yaml` and its tests are dropped. The 1-click
    path is the same Terraform module, offered by either or both of: Infrastructure Manager
    (a managed Terraform deployment from the module, launched from a link or `gcloud infra-manager`)
    and a Cloud Shell "Open in" button (`https://shell.cloud.google.com/cloudshell/editor?...` (the path Google's page documents) with
    `cloudshell_git_repo`, `cloudshell_workspace` and `cloudshell_tutorial` pointing at the module
    and a walkthrough, which runs `terraform init` and `terraform apply`). Which of the two is the
    button is the implementer's choice, recorded in the milestone; neither needs a template that
    duplicates the module.
- **Provisioned Resources**:
  - GCE VM (`e2-standard-2` default) with Shielded VM (Secure Boot + vTPM) enabled.
  - Persistent Disk (`pd-ssd`, `100 GiB`) attached under the device name `ah-data` (the guest's
    `/dev/disk/by-id/google-ah-data`) with `auto_delete = false` and mounted at `/var/lib/ah`.
    The disk is zonal, not regional (amended M3: the hub is one instance, and a regional disk
    needs a replica-zone pair and an instance in one of them; high availability is out of
    scope). Retention: the Terraform module sets `prevent_destroy` on the disk, so an Infrastructure
    Manager or Terraform delete refuses while the disk's resource, with that rule, is in the
    configuration. The rule lives only in the configuration: a plan made after the disk's resource
    block, the module or the rule has been removed destroys the disk, and so does removing the disk
    from state on purpose. The module therefore never renames or drops the disk resource, and the
    guide tells operators to run `terraform plan` and confirm the disk is not destroyed before
    applying a changed module. (The
    Deployment Manager behaviour that deleting a deployment deleted the disk, unless run with
    `--delete-policy=ABANDON`, goes with that template.)
  - VPC firewall rules for TCP `22` (a required source range), `80`/`443` and UDP `9443`. A
    static external address is reserved and given to the instance for the same reason as on AWS.

### First-boot UserData (AWS, GCP, Azure, OCI, Hetzner and DigitalOcean)

The launcher passes the instance a cloud-config document (AWS `UserData`, GCE `user-data`
metadata, Hetzner and DigitalOcean `user_data`) that `render_launcher_cloud_config` in `crates/ah-cloud-bootstrap` renders and every
template embeds; the validation test compares each template's document with the crate's. It
writes:

- `/var/lib/ah/bootstrap.json`: the hub's own `BootstrapPayload` (Cloud-VM-Bootstrap-Wire.md §2).
  The hub is its own server, so the payload enrolls over loopback (`https://127.0.0.1`, fleet
  `https://127.0.0.1:9443`) with the platform's instance identity (`iid_aws` / `iid_gcp` / `iid_azure` / `iid_oci`), an
  empty TLS pin (the hub's certificate does not exist yet), tenant `self-hosted`, project
  `default`, and the operator's SSH public key as the creator credential (user `admin`, limited
  to the SSH source CIDR). Hetzner and DigitalOcean offer no signed instance identity (their
  metadata service is unauthenticated), so their payload names `jwt_token`, the only method those
  platforms support, with no token: the hub enrolls itself over loopback and its first-boot unit
  mints the credential (amended M5).
- `/etc/ah/hub-tls.env` (`AH_TLS_SANS`: the instance's public address, then the extra
  addresses), which the hub's certificate unit already reads.
- `/etc/ah/hub-launcher.env` (`AH_TLS_MODE`, `AH_PUBLIC_DOMAIN`, `AH_ACME_EMAIL`,
  `AH_TLS_CUSTOM_CERT_FILE`, `AH_TLS_CUSTOM_KEY_FILE` and `AH_DATABASE_BACKEND`): the stack parameters that become
  `tls.mode`, `tls.publicDomain`, `tls.acmeEmail` and `tls.custom.*`
  (`LauncherParams::nixos_tls_options` is the one place that mapping lives).
  _Amended 2026-11-23 (M6; technical decision by the campaign manager; approved 2026-11-26 by operator):_ the launcher
  parameter that becomes `AH_DATABASE_BACKEND` is named `database_backend` in Terraform (all
  modules: AWS, GCP, Azure, Hetzner, DigitalOcean, OCI), the OCI Resource Manager schema, the
  Hetzner and DigitalOcean documents, `DatabaseBackend` in CloudFormation and `databaseBackend` in
  ARM and Bicep. Its values are `sqlite` and `postgresql`, the default is `sqlite`, and any other
  value is refused by the template or module before an instance exists. The launcher writes the key
  in every document, with the other five (§ Runtime Selection §1).
  _Amended 2026-11-21 (M6; decision A):_ the image's first-boot selection unit reads this file
  and applies the TLS options and the database choice at boot; the contract (the keys and their
  values, the new optional `AH_DATABASE_BACKEND`, what the document guarantees) is § Runtime
  Selection of TLS Mode and Database (Appliance Image) §1. (The earlier text said the unit was
  image work not yet done and that the file was only the launcher's half of the contract; the
  unit is specified here and is still not implemented.)
- `fs_setup` for the data volume: an `ext4` file system labelled `ah-data` on the attached
  device, created only when the device holds no file system, so a retained volume re-attached to
  a new instance keeps its contents. Hetzner and DigitalOcean name no device in advance (a
  volume appears as `/dev/disk/by-id/scsi-0HC_Volume_<id>` or `scsi-0DO_Volume_<name>`), so
  their document has no `fs_setup`; it writes `/etc/ah/ah-hub-volume-mount.sh` and
  `ah-hub-volume-mount.service` instead and enables the unit with `runcmd` (amended M5; see
  sections 4 and 5).

Every value is restricted to characters that cannot inject lines into the environment files,
and a launcher refuses what the module would refuse (ACME without a domain and an email, a lone
certificate or key). The document stays well under 4 KiB (AWS's in-band limit of this crate is
8 KiB, EC2's own 16 KiB in base64), except on Hetzner and DigitalOcean, where it carries the
mount script and stays under 12 KiB (their limits are 32 and 64 KiB; amended M5).

Operator-supplied certificates are given as file paths only; fetching them from a cloud secret
(an ARN) is not implemented.

### 3. Microsoft Azure

- **Artifacts**:
  - Azure Community Gallery image definitions `AgentHarborOssHub` (`x86_64`) and
    `AgentHarborOssHub-arm64` (Gen2 VM; amended M4: a gallery image definition holds one
    architecture, so there are two; the gallery's public name `agent-harbor-images` is
    provisional).
  - ARM / Bicep template: `packaging/cloud-launchers/azure/main.bicep` and compiled
    `packaging/cloud-launchers/azure/azuredeploy.json` (amended M4: the file name the Deploy to
    Azure button's `templateUri` points at) powering the **Deploy to Azure** 1-click portal
    button.
  - Terraform module: `packaging/cloud-launchers/terraform/azure/`.
- **Provisioned Resources**:
  - Azure Linux VM (`Standard_B2s_v2` default, `x86_64`; `Standard_D2s_v5`, or the Ampere
    `Standard_D2ps_v5` with the arm64 image) with Trusted Launch (Secure Boot + vTPM) and
    password login disabled. The admin account is `azureuser` (amended M4: Azure reserves
    `admin`); the first-boot payload's `admin` break-glass user is created in the guest.
  - Managed Disk (`Premium_LRS`, `100 GiB`, `lun = 0`) of its own, attached with
    `deleteOption: Detach`, seen in the guest as `/dev/disk/azure/scsi1/lun0` and mounted at
    `/var/lib/ah`. Retention: deleting the VM keeps the disk and the Terraform module sets
    `prevent_destroy`; deleting the resource group deletes the disk (amended M4: the template
    says so beside the disk and asks to delete the VM, not the group).
  - Network Security Group (TCP `22` from the required `SshCidr`, `80`, `443`, UDP `9443`) +
    Standard Static Public IP + optional Azure DNS label.
  - The first-boot document is the VM's `customData` (base64). The Public IP's address is
    known when the VM is created, so it leads `AH_TLS_SANS` as on AWS and GCP. Bicep has no
    pattern constraint, so the Bicep/ARM template rejects values containing characters that
    could break out of the document (a denylist, failing the deployment while it is evaluated);
    the Terraform module uses the same allowlists as the other clouds.

### 4. Hetzner Cloud

- **Artifacts**:
  - Portable Cloud-Init 1-click bundle: `packaging/cloud-launchers/hetzner/cloud-init.yaml`
    (its `__AH_*__` markers are replaced by the operator or by the script).
  - `hcloud` CLI one-command launcher script: `packaging/cloud-launchers/hetzner/launch-hcloud.sh`
    (`--dry-run` validates and renders without running any `hcloud` command).
  - Terraform module: `packaging/cloud-launchers/terraform/hetzner/`.
  - The appliance image is the newest snapshot labelled `agent-harbor-image=oss-hub-x86_64` or
    `agent-harbor-image=oss-hub-arm64` (amended M5: Hetzner snapshots have no names; the label
    values are provisional until the image pipeline publishes them).
- **Provisioned Resources**:
  - Hetzner Cloud Server (`cpx21` `x86_64` or `cax21` Ampere `arm64`) with a primary IPv4
    created first (amended M5: the address is then known before the server, so it leads
    `AH_TLS_SANS` as on AWS; it is not deleted with the server).
  - Hetzner Cloud Volume (`100 GiB`, `automount = false`, not formatted by Hetzner; the guest's
    `ah-hub-volume-mount.service` finds it by label `ah-data` or by
    `/dev/disk/by-id/scsi-0HC_Volume_*`, creates an `ext4` file system labelled `ah-data` only
    when the device holds no file system or partition table, and mounts it at `/var/lib/ah`
    on every boot; amended M5). The Terraform module sets `prevent_destroy` on the Volume,
    and deleting the server never removes it.
  - Hetzner Cloud Firewall allowing TCP `22` (a required source range), `80`, `443`, and UDP
    `9443`.

### 5. DigitalOcean

- **Artifacts**:
  - DigitalOcean 1-Click Droplet Marketplace image definition (`packaging/cloud-launchers/digitalocean/packer.pkr.hcl`).
    Amended M5: it builds from an Ubuntu LTS base and installs the release `.deb` (pinned by
    SHA-256) with the mount unit and the MOTD, not with a Nix image builder; the package
    is an input (`hub_package_url`), so what the image contains is provisional.
  - First-boot interactive MOTD (`motd/99-agent-harbor-hub`) and login prompt
    (`motd/ah-hub-onboarding.sh`) that explain `sudo ah server bootstrap-token` and
    `ah login --server https://<address> --bootstrap-token <token>`, and a `doctl` one-liner
    (`packaging/cloud-launchers/digitalocean/README.md`).
  - Terraform module: `packaging/cloud-launchers/terraform/digitalocean/`.
- **Provisioned Resources**:
  - Droplet (`s-2vcpu-4gb` default, `x86_64` only: Droplets have no Arm sizes) + attached
    DigitalOcean Block Storage Volume (`100 GiB`, no initial file system) mounted at
    `/var/lib/ah` by the same `ah-hub-volume-mount.service` (glob
    `/dev/disk/by-id/scsi-0DO_Volume_*`) + Cloud Firewall (TCP `22` from a required range,
    `80`, `443`, UDP `9443`, explicit outbound rules) + Reserved IP, which leads
    `AH_TLS_SANS`. The Terraform module sets `prevent_destroy` on the volume.
  - Recovery onto a retained volume (§ Recovering a hub onto a retained data volume) takes the
    volume's ID, `existing_data_volume_id`, and its name, `existing_data_volume_name` (empty means
    `<name>-data`): the provider's volume data source looks a volume up by name and region, so
    the module checks the region by finding that name in `region` and comparing the ID.

### 6. Oracle Cloud Infrastructure (OCI)

- **Artifacts**:
  - OCI Resource Manager Stack archive (`packaging/cloud-launchers/oci/stack.zip` built from
    `packaging/cloud-launchers/oci/main.tf`, `schema.yaml` and a copy of
    `packaging/cloud-launchers/terraform/oci/` as `module/`; amended M4: the resources live once,
    in the module, and `main.tf` is the stack's thin root) powering the **Deploy to Oracle
    Cloud** 1-click button. `schema.yaml` renders the Console form: dropdowns for the
    compartment, the shape and the SSH public key, and an optional public domain with the
    ACME email.
  - Supports `VM.Standard.A1.Flex` (`arm64`, 2–4 OCPUs, 12–24 GiB RAM — compatible with OCI Always
    Free tier) and `VM.Standard.E4.Flex` (`x86_64`, the default). The image is the custom image
    `agent-harbor-oss-hub-x86_64` or `agent-harbor-oss-hub-arm64` (looked up by display name in
    the compartment, or given as an OCID; provisional until the image pipeline publishes it).
  - _Amended 2026-11-23 (M6; decision, item C; the drafted wording awaits the
    operator's review):_ the OCI launcher stays **unlisted**: no README link, marketplace entry or
    other public listing names it as available until the stack and the image have been tested on a
    real tenancy. That test and the tenancy's credentials are an external item, recorded in the
    milestone next to the other credentials. Oracle documents BIOS boot for custom Linux images,
    while the appliance image is a UEFI image, so OCI may refuse or fail to boot it; the same
    caveat is why the OCI row of `publish-images.sh` stays a plan only.
- **Provisioned Resources**:
  - Compute instance + Block Volume (`100 GiB`, at least `50 GiB`, paravirtualized attachment
    at `/dev/oracleoci/oraclevdb`, mounted at `/var/lib/ah`) + VCN + Internet Gateway + Security
    List opening TCP `22` (a required source range), `80`, `443`, and UDP `9443`. The Terraform
    module sets `prevent_destroy` on the volume (a Resource Manager Destroy job therefore
    refuses until the volume is removed from state on purpose); terminating the instance never
    removes it.
  - The first-boot document is the instance's `user_data` metadata (base64). OCI assigns the
    public address after launch and offers no way to name it in advance, so it cannot lead
    `AH_TLS_SANS` as on the other clouds (amended M4): the certificate covers the public address
    only when it is listed in `tls_extra_sans` (a reserved public IP the operator created and
    assigned), and a public domain with ACME needs no address at all.

---

## Release Pipeline & Documentation

(Added by M6; the section is an amendment awaiting human approval.)

A release tag (`v<major>.<minor>.<patch>[-<pre>]`) runs
`.github/workflows/cloud-launcher-release.yml`, which assembles, with
`packaging/cloud-launchers/release/build_release_artifacts.py`, the artifacts the
launch buttons load:

- `stack.zip`: `oci/main.tf`, `oci/schema.yaml` and a copy of `terraform/oci/` as `module/`,
  reproducible byte for byte (sorted entries, fixed timestamps);
- `cloudformation.yaml`, `azuredeploy.json` and `deployment.yaml`: verbatim copies of the AWS,
  Azure and GCP templates (_amended 2026-11-23_: `deployment.yaml` leaves this list when the
  Deployment Manager template is dropped, § 2 GCP; whatever the replacement adds is listed beside
  it when it exists);
- `image-manifest.json` (schema `agent-harbor.cloud-launchers.image-manifest.v1`): the release
  tag, one row per provider and architecture (`ref` is the image the launcher resolves, the
  `LAUNCHER_IMAGES` mapping; `id` is the published image's id, `null` until the image pipeline
  publishes it), the artifact names and each provider's entrypoints. The copy committed at
  `packaging/cloud-launchers/image-manifest.json` is the `unreleased` manifest and is generated;
- `SHA256SUMS`.

The manifest is the release's record of the image ids. The templates still resolve images by the
names of the Provider-Specific sections (SSM parameter, image family, gallery definition, display
name, label selector); the feed described in the amendment below is the only way an id reaches a
template default.

_Amended 2026-11-21 (M6; approved 2026-11-26 by operator):_ the feed from published ids to the manifest and the
template defaults is offline and runs from an ids file, so it is tested with fixture ids and the real
publication stays external. `build_release_artifacts.py --apply-ids <file>` (in place) and `--ids <file>`
(at assembly) read a JSON file of schema `agent-harbor.cloud-launchers.image-ids.v1`: `release` and
`images`, one `{provider, arch, id}` row per manifest row, `id` an opaque provider string or `null`
(AWS an AMI id, GCP an image self-link, Azure a Community Gallery image version of the row's own
gallery and definition, OCI an image OCID, Hetzner a snapshot id, DigitalOcean a numeric image id;
ASCII, with no quote, backslash or whitespace). The tool refuses, and writes nothing, on an unknown
schema, an unknown, missing or duplicate row, a badly formed id, a partial file (some ids null, some
not), ids with the release `unreleased`, or a template default that is neither the committed value nor
an id. It then writes `image-manifest.json` with the ids filled in (still byte-reproducible) and
rewrites the defaults of the templates that take an id. Two do, both the `x86_64` row because one
variable serves both architectures with the default machine type's: `terraform/azure` `image_id` and
`terraform/digitalocean` `image`. The name-based resolution (SSM parameter, image family, display name,
label selector) is never removed and is what every template uses when no ids are applied: an all-null
file restores the committed files byte for byte. No other template takes an id by default:

- AWS resolves through the SSM parameter that the release updates, so the tool prints the
  `aws ssm put-parameter ... --value <ami>` for the external publish step instead of editing the
  template; GCP finds the image through its family, which creating the image advances.
- `azure/azuredeploy.json` is `bicep build` output that carries a `templateHash` only the compiler
  computes, and the validation gate requires it to equal `main.bicep`'s build byte for byte, so
  neither file is edited; the id is recorded and printed as the `imageId` parameter to pass.
- An OCI image OCID is per region and a Hetzner snapshot id per project, so a default in a published
  template would be wrong for every other user; they are recorded in the manifest and printed as the
  `image_ocid` / `image_id` value to pass. The arm64 rows likewise.

`publish-images.sh --dry-run` ends its plan with this step.

Publishing an appliance image (uploading it, registering it, updating the SSM parameter or image
family, the gallery version, the marketplace listing) needs the provider's credentials and a built
image. It is an operator or release-environment step:
`release/publish-images.sh --dry-run` prints the plan per provider and architecture and has no
other mode.

_Amended 2026-11-23 (M6; operator decision, items Q2 and Q4; technical decision by the campaign manager, item Q3; the drafted wording approved 2026-11-26 by operator; **implemented in
`.github/workflows/cloud-launcher-release.yml` (job `oss-hub-images`) on 2026-11-23; the arm64 leg is
gated off by the repository variable `OSS_HUB_IMAGE_ARM64` until the `eph-linux-arm64` facts below are
verified; "attached to the release" was first implemented as workflow artifacts of the tag run and,
from 2026-11-26, as release assets of the `attach-release-checksums` job below; nothing has run on CI**):_
the sentence "The workflow assembles artifacts and prints the plans; it does not build or publish an
image, attach release assets, or hold credentials" is replaced. **The release workflow builds the
images; publishing them to the providers is the external step.** The workflow gains one job, run on
release-tag pushes only (`v<major>.<minor>.<patch>[-<pre>]`, never on a branch, a pull request or a
manual run of an untagged ref):

- It builds the OSS Hub images for `x86_64-linux` and `aarch64-linux`: the UEFI qcow2 and the
  provider formats of `packages.<system>.ah-oss-hub-images-release` (§ Appliance image below), and
  the `SHA256SUMS` of that directory. The `ah` inside the image is the **release-channel** `ah` of the
  tag being released, not a development build.
- **Secrets allow-list.** The image job (`oss-hub-images`) may hold exactly: the credentials that mint
  a read-only token for checking out the repository (the GitHub App's ID and private key,
  `CI_TOKEN_PROVIDER_APP_ID` and `CI_TOKEN_PROVIDER_PRIVATE_KEY`, which can only mint a token with
  `permission-contents: read`), and the attic binary cache's pull token and push token
  (`ATTIC_PULL_TOKEN`, `ATTIC_TOKEN`): four secrets. It holds no provider credential of any kind (no
  AWS, GCP, Azure, OCI, Hetzner or DigitalOcean secret, no marketplace token) and no token that can
  write to the repository, its releases or its packages: its workflow permission is `contents: read`.
  A Rust test pins this allow-list: it reads the workflow and fails when any job names a secret
  outside it, when the secrets appear outside the image job, or when the image job holds a token with
  write permission other than the attic push token. _Amended 2026-11-26 (decision I; approved
  2026-11-26 by operator):_ the four names are the "read-only checkout token" of
  this paragraph, accepted as they are (earlier text said "a read-only token", which two of the
  four secrets mint); no change to the workflow.
- **The release assets are attached by a second job.** _Amended 2026-11-26 (decision H; approved
  2026-11-26 by operator):_ the checksums are real GitHub Release assets, attached
  by a small separate job, `attach-release-checksums`, which holds `permissions: contents: write`
  and **no secret at all** (it authenticates with the run's own `github.token`, narrowed by that
  job-level permission): no attic token, no checkout token, no provider credential, no checkout and no
  build. It runs on release-tag pushes only, after the `artifacts` and `oss-hub-images` jobs, downloads
  their workflow artifacts and uploads, with `gh release upload` and nothing else, the launcher
  artifacts (`stack.zip`, the templates, `image-manifest.json` and their `SHA256SUMS`) and the image
  `SHA256SUMS` of each architecture as `SHA256SUMS-images-<system>`. It never creates, edits or
  deletes a release (publish-release.yml creates it from the same tag push, and the job waits for it,
  at most 20 minutes). So the workflow has two jobs of two kinds, and neither holds both powers: the
  image job reads secrets and can not write a release, the attach job writes a release and can read
  no secret. The Rust test pins both jobs: the attach job's one permission and its absence of
  secrets, checkout, cache and provider words, and its upload-only commands, and for every other job
  the absence of any write permission.
- **Where the images go.** The built images are pushed to the attic cache. Only their checksums (the
  `SHA256SUMS`) are attached to the release, together with the artifacts above; the image files are
  not release assets, and a provider publisher fetches them from the cache.
- **The arm64 leg runs on the arm64 builder defined in the `infra` repository, runner class
  `eph-linux-arm64`**: an ephemeral Tart Linux VM on the Apple-silicon host `m3`, per the
  Ephemeral Runner Fleet runbook of `metacraft-labs/infra`. **UNVERIFIED:** that runbook says nothing
  about Nix, `/dev/kvm` or attic access in that guest. Whether the guest has Nix installed, KVM
  (the image build and the NixOS VM tests need it), enough disk and cores, and a reachable attic,
  and whether the attic cache already holds `packages.aarch64-linux.ah`, is not known. The question
  for whoever owns `m3` is: run `uname -m; command -v nix; ls -l /dev/kvm; df -h /; nproc` in a
  guest of that class and say whether the attic cache holds `packages.aarch64-linux.ah`. The
  `x86_64` leg uses the Linux runner classes of the same runbook and has no such open question.

Credentials for publishing stay outside the workflow, so "the workflow holds no provider credential"
and "publishing is external" are the same rule.

_Amended 2026-11-21 (M6; approved 2026-11-26 by operator):_ the NixOS appliance image is a Nix output of this
repository. `nix/ah-oss-hub-appliance.nix` composes `ah-fleet-hub.nix` (which configures the load
balancer and PostgreSQL), cloud-init and sshd on a 20 GiB ext4 root, with `/var/lib/ah` mounted from
the volume labelled `ah-data` (`nosuid,nodev`, and an absent device does not stop the boot). `nix/ah-oss-hub-images.nix` exposes
`nixosConfigurations.ah-oss-hub-<system>` for `x86_64-linux` and `aarch64-linux`, and
`packages.<system>.ah-oss-hub-image`, a UEFI qcow2 disk image, which the release job
builds with `nix build .#ah-oss-hub-image` on a host of the image's architecture. Its fleet URL for
executors is the first address of `AH_TLS_SANS`.

_Amended 2026-11-22 (M6; approved 2026-11-26 by operator):_ the sentence "Conversion to each provider's import
format (raw, fixed VHD, GCE tarball) is not built" is replaced by the following. The provider
disk formats are plain file conversions of that one qcow2 (`nix/image-formats.nix`), with no second
evaluation of the NixOS configuration, so there is still one image per architecture: AWS the raw
disk, Azure a fixed VHD whose virtual size is a whole number of MiB, GCP a gzip tarball whose one
member is named `disk.raw`, OCI the qcow2 itself and Hetzner the raw disk compressed with xz. They
are `packages.<system>.ah-oss-hub-image-{aws,azure,gce,oci,hetzner}`, and
`packages.<system>.ah-oss-hub-images-release` collects all five and a `SHA256SUMS` in one directory
under the names `ah-oss-hub-<x86_64|arm64>.{raw,vhd,tar.gz,qcow2,raw.xz}`, which are the names
`publish-images.sh --dry-run` prints. The conversions are checked on a 64 MiB synthetic disk
(`checks.<system>.ah-oss-hub-image-formats-test`); that a provider accepts and boots the files is
not checked offline. AWS documents no ARM64 and no NixOS support for `import-image` and OCI
documents BIOS boot for custom Linux images while the appliance boots by UEFI, so those two routes
may refuse the image (milestone M6, Implementation Notes, PROVIDER DISK FORMATS).

_Amended 2026-11-21 (M6; decision A):_ this paragraph previously said that the image has one
database profile (chosen at build time, not by the first-boot parameters) and one TLS mode, the
internal CA, that it therefore does not read `/etc/ah/hub-launcher.env`, and that
`ah-oss-hub-postgresql-<system>` configurations and `ah-oss-hub-image-postgresql` packages exist
beside it. Those statements become false when decision A lands and are replaced by the following.
There is **one image per architecture** (the two outputs above and nothing else). The image carries
every TLS mode and both database profiles, and its selection unit reads `/etc/ah/hub-launcher.env`
at first boot and chooses among them (§ Runtime Selection of TLS Mode and Database (Appliance
Image) §1 to §6). The PostgreSQL variant is retired (§7 of that section) and the repository's flake
no longer defines it (milestone M6, Implementation Notes, RUNTIME SELECTOR STAGE 7).

`README.md` and `docs/guides/self-hosted-cloud-launchers.md` carry a launch link per cloud
(AWS Launch Stack, Google Cloud Shell, Deploy to Azure, Deploy to Oracle Cloud; Hetzner and
DigitalOcean have none; the Oracle link is to be unlisted until tested on a real tenancy, § 6) and a Terraform quickstart per cloud. Links that load a release artifact
(`releases/latest/download/<artifact>`) are marked provisional until a release publishes it;
CloudFormation's Launch Stack additionally needs the template mirrored to S3.

---

## Health Check & Operational Verification

Every deployed appliance exposes:

- `GET /api/v1/healthz`: the liveness probe the REST server serves today
  (`handlers::health::health_check`, [`REST-Service/API.md`](REST-Service/API.md) § Health and
  Version). It is public (no authentication, no tenant) and returns `200 OK` with the JSON
  `{ "status": "ok", "timestamp": "<RFC 3339 time>" }` and nothing else. It is the endpoint a load
  balancer, a launcher's wait loop and `ah login` may probe, and its body MUST stay free of
  deployment facts, because anyone who can reach port `443` can read it.
- `GET /api/v1/server/status` (**proposed path and wording; approved 2026-11-26 by operator**): the authenticated
  detail endpoint. It requires the same credentials as the rest of the API (the shared API key,
  the owner key or a session) and returns `200 OK` with the JSON
  `{ "status": "ok", "edition": "oss", "deployment_mode": "single-user", "bootstrap_redeemed": true|false, "storage_mounted": true|false }`;
  an unauthenticated call is `401`. `edition` and `deployment_mode` describe the build and its
  configuration, `bootstrap_redeemed` is whether `/var/lib/ah/bootstrap/redeemed.marker` exists and
  `storage_mounted` whether `/var/lib/ah` is a mountpoint of its own. The path follows the REST
  server's conventions: resources are nouns under `/api/v1` (`/platform/capabilities`, `/version`,
  `/readyz`), and only the probes `/healthz`, `/readyz`, `/version` and the OpenAPI document are
  exempt from authentication (`auth_middleware`); every other route, including this one, is
  authenticated without a new exemption, which is why the detail does not go on `/healthz`.
  Not implemented: implementation is test-first after this wording is reviewed.
- `ah server healthcheck` (M7, approved 2026-11-29 by operator): the hidden local probe of the
  hub's container image; it performs the `GET /api/v1/healthz` above against the local listener,
  verifying the internal root, and exits `0` only on `200` with status `ok`
  ([CLI/server.md](CLI/server.md#ah-server-healthcheck-hidden-m7-approved-2026-11-29-by-operator)).
- `ah server status` (run locally on the appliance): verifies that `/var/lib/ah` is a separate
  mountpoint, checks SVID CA certificate validity, confirms SQLite/PostgreSQL connectivity, and
  reports connected fleet executors (the selection block, the certificate expiry and the connectivity
  of the selected database are implemented, M6 stage 6; the mount check, the SVID CA validity and the
  executor count are not yet printed). It finds the hub's `server.pid` in `$AH_HUB_STATE_DIR` (else
  `/var/lib/ah`) when the user's standard PID file does not exist
  ([`CLI/server.md` § `ah server status`](CLI/server.md#ah-server-status)), so `sudo ah server status`
  works on an appliance without any environment.

_Amended 2026-11-23 (M6; operator decision; the drafted wording awaits the
operator's review):_ earlier versions of this section and of § Runtime Selection named
`GET /api/v1/health` and gave it the four deployment fields. The REST server has no such route:
`/api/v1/healthz` is the real public endpoint and answers `{status, timestamp}` only. The operator
decided to keep it that way and to put the detail fields on an authenticated endpoint, above.

_Amended 2026-11-21 (M6; decision A):_ on the appliance image `ah server status` reports the
selection (the resolved TLS mode and its certificate expiry, the database backend, the recorded
choice and any drift of the env file, or the message of a refused selection) and checks
connectivity to the selected database only. `GET /api/v1/healthz` is unchanged. See § Runtime
Selection of TLS Mode and Database (Appliance Image) §3.
