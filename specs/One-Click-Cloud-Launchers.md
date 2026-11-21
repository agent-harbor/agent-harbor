---
title: 1-Click Cloud Launchers & IaC Modules (Self-Hosted OSS Edition)
status: Draft
last_updated: 2026-11-14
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
2. **Google Cloud Platform (GCP)** — Public GCE image family + Cloud Console Click-to-Deploy
   (Deployment Manager / Infra Manager) + Terraform module.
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
- Provide zero-touch HTTPS via automatic ACME (Let's Encrypt HTTP-01 / TLS-ALPN-01) when a DNS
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
│   └── backups/             # Hourly zstd-compressed online SQLite/pgBackRest snapshots
├── postgresql/              (0700, postgres:postgres)
│   └── 16/                  # Populated when database_backend = "postgresql" is selected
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
  Enables `services.agent-harbor.postgresql` (`nix/nixos-modules/ah-postgresql.nix`) storing
  PostgreSQL 16 data under `/var/lib/ah/postgresql/16/` with PgBouncer transaction pooling and
  `pgBackRest` retention. PostgreSQL is reachable only over its local socket, so the appliance
  defaults `database.enableSSL` to `false` (_amended 2026-11-14_; the module's own default of
  `true` cannot evaluate without a certificate, and an operator who exposes PostgreSQL sets it back
  with certificate paths). The units are ordered after the volume
  (`RequiresMountsFor=/var/lib/ah`) and the hub starts after PostgreSQL.
  _Amended 2026-11-15 (operator decision, relayed by fm-mgr):_ with `database.backend =
"postgresql"` the hub's own state lives in that PostgreSQL, through the explicitly selected
  **single-owner PostgreSQL** deployment mode described below. (The 2026-11-14 text said the hub's
  state stayed on SQLite pending this decision.)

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

**Where each store lives in this mode** (operator decisions 2026-11-17, relayed by
fm-mgr; `approval: approved 2026-11-17` in the milestone's Spec Changes):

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

### Mode 1: Public Domain with Automatic ACME (`tls_mode = "acme"`)

Activated whenever the operator provides a public DNS hostname (`AH_PUBLIC_DOMAIN=ah.example.com`)
and an ACME contact email (`AH_ACME_EMAIL=ops@example.com`):

1. The reverse proxy (`ah-load-balancer`, nginx) binds TCP ports `80` and `443`.
2. Port `80` serves ACME HTTP-01 challenges and redirects all other traffic (`308 Permanent Redirect`)
   to `https://<AH_PUBLIC_DOMAIN>`.
3. Port `443` negotiates TLS 1.3 / TLS 1.2 with a Let's Encrypt certificate (HTTP-01, through NixOS's
   ACME module) and proxies `/api/*`, `/badges/*`, and WebUI routes (including SSE and WebSocket
   attach upgrades) to the local `ah server start` listener on `127.0.0.1:3001` (the module's
   `rest.port`).

The contact email is required (amended M2): NixOS's ACME module refuses to register an account
without one, so a launcher whose user supplies none must supply its own address. TLS-ALPN-01 is not
offered (amended M2): the nginx and NixOS ACME path validates by HTTP-01 only.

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

## Provider-Specific 1-Click Launchers & IaC Modules

All provider templates live under `packaging/cloud-launchers/` and are tested in CI for schema
validity, Terraform `validate`/`plan` cleanliness, and end-to-end bootstrap payload rendering.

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
  - Google Cloud Console Click-to-Deploy / Infrastructure Manager template:
    `packaging/cloud-launchers/gcp/deployment.yaml`.
  - Terraform module: `packaging/cloud-launchers/terraform/gcp/`.
- **Provisioned Resources**:
  - GCE VM (`e2-standard-2` default) with Shielded VM (Secure Boot + vTPM) enabled.
  - Persistent Disk (`pd-ssd`, `100 GiB`) attached under the device name `ah-data` (the guest's
    `/dev/disk/by-id/google-ah-data`) with `auto_delete = false` and mounted at `/var/lib/ah`.
    The disk is zonal, not regional (amended M3: the hub is one instance, and a regional disk
    needs a replica-zone pair and an instance in one of them; high availability is out of
    scope). Retention: the Terraform module sets `prevent_destroy` on the disk. Deployment
    Manager has no per-resource retain setting, so deleting a deployment deletes the disk unless
    the delete runs with `--delete-policy=ABANDON`; the config says so beside the disk.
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
  `AH_TLS_CUSTOM_CERT_FILE`, `AH_TLS_CUSTOM_KEY_FILE`): the stack parameters that become
  `tls.mode`, `tls.publicDomain`, `tls.acmeEmail` and `tls.custom.*`
  (`LauncherParams::nixos_tls_options` is the one place that mapping lives). The image's
  first-boot unit must read this file to apply the TLS options; that unit is image work
  not yet done, so today the file is the launcher's half of the contract.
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
  Azure and GCP templates;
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

_Amended 2026-11-21 (M6; approval pending):_ the feed from published ids to the manifest and the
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

Publishing an appliance image (building it with Nix, uploading it, registering it, updating the
SSM parameter or image family, the gallery version, the marketplace listing) needs the provider's
credentials and a built image. It is an operator or release-environment step:
`release/publish-images.sh --dry-run` prints the plan per provider and architecture and has no
other mode. The workflow assembles artifacts and prints the plans; it does not build or publish
an image, attach release assets, or hold credentials.

_Amended 2026-11-21 (M6; approval pending):_ the NixOS appliance image is a Nix output of this
repository. `nix/ah-oss-hub-appliance.nix` composes `ah-fleet-hub.nix` (which configures the load
balancer and PostgreSQL), cloud-init and sshd on a 20 GiB ext4 root, with `/var/lib/ah` mounted from
the volume labelled `ah-data` (`nosuid,nodev`, and an absent device does not stop the boot). `nix/ah-oss-hub-images.nix` exposes
`nixosConfigurations.ah-oss-hub-<system>` (the default `sqlite` profile) and
`ah-oss-hub-postgresql-<system>` for `x86_64-linux` and `aarch64-linux`, and
`packages.<system>.ah-oss-hub-image[-postgresql]`, a UEFI qcow2 disk image, which the release job
builds with `nix build .#ah-oss-hub-image` on a host of the image's architecture. The image has
one database profile (chosen at build time, not by the first-boot parameters) and one TLS mode, the
internal CA, so it does not yet read `/etc/ah/hub-launcher.env`; its fleet URL for executors is the
first address of `AH_TLS_SANS`. Conversion to each provider's import format (raw, fixed VHD, GCE
tarball) is not built.

`README.md` and `docs/guides/self-hosted-cloud-launchers.md` carry a launch link per cloud
(AWS Launch Stack, Google Cloud Shell, Deploy to Azure, Deploy to Oracle Cloud; Hetzner and
DigitalOcean have none) and a Terraform quickstart per cloud. Links that load a release artifact
(`releases/latest/download/<artifact>`) are marked provisional until a release publishes it;
CloudFormation's Launch Stack additionally needs the template mirrored to S3.

---

## Health Check & Operational Verification

Every deployed appliance exposes:

- `GET /api/v1/health`: returns `200 OK` with JSON `{ "status": "ok", "edition": "oss", "deployment_mode": "single-user", "bootstrap_redeemed": true|false, "storage_mounted": true }`.
- `ah server status` (run locally on the appliance): verifies that `/var/lib/ah` is a separate
  mountpoint, checks SVID CA certificate validity, confirms SQLite/PostgreSQL connectivity, and
  reports connected fleet executors.
