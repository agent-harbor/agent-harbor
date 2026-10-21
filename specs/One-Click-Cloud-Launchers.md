---
title: 1-Click Cloud Launchers & IaC Modules (Self-Hosted OSS Edition)
status: Draft
last_updated: 2026-10-22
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
│   ├── bootstrap-token.hash # Argon2id / SHA-256 verifier of unredeemed initial bootstrap token
│   └── redeemed.marker      # Written atomically when initial admin claims the server
├── api-keys/                (0700, ah:ah)
│   └── <key-id>.hash        # Hashed owner/operator API keys managed by the hub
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
  Uses `/var/lib/ah/db/daemon.sqlite` in `WAL` mode with `synchronous = NORMAL` and automated
  hourly `VACUUM INTO` + `zstd` snapshots under `/var/lib/ah/db/backups/`.
- **`postgresql` (Recommended for single-org teams with 10–250 executors, ≥ 4 vCPU / 8 GiB RAM)**:
  Enables `services.agent-harbor.postgresql` (`nix/nixos-modules/ah-postgresql.nix`) storing
  PostgreSQL 16 data under `/var/lib/ah/postgresql/16/` with PgBouncer transaction pooling and
  `pgBackRest` retention.

---

## Automatic TLS Provisioning

A self-hosted hub requires TLS on both its HTTPS REST/WebUI endpoint (default port `443`) and its
QUIC fleet gateway (default UDP port `9443`, authenticated via the hub's SVID CA). The appliance
supports three TLS modes selected automatically from first-boot parameters (`cloud-init` / stack
inputs):

### Mode 1: Public Domain with Automatic ACME (`tls_mode = "acme"`)

Activated whenever the operator provides a public DNS hostname (`AH_PUBLIC_DOMAIN=ah.example.com`)
and an optional ACME contact email (`AH_ACME_EMAIL=ops@example.com`):

1. The reverse proxy (`ah-load-balancer` / Caddy) binds TCP ports `80` and `443`.
2. Port `80` serves ACME HTTP-01 challenges and redirects all other traffic (`308 Permanent Redirect`)
   to `https://<AH_PUBLIC_DOMAIN>`.
3. Port `443` negotiates TLS 1.3 / TLS 1.2 via Let's Encrypt (HTTP-01 or TLS-ALPN-01) and proxies
   `/api/*`, `/badges/*`, and WebUI routes (including SSE and WebSocket attach upgrades) to the
   local `ah server start` listener on `127.0.0.1:3000`.

### Mode 2: Raw IP or Tailnet Hostname with Internal CA (`tls_mode = "internal-ca"`)

Activated automatically when `AH_PUBLIC_DOMAIN` is omitted (for example, launching on a raw EC2 /
Hetzner IP address or a Tailscale / NetBird tailnet IP):

1. On first boot, `ah-hub-first-boot.service` generates a dedicated TLS Root CA
   (`/var/lib/ah/identity/tls-internal/root-ca.crt`) and a leaf certificate carrying Subject
   Alternative Names (SANs) for the instance's public IPv4/IPv6 addresses, private VPC IP, and
   discovered hostname.
2. The SHA-256 SPKI fingerprint of `root-ca.crt` is encoded directly into the initial bootstrap
   token (`bootstrap_v1_<token>_fp_<sha256>`) so `ah login --server https://<ip> --bootstrap-token ...`
   verifies and pins the hub's TLS root certificate on first contact without insecure
   `--insecure-skip-tls-verify` flags.

### Mode 3: Operator-Supplied Certificate (`tls_mode = "custom"`)

Activated when TLS certificate and private key PEM paths or cloud secret ARNs are passed via
stack parameters.

---

## Initial Admin Bootstrap Token & `ah login --server` Onboarding

To eliminate manual SSH file editing while preventing unauthenticated takeover of newly booted
cloud instances, first-boot initialization uses a one-time cryptographic bootstrap token.

### 1. First-Boot Generation (`ah-hub-first-boot.service`)

When `/var/lib/ah/bootstrap/redeemed.marker` and `/var/lib/ah/api-keys/` are both empty:

1. `ah server bootstrap-token --init --state-dir /var/lib/ah` generates:
   - The durable SVID CA (`/var/lib/ah/identity/ca.crt`, `ca.key`) and token signing key
     (`/var/lib/ah/identity/token.key`) if not already present.
   - A 256-bit cryptographically random one-time bootstrap secret formatted as:
     `bootstrap_v1_<base62_secret>[_fp_<tls_ca_sha256_hex>]`
2. Only the SHA-256 verifier hash (`bootstrap-token.hash`) is persisted to `/var/lib/ah/bootstrap/`
   for verification by `ah-rest-server`; the plaintext token is written with mode `0600` to
   `/run/ah-bootstrap/initial-token` (tmpfs) so `sudo ah server bootstrap-token` can display it.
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
   `ah-cli` verifies that the server's presented TLS certificate chain anchors to the matching
   CA fingerprint and stores the CA certificate under `~/.config/agent-harbor/certs/<server>.crt`.
2. **Atomic Redemption**: `ah-cli` calls `POST /api/v1/auth/bootstrap-token/redeem` with the
   bootstrap token and the workstation's hostname.
3. **Server State Transition**:
   - `ah-rest-server` verifies the token against `/var/lib/ah/bootstrap/bootstrap-token.hash` in
     constant time.
   - It mints the owner's durable `ApiKey` (`ahk_...`), stores its hash under
     `/var/lib/ah/api-keys/owner.hash`, writes `/var/lib/ah/bootstrap/redeemed.marker`, and
     unlinks `/var/lib/ah/bootstrap/bootstrap-token.hash` and `/run/ah-bootstrap/initial-token`.
   - Any subsequent call to `/api/v1/auth/bootstrap-token/redeem` returns `410 Gone`.
   - The response returns the newly minted `api_key`, an initial HS256 access/refresh JWT pair
     (`Self-Hosted-Fleet.md` §3.1), and the hub's fleet QUIC gateway address.
4. **Workstation Configuration & Auto-Enrollment**:
   - `ah login` saves the `[servers.<name>]` catalog entry in `~/.config/agent-harbor/config.toml`,
     stores the session in `SessionStore`, and triggers `ReconcileFleet` so the workstation's
     local daemon immediately self-enrolls (`POST /api/v1/executors/self-enroll`) as the hub's
     first executor.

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
  - Elastic IP (optional when `DomainName` is linked via Route 53 alias/A record).

### 2. Google Cloud Platform (GCP)

- **Artifacts**:
  - Public GCE image family `agent-harbor-oss-hub` (`x86_64` and `arm64` T2A).
  - Google Cloud Console Click-to-Deploy / Infrastructure Manager template:
    `packaging/cloud-launchers/gcp/deployment.yaml`.
  - Terraform module: `packaging/cloud-launchers/terraform/gcp/`.
- **Provisioned Resources**:
  - GCE VM (`e2-standard-2` default) with Shielded VM (Secure Boot + vTPM) enabled.
  - Regional Persistent Disk (`pd-ssd` / `hyperdisk-balanced`, `100 GiB`) attached with
    `auto_delete = false` and mounted at `/var/lib/ah`.
  - VPC firewall rules for TCP `80`/`443` and UDP `9443`.

### 3. Microsoft Azure

- **Artifacts**:
  - Azure Community Gallery image (`AgentHarborOssHub`, Gen2 VM `x86_64` and `arm64`).
  - ARM / Bicep template: `packaging/cloud-launchers/azure/main.bicep` and compiled
    `packaging/cloud-launchers/azure/main.json` powering the **Deploy to Azure** 1-click
    portal button.
  - Terraform module: `packaging/cloud-launchers/terraform/azure/`.
- **Provisioned Resources**:
  - Azure Linux VM (`Standard_B2s_v2` / `Standard_D2s_v5`) with Trusted Launch.
  - Managed Disk (`Premium_LRS`, `100 GiB`, `lun = 0`) mounted at `/var/lib/ah`.
  - Network Security Group + Standard Static Public IP + optional Azure DNS label.

### 4. Hetzner Cloud

- **Artifacts**:
  - Portable Cloud-Init 1-click bundle: `packaging/cloud-launchers/hetzner/cloud-init.yaml`.
  - `hcloud` CLI one-command launcher script: `packaging/cloud-launchers/hetzner/launch-hcloud.sh`.
  - Terraform module: `packaging/cloud-launchers/terraform/hetzner/`.
- **Provisioned Resources**:
  - Hetzner Cloud Server (`cpx21` `x86_64` or `cax21` Ampere `arm64`).
  - Hetzner Cloud Volume (`100 GiB`, `automount = false`, formatted and mounted at `/var/lib/ah`
    by `ah-hub-volume-mount.service`).
  - Hetzner Cloud Firewall allowing TCP `22`, `80`, `443`, and UDP `9443`.

### 5. DigitalOcean

- **Artifacts**:
  - DigitalOcean 1-Click Droplet Marketplace image definition (`packaging/cloud-launchers/digitalocean/packer.pkr.hcl`
    - Nix/systemd image builder).
  - First-boot interactive MOTD & `doctl` one-liner (`packaging/cloud-launchers/digitalocean/README.md`).
  - Terraform module: `packaging/cloud-launchers/terraform/digitalocean/`.
- **Provisioned Resources**:
  - Droplet (`s-2vcpu-4gb` default) + attached DigitalOcean Block Storage Volume (`100 GiB`)
    mounted at `/var/lib/ah` + Cloud Firewall + Reserved IP.

### 6. Oracle Cloud Infrastructure (OCI)

- **Artifacts**:
  - OCI Resource Manager Stack archive (`packaging/cloud-launchers/oci/stack.zip` built from
    `packaging/cloud-launchers/oci/main.tf` and `schema.yaml`) powering the **Deploy to Oracle
    Cloud** 1-click button.
  - Supports `VM.Standard.A1.Flex` (`arm64`, 2–4 OCPUs, 12–24 GiB RAM — compatible with OCI Always
    Free tier) and `VM.Standard.E4.Flex` (`x86_64`).
- **Provisioned Resources**:
  - Compute instance + Block Volume (`100 GiB` paravirtualized attachment mounted at `/var/lib/ah`) +
    VCN + Internet Gateway + Security List opening TCP `22`, `80`, `443`, and UDP `9443`.

---

## Health Check & Operational Verification

Every deployed appliance exposes:

- `GET /api/v1/health`: returns `200 OK` with JSON `{ "status": "ok", "edition": "oss", "deployment_mode": "single-user", "bootstrap_redeemed": true|false, "storage_mounted": true }`.
- `ah server status` (run locally on the appliance): verifies that `/var/lib/ah` is a separate
  mountpoint, checks SVID CA certificate validity, confirms SQLite/PostgreSQL connectivity, and
  reports connected fleet executors.
