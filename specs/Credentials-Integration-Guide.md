<!-- cspell:ignore SIEM keyout kubeconfigs letsencrypt newkey onprem persistentvolumeclaims serviceaccount showcerts tokenreview tokenreviews -->

# Credentials Integration Guide (SC20)

Operator-facing guide for landing Agent Harbor inside an existing
identity / PKI / RBAC / secret-store estate. The doc is organized by
deployment shape, easiest first. Each section walks the prerequisites,
the install steps, the config you actually write, and the things that
go wrong in practice.

This guide complements two normative specs:

- [Executor-Enrollment.md §3](Executor-Enrollment.md#3-identity--authentication-spiffespire--oidc)
  defines the identity / mTLS / OIDC model the server enforces.
- [Credentials-Management.md](Credentials-Management.md) covers
  third-party agent credentials (`ah credentials add codex …`). The
  `ah credentials` CLI is **separate from** server-side identity; this
  guide cross-references it only where launching tasks needs both.

For the gap inventory that motivates the work in this guide see the
companion [Credentials-Integration-Audit.md](Credentials-Integration-Audit.md).

## Choosing your deployment shape

```
                          ┌──────────────────────────────────┐
                          │  How are your identities issued? │
                          └──────────────────────────────────┘
                                       │
       ┌─────────────────┬─────────────┴────────────┬─────────────────────┐
       ▼                 ▼                          ▼                     ▼
   "Just me on    "One company,             "Multiple clouds,        "K8s-native,
    my laptop"     one cloud, one             one Vault/OIDC,         everything is
                   IAM principal"             multiple IAM"           a ServiceAccount"
       │                 │                          │                     │
       ▼                 ▼                          ▼                     ▼
    §1 Local         §2 Small-team             §3 Enterprise            §4 K8s-native
    workstation      single-cloud              mixed-cloud
       (SC2)
                                                       │
                                                       ▼
                                                §5 Nomad-native    §6 Air-gapped / on-prem
```

## 1. Local developer workstation (the SC2 case)

**Goal:** one developer, one machine, no central server. `ah` runs
locally and stores everything under `$XDG_CONFIG_HOME/agent-harbor/`.

### 1.1 Prerequisites

- macOS, Linux, or Windows host.
- Nix-installed `ah` binary (recommended) or a Homebrew / cargo
  install.

### 1.2 Install

```sh
# After `nix profile install` or equivalent:
ah credentials add codex personal   # or claude / cursor / …
ah server start --local             # binds 127.0.0.1 only
```

`--local` mode skips OIDC and mTLS entirely. The REST listener binds
to `127.0.0.1`; only processes on the same UID can talk to it.
Subscription credentials acquired with `ah credentials add` are stored
under `~/.config/agent-harbor/credentials/keys/<account>/<agent>.json`
with mode `0600`.

### 1.3 Config snippet

`~/.config/agent-harbor/config.toml`:

```toml
[server]
mode = "local"
bind = "127.0.0.1:0"   # ephemeral port; clients discover via the
                        # runtime socket in $XDG_RUNTIME_DIR.

[credentials]
default-accounts = { codex = "personal" }
```

### 1.4 Troubleshooting

- **"`ah agent start` cannot find a Codex account"** — run
  `ah credentials list` to confirm the registry has the account
  you expect. The most common cause is a previous `ah credentials
add` run aborted before the verification step; rerun
  `ah credentials add codex personal` and let it complete.
- **"`ah server start` says port already in use"** — a stale
  daemon is around; `ah server status` shows the pid, and
  `ah server stop` clears it.

## 2. Small team / single cloud (single IAM principal)

**Goal:** 2–10 developers, one cloud account, shared `ah server`
hosted on a bastion or a small VM. Use the cloud's native IAM as the
trust anchor.

### 2.1 Prerequisites

- One cloud account (AWS / GCP / Azure / OCI / Hetzner / DO / OVH /
  OpenStack).
- A bastion host with a stable DNS name (`ap.example.com`).
- A TLS cert for that name (Let's Encrypt is fine).
- An API-key file or env var with permissions to launch instances of
  your VM type.

### 2.2 Install

```sh
# On the bastion, as root:
nix profile install nixpkgs#agent-harbor
ah server start \
    --bind 0.0.0.0:443 \
    --tls-cert /etc/letsencrypt/live/ap.example.com/fullchain.pem \
    --tls-key  /etc/letsencrypt/live/ap.example.com/privkey.pem \
    --auth-mode api-key \
    --api-key  "$(openssl rand -hex 32)"   # writes ah-rest-server's AuthConfig
```

For a single-IAM-principal deployment the simplest credential path is
the **per-cloud chain** from `crates/ah-cloud-vm/src/creds.rs`. Pick
which source `ah` should use:

```sh
# On the bastion: AWS via static IAM user
export AWS_ACCESS_KEY_ID=AKIA…
export AWS_SECRET_ACCESS_KEY=…
export AWS_REGION=us-east-1
ah server start … --cloud aws --credentials env

# OR: AWS via an instance-attached IAM role (requires SC20 Phase 3.A)
ah server start … --cloud aws --credentials imds

# OR: GCP service-account JSON
export GOOGLE_APPLICATION_CREDENTIALS=/etc/ah/gcp-sa.json
ah server start … --cloud gcp --credentials file
```

### 2.3 Config snippets

The `--credentials` flag accepts the values from `CredentialSource::parse`:
`env`, `file`, `imds` (alias `iam`, `managed-identity`,
`instance-metadata`), or `auto` for the default chain.

`/etc/agent-harbor/server.toml`:

```toml
[server]
bind = "0.0.0.0:443"
tls-cert = "/etc/letsencrypt/live/ap.example.com/fullchain.pem"
tls-key  = "/etc/letsencrypt/live/ap.example.com/privkey.pem"

[auth]
mode = "api-key"
api-key-env = "AH_API_KEY"

[cloud.aws]
credentials = "auto"      # env → file → imds
default-region = "us-east-1"
```

### 2.4 Developer onboarding

```sh
# On each developer's laptop:
ah login \
    --server https://ap.example.com \
    --identity-provider spiffe \
    --enrollment team \
    --default
ah login --server https://ap.example.com --api-key-file <file holding the shared key>
```

For a team of <10 developers a shared API key is acceptable. Rotate
quarterly by setting a new `AH_API_KEY` and redeploying the bastion.
Above ~10 developers move to §3.

### 2.5 Troubleshooting

- **"all developers see the same task list"** — that is correct in
  single-tenant mode. Multi-tenancy is configured per
  [REST-Service/API.md §"Security and Tenancy"](REST-Service/API.md#security-and-tenancy);
  flip to OIDC + tenant-per-team for separation.
- **"VMs fail to launch with `403 InvalidUserID.NotFound`"** — the
  AWS chain resolved to the wrong account / region. Use
  `--credentials env` and pin via env vars to debug; check
  `AWS_PROFILE` and `~/.aws/credentials` precedence.

## 3. Enterprise / mixed cloud (Vault PKI + OIDC IdP + per-cloud IAM)

**Goal:** real production. Identities come from a corporate OIDC
provider (Okta / Auth0 / Keycloak / Azure AD). Executor identities
come from Vault's PKI engine. Cloud-side credentials come from each
cloud's IAM with per-tenant role assumption.

### 3.1 Prerequisites

- OIDC issuer URL with a published JWKS endpoint (e.g.
  `https://auth.example.com/.well-known/openid-configuration`).
- A Vault cluster reachable from each executor host and from the AH
  server.
- A Vault PKI engine mounted at `pki/` with a role (e.g.
  `ah-executor`) that issues short-lived (≤ 24 h) X.509 certificates.
- Per-cloud IAM roles with the verbs the AH adapter needs (per
  [Cloud-VM-Adapters.md](Cloud-VM-Adapters.md)).
- A central audit-event sink (an SIEM, Loki, a database — anything
  that can ingest the `audit_events` table or the
  `/var/lib/ah/audit.log` append file).

### 3.2 Server install (the access point)

```sh
ah server start \
    --bind 0.0.0.0:443 \
    --tls-cert /etc/pki/ah/server.crt \
    --tls-key  /etc/pki/ah/server.key \
    --oidc-issuer-url https://auth.example.com \
    --oidc-audience  ah-server \
    --rbac-policy    /etc/agent-harbor/rbac.yaml \
    --audit-log      /var/lib/ah/audit.log
```

The `--oidc-issuer-url` flag asks the server to fetch the JWKS
document and validate Bearer tokens against the issuer's keys (SC20
Phase 3.B). `--rbac-policy` points at a YAML / TOML file consumed by
the RBAC engine (Phase 3.C); see §3.4 for the schema.

### 3.3 Executor install (the enrollment-daemon)

```sh
# On every executor host
sudo ah login service enable          # systemd unit comes up dormant
ah login \
    --server https://ap.example.com \
    --enrollment prod \
    --identity-provider vault \
    --identity-vault-addr https://vault.example.com \
    --identity-vault-token  <vault-token> \
    --identity-vault-mount  pki \
    --identity-vault-role   ah-executor \
    --default
```

The Vault-based `IdentityProvider` (SC20 Phase 3.E) authenticates to
Vault, requests a fresh leaf from `pki/issue/ah-executor`, and
schedules renewal at 2/3 of the cert's TTL. The CA chain in the
response feeds the rustls trust store automatically. `ah login` gives
Vault a token (`--identity-vault-token`); it has no option for AppRole or
Kubernetes auth yet.

When SPIRE is preferred (more rotation control, native attestation):

```sh
ah login \
    --server https://ap.example.com \
    --enrollment prod \
    --identity-provider spiffe \
    --identity-spiffe-socket /run/spire/sockets/agent.sock \
    --default
```

### 3.4 RBAC policy

`/etc/agent-harbor/rbac.yaml`:

```yaml
version: 1
roles:
  - name: admin
    description: full administrative access
    allow:
      - { action: '*', resource: '*' }

  - name: developer
    description: launch + read own sessions
    allow:
      - { action: 'session:create', resource: 'project/${principal.project}' }
      - { action: 'session:read', resource: 'session/${principal.sub}/*' }
      - { action: 'session:cancel', resource: 'session/${principal.sub}/*' }

  - name: viewer
    description: read-only on sessions + diffs
    allow:
      - { action: 'session:read', resource: '*' }
      - { action: 'session:diff', resource: '*' }

mappings:
  # Map OIDC group claims to roles.
  - { group: 'ah-admins', role: 'admin' }
  - { group: 'engineering', role: 'developer' }
  - { group: 'ah-viewers', role: 'viewer' }
```

The policy engine resolves the principal's `groups` claim from the
OIDC ID token to a role, then evaluates the role's allow list against
the route's `(action, resource)` tuple. Denials emit an `AuthzFailure`
audit event and return `403 Forbidden`.

### 3.5 Per-cloud IAM (mixed-cloud)

Each cloud adapter resolves credentials through the SC20 Phase 3.A
chain. The operator config file lives at
`/etc/agent-harbor/cloud-creds.toml`:

```toml
[aws]
chain = ["env", "file:/etc/ah/aws-creds", "imds"]
# Optional impersonation:
assume-role = "arn:aws:iam::1234:role/ah-server-prod"

[gcp]
chain = ["impersonate:ah-server@proj.iam.gserviceaccount.com", "file"]

[azure]
chain = ["managed-identity", "env"]

[oci]
chain = ["file:~/.oci/config", "env"]
```

When the chain reaches an `impersonate:` entry, the adapter calls the
cloud's STS-equivalent to obtain a short-lived token scoped to the
target principal. When it reaches a `vault:` entry, the adapter
fetches the credential from the Vault KV store at the configured
mount path. Env-var override: `AH_AWS_CRED_CHAIN=env,file,imds` wins
over the file.

### 3.6 Secret stores

For non-PKI secrets the integration table is:

| Secret store        | Use case                                           | Module                          |
| ------------------- | -------------------------------------------------- | ------------------------------- |
| HashiCorp Vault KV  | per-tenant API keys, agent credentials             | `crates/ah-secret-store/vault`  |
| AWS Secrets Manager | cloud-only deployments where Vault isn't available | `crates/ah-secret-store/aws-sm` |
| GCP Secret Manager  | GCP-native deployments                             | `crates/ah-secret-store/gcp-sm` |
| Azure Key Vault     | Azure-native deployments                           | `crates/ah-secret-store/akv`    |

(The `ah-secret-store` crate is the planned home for these adapters;
today only Vault PKI is partially wired — see
[Credentials-Integration-Audit.md §6](Credentials-Integration-Audit.md#6-secret-stores).)

### 3.7 Audit log shipping

```toml
[audit]
sink = "file"
path = "/var/lib/ah/audit.log"
rotate-daily = true
retention-days = 90
# Also flow events into the local AHR session log so they're
# queryable via the session API:
mirror-to-ahr = true
```

For SIEM ingestion enable the syslog sink:

```toml
[audit]
sink = "syslog"
syslog-facility = "local0"
```

### 3.8 Troubleshooting

- **"401 from `/api/v1/sessions` even with a valid Okta token"** —
  check the `aud` claim. The OIDC middleware rejects when `aud` does
  not match `--oidc-audience`. Pretty-print the JWT with
  `ah debug jwt-decode <token>`.
- **"403 from a route the user should have"** — `ah debug rbac
--principal <sub> --action session:create --resource project/foo`
  replays the policy decision and shows which rule matched (or
  didn't). Audit-event ID is in the 403 response body's
  `policy_decision.event_id` field.
- **"Vault PKI returns 'permission denied' on issue"** — the
  AppRole's policy is missing `pki/issue/ah-executor`. The Vault
  log on the server side shows the exact rejected path.

## 4. Kubernetes-native deployment

**Goal:** run AH inside an existing Kubernetes cluster, using
ServiceAccounts as the trust anchor and the cluster's RBAC to scope
what AH-launched pods can do.

### 4.1 Prerequisites

- Kubernetes 1.24+ (projected ServiceAccount tokens land here).
- A namespace dedicated to AH or per-tenant namespaces.
- OIDC (optional but recommended): the cluster's API server
  configured with OIDC, so user kubeconfigs authenticate the same
  way the AH access point's OIDC middleware does.

### 4.2 Install via Helm

> The chart is not published: no workflow publishes it to `charts.agent-harbor.dev`
> (the host itself was not probed for this draft).
> It deploys the discontinued image `ghcr.io/agent-harbor/agent-harbor`, whose
> `ah` does not accept the chart's arguments
> ([Packaging.md § Discontinued: the Docker image](Packaging.md#discontinued-the-docker-image)).
> The steps below describe the intended install and do not work today.

<!-- Amended for the end-user Docker image discontinuation (D2), approved by Zahary Karadjov, 2026-11-21. -->

```sh
helm repo add agent-harbor https://charts.agent-harbor.dev
helm install ah agent-harbor/agent-harbor \
    --namespace ah-system --create-namespace \
    --set server.oidcIssuerUrl=https://auth.example.com \
    --set server.oidcAudience=ah-server \
    --set executor.identityProvider=k8s_projected_token
```

The Helm chart provisions:

- ServiceAccount `ah-server` in `ah-system` (the access point).
- ServiceAccount `ah-executor` per tenant (created on first task in
  the tenant's namespace, per SC20 Phase 3.D).
- Role + RoleBinding for `ah-executor`:
  - `pods` — `get list create delete patch`
  - `configmaps` — `get create delete`
  - `secrets` — `get create delete` (for bootstrap secret carrier)
  - `services` — `get list create delete`
  - (optionally) `persistentvolumeclaims` — `get create delete`

- A `ClusterRole` for `ah-server` itself: `namespaces` `get create`
  (so it can provision per-tenant namespaces on demand).

### 4.3 The `IdentityProvider::K8sProjectedToken` path

Per
[Executor-Enrollment.md §3.7](Executor-Enrollment.md#37-ephemeral-cloud-vm-enrollment-one-shot-bootstrap-token):

```sh
# Inside the ah-server pod
ah login \
    --server https://ah.ah-system.svc:443 \
    --enrollment in-cluster \
    --identity-provider k8s-projected-token \
    --k8s-audience ah-server \
    --default
```

☐ Planned. `ah login --identity-provider` does not accept
`k8s-projected-token`, and `--k8s-audience` does not exist yet: the
providers it takes today are `spiffe`, `files`, `vault` and `exec`.

The daemon reads the projected SA token from
`/var/run/secrets/tokens/ah-server` (mounted by the Helm chart) and
posts it to `POST /api/v1/executors/enroll` as the `k8s_projected_token`
proof. The server verifies the token against the cluster's TokenReview
API and issues an SVID scoped to the pod's `(namespace, sa)`.

### 4.4 Pointing AH at a pre-existing namespace

If your cluster admin has already provisioned a namespace + RBAC for
AH:

```sh
ah server start … \
    --k8s-existing-namespace ah-prod \
    --k8s-existing-service-account ah-executor
```

AH skips the namespace / SA / Role / RoleBinding provisioning step and
only verifies the SA has the verbs it needs (a self-`SubjectAccessReview`
sequence). On a verb gap the server logs the missing
`(resource, verb)` pair and exits non-zero.

### 4.5 NetworkPolicy

The Helm chart can install a default-deny NetworkPolicy per tenant
namespace, allowing only:

- egress to `ah-server.ah-system.svc:443`
- egress to a configurable allowlist (your container registry, your
  artifact bucket, etc.).

Cross-tenant traffic is blocked at the cluster level.

### 4.6 Troubleshooting

- **"the unattended `ah login` reports `tokenreview.authentication.k8s.io
forbidden`"** — the `ah-server` ServiceAccount needs
  `tokenreviews` `create` on the apiGroup `authentication.k8s.io`.
  The Helm chart bundles this; for hand-rolled installs add it.
- **"executor enrolls but pods never start"** — check the
  `ah-executor` SA has the verbs you actually need. Run
  `kubectl auth can-i create pods --as=system:serviceaccount:ah-prod:ah-executor`.

## 5. Nomad-native deployment

**Goal:** Nomad cluster with Workload Identity (Nomad 1.7+) and ACL
policies. AH server runs as a Nomad service; executors get their
identity from Nomad's signed JWTs.

### 5.1 Prerequisites

- Nomad 1.7+ with Workload Identity enabled.
- ACL bootstrap completed (`nomad acl bootstrap`).
- A Nomad namespace for AH (`nomad namespace apply ah`).

### 5.2 Install AH server as a Nomad job

```hcl
job "ah-server" {
  namespace = "ah"

  group "server" {
    network { port "https" { static = 443 } }

    task "server" {
      driver = "exec"
      config {
        command = "ah"
        args    = ["server", "start",
                   "--bind", "0.0.0.0:443",
                   "--oidc-issuer-url", "https://auth.example.com",
                   "--nomad-workload-identity"]
      }

      identity {
        env  = true
        file = true
      }
    }
  }
}
```

`identity { … }` mints a JWT signed by Nomad's keyring for the task
process; the AH server's `--nomad-workload-identity` flag tells the
enrollment service to accept `nomad_workload_identity` proofs on
`POST /api/v1/executors/enroll`.

### 5.3 ACL policies

`ah-server-policy.hcl`:

```hcl
namespace "ah" {
  policy       = "write"
  capabilities = ["submit-job", "dispatch-job", "read-job"]
}
node {
  policy = "read"
}
```

`nomad acl policy apply ah-server ah-server-policy.hcl`, then bind to
the server's workload identity:

```sh
nomad acl auth-method create \
    -name=ah-workload \
    -type=jwt \
    -token-locality=local \
    -default=true \
    -config @ah-jwt-method.json
nomad acl binding-rule create \
    -auth-method=ah-workload \
    -bind-type=policy \
    -bind-name=ah-server
```

### 5.4 Per-tenant ACL tokens

For multi-tenant deployments mint a separate ACL token per tenant and
inject it via `--nomad-tenant-token-secret <secret-id>` so the server
uses tenant-scoped Nomad API calls.

### 5.5 Troubleshooting

- **"jobs fail to dispatch with `403 Permission denied`"** — the
  policy is missing `dispatch-job`. Nomad's ACL audit log
  (`nomad acl audit`) shows the rejected capability.
- **"workload identity token rejected"** — check `nomad-server`'s
  keyring rotated; the AH server caches JWKS for 5 min by default.
  `ah server reload-jwks` forces a fetch.

## 6. Air-gapped / on-prem (file-based PKI rolled manually)

**Goal:** no internet, no SPIRE, no Vault — bring your own CA.

### 6.1 Prerequisites

- An offline root CA (your existing infrastructure).
- A mechanism to ship per-host cert/key files (Ansible, Salt, Puppet,
  Chef, hand-distribute).

### 6.2 Issue server + executor certs

```sh
# On the offline CA host
openssl req -new -newkey rsa:4096 -nodes \
    -keyout ah-server.key -out ah-server.csr \
    -subj '/CN=ap.example.com'
openssl x509 -req -days 365 -CA root.crt -CAkey root.key \
    -in ah-server.csr -out ah-server.crt

# Per executor
openssl req -new -newkey rsa:4096 -nodes \
    -keyout host1.key -out host1.csr \
    -subj '/CN=host1.executor.example.com'
openssl x509 -req -days 365 -CA root.crt -CAkey root.key \
    -in host1.csr -out host1.crt
```

### 6.3 Install on hosts

```sh
# Server
ah server start \
    --bind 0.0.0.0:443 \
    --tls-cert /etc/pki/ah/ah-server.crt \
    --tls-key  /etc/pki/ah/ah-server.key \
    --executor-trust-ca /etc/pki/ah/root.crt

# Executor
ah login \
    --server https://ap.example.com \
    --enrollment onprem \
    --identity-provider files \
    --identity-cert /etc/pki/ah/host1.crt \
    --identity-key  /etc/pki/ah/host1.key \
    --default
```

`ah login` takes no trust bundle or expected server SAN for an enrollment:
a `files` enrollment verifies the access point under the WebPKI peer policy.

The `FilesIdentityProvider` watches the cert file with inotify /
kqueue; replacing the file is the rotation event. No daemon restart
is needed.

### 6.4 Rotation cadence

Without an automated PKI, set up a cron job that:

1. Generates a fresh CSR on each executor.
2. Posts it (over the existing mTLS QUIC channel) to a CA-signing
   service on the operator's side.
3. Replaces the cert file atomically.

The watcher picks it up on the next inotify event.

### 6.5 RBAC without OIDC

Use API keys with per-team rotation:

```toml
[auth]
mode = "api-key-multi"
api-keys = [
  { key = "AH_API_KEY_TEAM_A", roles = ["developer"], tenant = "team-a" },
  { key = "AH_API_KEY_TEAM_B", roles = ["developer"], tenant = "team-b" },
]
```

The same RBAC policy YAML from §3.4 applies; mappings reference
`api-key` rather than `group`.

### 6.6 Audit log

`/var/lib/ah/audit.log` is append-only, mode `0600`, owned by the
`ah-server` user. Rotate daily with `logrotate`:

```
/var/lib/ah/audit.log {
    daily
    rotate 90
    compress
    notifempty
    create 0600 ah-server ah-server
}
```

For longer retention ship to your existing SIEM via the syslog sink.

### 6.7 Troubleshooting

- **"executors won't connect after cert rotation"** — confirm the
  new cert chain includes the same root the server is using.
  `openssl s_client -connect ap.example.com:443 -showcerts` shows
  what the server presents; compare against
  `openssl x509 -in /etc/pki/ah/host1.crt -text` on the executor.
- **"mTLS handshake fails with `unknown CA`"** — the executor's
  trust bundle is stale; redeploy `/etc/pki/ah/root.crt`.

## Cross-cutting concerns

### Rotation

- **OIDC tokens** rotate on the IdP's clock (typically 1 h). The
  AH middleware caches JWKS for 5 min; flip `--oidc-jwks-cache-ttl`
  to widen or narrow.
- **Executor SVIDs** rotate on the IdP's clock:
  - SPIRE: per the SPIRE agent's policy (default 1 h).
  - Vault PKI: renew at 2/3 of TTL.
  - Files: replace the file; the watcher reconnects.
  - Exec: re-run on `refresh_interval` (default 60 s).

- **Cloud creds** rotate when:
  - Env: the operator updates them.
  - File: the operator updates them.
  - IMDS: the cloud rotates them (every 6 h on AWS, every 1 h on GCP).
  - `vault:`: at the Vault lease TTL.
  - `impersonate:`: at the STS token lifetime (default 1 h).

### Revocation

- **OIDC**: the IdP revokes; the AH middleware honors the next
  JWKS-cache refresh (worst-case `--oidc-jwks-cache-ttl` seconds).
- **Executor identity**: server revokes the executor's enrollment;
  the next SVID rotation fails and the daemon shuts down.
- **API key**: the operator rotates the key + redeploys.

### Multi-server enrollment

A single host MAY enroll with multiple AH servers
(per [Executor-Enrollment.md §2.2](Executor-Enrollment.md#22-multi-server-enrollment-per-executor-multiplexed-inside-one-daemon)).
Each enrollment has its own identity provider; cross-enrollment
isolation is enforced by the daemon. Use this for prod / staging /
developer-workstation overlap.

## See also

- [Credentials-Integration-Audit.md](Credentials-Integration-Audit.md)
  — the gap inventory motivating this guide.
- [Executor-Enrollment.md §3](Executor-Enrollment.md#3-identity--authentication-spiffespire--oidc)
  — the normative identity spec.
- [Cloud-VM-Bootstrap-Wire.md §§4–9](Cloud-VM-Bootstrap-Wire.md#4-canonical-in-guest-read-path)
  — first-boot enrollment wire.
- [Credentials-Management.md](Credentials-Management.md) — third-party
  agent credentials.
- [REST-Service/API.md §"Security and Tenancy"](REST-Service/API.md#security-and-tenancy)
  — REST-layer auth contract.
