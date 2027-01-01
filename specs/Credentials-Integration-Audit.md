# Credentials & Permissions Integration Audit (SC20)

This audit walks the end-to-end credentials, identity, and permissions
surface of Agent Harbor against the requirement that AH "drops cleanly
into an existing company cluster with their established IdP / PKI /
RBAC / secret-store practices" (SC20 charter). It records what is
actually wired today, what is stubbed, and what is missing, with code
citations.

The audit deliberately separates **executor enrollment credentials**
(the SPIFFE/PKI material the enrollment-daemon presents to the AH
server) from **third-party agent credentials** (Codex/Claude/Cursor
tokens managed by `ah credentials`). Those surfaces share a CLI prefix
but are otherwise disjoint per
[Executor-Enrollment.md §3.6](Executor-Enrollment.md#36-credential-scope-executor-enrollment-only).

## 1. Identity sources

### 1.1 The `IdentityProvider` trait

Single trait, four implementations:

- `crates/ah-identity-provider/src/lib.rs:1`–`200` — defines
  `IdentityProvider`, `TlsMaterials`, `PeerPolicy` (SpiffeId /
  SanAllowlist / WebPki).
- `crates/ah-identity-provider/src/spiffe_provider.rs` — feature-gated
  (`spiffe`); wraps `WorkloadApiClient` for SVID + trust-bundle
  fetch.
- `crates/ah-identity-provider/src/vault_provider.rs` — feature-gated
  (`vault`); HTTP client against `pki/issue/<role>` with AppRole /
  Token / JWT / Kubernetes auth.
- `crates/ah-identity-provider/src/exec_provider.rs` — runs an
  external command, parses PEM blocks from stdout.
- (built-in) `FilesIdentityProvider` — PEM files on disk with a
  polling watcher.

`crates/ah-identity-provider/src/rotation.rs` provides the rotation
manager that drives `IdentityProvider::watch()` and invokes a
reconnect callback with exponential backoff.

### 1.2 Enrollment registry enum

`crates/ah-enroll-config/src/lib.rs:33`–`50` defines
`IdentityProviderKind` (`Spiffe`, `Files`, `Vault`, `Exec`) — the
on-disk discriminator the daemon branches on.

### 1.3 Production dispatch

The production connector (`ProductionConnector::connect` in
`crates/ah-cli/src/server/enrollment_pool.rs`) dispatches every
`IdentityProviderKind`: `Files` loads the SVID files; `Spiffe` redeems the
bundled bootstrap JWT and then loads the files it persisted (an entry with no
bootstrap source, which would need the SPIRE Workload API, is refused); `Vault` uses
`ah_identity_provider::vault_provider` with the entry's `identity-vault-*`
fields; `Exec` runs `ah_identity_provider::exec_provider` with the entry's
`identity-exec-command`.

### 1.4 Consumers

- **Executor-daemon** (`ah server enrollment-agent`) — the
  `ProductionConnector` above; one identity per enrollment.
- **Server** (`ah server start`) — `crates/ah-rest-server/src/enrollment/svid.rs`
  holds an in-process CA (`SvidIssuer`) that mints leaf SVIDs for
  newly enrolled executors. The CA root is shared with the QUIC
  fleet endpoint per `EnrollmentService::with_svid_issuer`
  (`crates/ah-rest-server/src/enrollment/mod.rs:120`).
- **Cloud adapters** — do **not** use `IdentityProvider`; they hold
  per-cloud API credentials (key id + secret, bearer token,
  kubeconfig). See §4.

### 1.5 Bootstrap JWT producers

- `crates/ah-rest-server/src/enrollment/tokens.rs::BootstrapTokenIssuer`
  — mints single-use, narrow-expiry HS256 JWTs scoped to
  `(vm_id, tenant, project)`.
- `crates/ah-rest-server/src/enrollment/pickup.rs` — second-stage
  pickup tokens (5-min TTL per `DEFAULT_PICKUP_TOKEN_TTL_SECS`).
- `crates/ah-rest-server/src/enrollment/iid.rs` — verifies AWS /
  GCP / Azure instance-identity documents (the `iid_*` enrollment
  methods from §3.7).

## 2. AuthN surfaces

### 2.1 REST ingress

`crates/ah-rest-server/src/auth.rs::auth_middleware` is the sole HTTP
authn middleware. It accepts:

- `Authorization: ApiKey <key>` — constant-time comparison
  (`crates/ah-rest-server/src/auth.rs:107`–`124`).
- `Authorization: Bearer <jwt>` — HS256 only, validates `exp`, optional
  `iss` / `aud` (`crates/ah-rest-server/src/auth.rs:126`–`191`).

Notable properties:

- **HS256 only.** No OIDC / asymmetric algorithms today. The spec at
  [REST-Service/API.md §"Security and Tenancy"](REST-Service/API.md#security-and-tenancy)
  promises "OIDC (Auth0/Keycloak)" — that path does not exist yet.
- **No JWKS fetch / rotation.** A static shared secret is the only
  trust source.
- **Path allowlist for unauthenticated access** is hardcoded:
  `/healthz`, `/readyz`, `/version`, `/docs/*`, `/openapi.json`,
  `/api/v1/openapi.json` (`auth.rs:653`–`658`).
- **`requires_auth()` is false when no key/secret is configured**
  (`auth.rs:236`). The server logs at WARN at start when it is false
  (`AuthConfig::log_startup_summary`, `auth.rs:261`–`285`, called from
  `server.rs:1243`). `ah server start` and the standalone `ah-rest-server`
  binary both refuse a non-loopback REST bind without authentication, by one
  rule (`crates/ah-rest-server/src/auth/bind_policy.rs`, called from
  `crates/ah-cli/src/daemon/runtime.rs` and `crates/ah-rest-server/src/main.rs`).
  The mock server (`bin/mock_server.rs`) serves loopback only. The ACP
  gateway (`acp/gateway.rs`) listens only with a login, on loopback too: only a
  configured key or JWT secret counts, not a multi-tenant deployment
  (`crates/ah-rest-server/src/auth/listener_auth.rs`).

The middleware is wired in `crates/ah-rest-server/src/server.rs:423`–
`440` alongside `tenant_middleware`, `rate_limit_middleware`, and
`sdk_auth_middleware` (the SDK-task-scoped path —
`crates/ah-rest-server/src/sdk_auth.rs`).

### 2.2 QUIC ingress (fleet)

Mutual TLS via `quinn` + `rustls` per
[Executor-Enrollment.md §4.1](Executor-Enrollment.md#41-quic-session).
The server's TLS materials come from the same `EnrollmentService`'s
CA; client cert verification is the gate. There is no separate
"OIDC for executors" path — executors authenticate by presenting
an SVID issued through the enrollment flow.

### 2.3 SDK task-scoped tokens

`crates/ah-rest-server/src/sdk_auth.rs` defines a per-task ULID-scoped
bearer (`AhSdkToken`) that, when present, restricts the request to a
small allowlist of endpoints. This is independent of the OIDC story
above and is invoked after `auth_middleware` has already validated
the bearer signature.

### 2.4 Unguarded paths (audit findings)

- `POST /api/v1/voice/transcriptions` — gated only by body size,
  not by tenant scope (`server.rs:450`–`453`). Practically safe in a
  single-tenant deployment but a multi-tenant deployment that allows
  voice features needs an explicit gate.
- Mock-control endpoints (`mock_control.rs`) are unconditionally
  registered when the binary is built with the `mock-server` feature.
  Production builds disable the feature.

## 3. AuthZ / RBAC

### 3.1 Tenant isolation

`crates/ah-rest-server/src/middleware/tenant.rs` extracts a
`TenantContext` from the JWT `tenant_id` claim (or falls back to a
configured default tenant). Most data-access handlers receive the
context via `Extension<TenantContext>`. This is **isolation**, not
RBAC: a user authenticated for tenant T can do anything within T.

### 3.2 Chat RBAC

`crates/ah-rest-server/src/chat_rbac.rs` implements a narrow
RBAC layer for the external-conversation-routing surface (Telegram /
Slack / etc.), keyed by platform role (`Administrator`, `Owner`, etc.)
and allowlists per workspace. Not generic; not reused for the
HTTP API.

### 3.3 Role claims

The `Claims` struct (`auth.rs:222`–`241`) carries `roles: Vec<String>`
but **no handler reads them** for an authorization decision. The
production code has no per-route role check; the `admin / operator /
viewer` triple mentioned in
[REST-Service/API.md §"Security and Tenancy"](REST-Service/API.md#security-and-tenancy)
is unimplemented.

### 3.4 Conclusion

Beyond tenant isolation, **there is no general RBAC enforcement
layer in the REST server today.** Any authenticated principal with a
valid JWT and matching `tenant_id` can call any endpoint scoped to
that tenant. SC20 needs to ship one (Phase 3.C in the SC20 charter).

## 4. Per-cloud cred chains

`crates/ah-cloud-vm/src/creds.rs:30`–`45` defines `CredentialSource`
(`Env`, `File`, `InstanceMetadata`, `Auto`) and a `CloudCredentials`
trait with the three resolver hooks. Adapter status:

| Adapter        | `CloudCredentials` impl | Env | File | IMDS | Discovery API                                 |
| -------------- | ----------------------- | --- | ---- | ---- | --------------------------------------------- |
| AWS EC2        | yes (`aws.rs:76`)       | yes | yes  | stub | `AwsCredentials::resolve(Auto)` walks chain   |
| GCP Compute    | no                      | —   | —    | —    | `GcpComputeConfig` requires `bearer_token`    |
| Azure          | no                      | —   | —    | —    | `AzureVmConfig::bearer_token` direct          |
| OCI            | no                      | —   | —    | —    | `OciComputeOrchestrator::new` takes raw creds |
| Hetzner        | no                      | —   | —    | —    | `HetznerCloudOrchestrator::new(api_token,…)`  |
| DigitalOcean   | no                      | —   | —    | —    | `DigitalOceanOrchestrator::new(api_token,…)`  |
| OVH            | no                      | —   | —    | —    | direct constructor                            |
| OpenStack      | no                      | —   | —    | —    | `OpenStackConfig` direct fields               |
| Kubernetes pod | no                      | —   | —    | —    | `KubernetesConfig::bearer_token`              |
| KubeVirt       | no                      | —   | —    | —    | `KubeVirtConfig::bearer_token`                |
| Nomad          | no                      | —   | —    | —    | `NomadConfig::token` (ACL token)              |

Observations:

1. **AWS is the only adapter with a credential chain at all.** Every
   other adapter accepts pre-resolved bearer tokens from the caller
   and offers no built-in `~/.config/gcloud/...`, kubeconfig, OCI
   `~/.oci/config`, or `clouds.yaml` discovery.
2. The AWS `resolve_imds` is a stub
   (`aws.rs:175`–`188`); the spec contemplates IMDSv2 IAM-role
   discovery but the code returns `SourceNotConfigured` unless built
   with `--features live-aws`.
3. There is **no operator-facing config file** (`cloud-creds.toml`)
   that lets an operator pin "use file, then env" or "use Vault for
   AWS but env for GCP". Operators are limited to whatever the
   adapter's own `--credentials` flag accepts (today: AWS only).
4. **No Vault-PKI-style "fetch short-lived creds from a secret
   store"** for any adapter. Operators with Vault / AWS Secrets
   Manager / Azure Key Vault as the system of record must export
   credentials to env vars and accept the loss of dynamic rotation.

## 5. K8s + Nomad authz

### 5.1 Kubernetes

`crates/ah-cloud-vm/src/kubernetes.rs`:

- Adapter holds a single `bearer_token` (typically the in-cluster
  ServiceAccount token).
- `create_vm` creates a Pod and a Secret in the configured namespace
  (`KubernetesConfig::namespace`).
- **No Namespace, ServiceAccount, Role, RoleBinding, or
  NetworkPolicy provisioning.** The adapter assumes the operator
  pre-created an empty namespace where the bearer token has full
  pod/secret create/delete rights.
- The created Pod uses the namespace's `default` ServiceAccount.
- **`http.danger_accept_invalid_certs(true)`** (line 87) — the
  in-cluster CA pin from the projected SA-token volume is **not**
  enforced. Operators relying on the in-cluster CA bundle to
  authenticate the API server today are not protected.

### 5.2 KubeVirt

`crates/ah-cloud-vm/src/kubevirt.rs` mirrors the Kubernetes adapter:
same bearer model, same lack of RBAC provisioning, same
`danger_accept_invalid_certs(true)`.

### 5.3 Nomad

`crates/ah-cloud-vm/src/nomad.rs::NomadConfig::token` is the only
auth surface; no Workload Identity bootstrap, no ACL policy
declarations. Operators must provision an ACL token with `job:write`
and pass it in.

## 6. Secret stores

What's wired today:

- **Vault PKI** — the `vault_provider` module
  (`crates/ah-identity-provider/src/vault_provider.rs`) implements
  AppRole / Token / JWT / Kubernetes auth and `pki/issue/<role>`
  request/response parsing with TTL-based renewal; the production
  connector dispatches to it (§1.3).
- **AWS Secrets Manager** — not integrated. AWS adapter consumes
  static IAM credentials.
- **GCP Secret Manager** — not integrated.
- **Azure Key Vault** — not integrated.
- **HashiCorp Vault KV** — not integrated for any non-PKI use.

The `ah credentials` CLI surface
([Credentials-Management.md](Credentials-Management.md)) is an
**agent-credential** registry (Codex/Claude/Cursor login tokens),
stored under `{config-dir}/credentials/keys/`. It uses AES-256-GCM +
Argon2id when encryption is opted-in, with a per-process unlock cache.
It does not talk to any external secret store — credentials are
acquired locally via agent CLIs (`ah credentials add`) and live on
disk under AH ownership. See `crates/ah-credentials/` for the
implementation.

## 7. Audit log

### 7.1 Event types

`crates/ah-local-db/src/models.rs:2136`–`2169` defines `AuditEventType`:

- Sandbox events: `FsAccessDecision`, `ProcessExec`, `NetworkAccess`.
- Security events (M7): `AuthSuccess`, `AuthFailure`, `AuthzFailure`,
  `TenantSwitch`, `RateLimitExceeded`, `ResourceCreated`,
  `ResourceDeleted`, `ApiAccess`.

### 7.2 Storage

`crates/ah-rest-server/src/security_audit.rs::SecurityAuditLogger`
writes events to the `audit_events` SQLite table via
`AuditEventStore` (`crates/ah-local-db`). Tenant-scoped at the SQL
layer.

### 7.3 Emission coverage

Where security events are actually emitted:

- `auth_middleware` — does **not** call the audit logger. JWT
  validation failures return 401 silently.
- `sdk_auth_middleware` — same: no audit emission.
- `chat_rbac` decisions — emit through `channel_inbound`'s logger,
  not into the security audit table.
- Tenant context switches — not audited.

So although the audit-event types and storage exist, **the REST authn
path does not emit them today.** The SC20 audit-log task (Phase 3.G)
needs to wire emission at the middleware layer.

### 7.4 On-disk audit log

There is no dedicated `/var/lib/ah/audit.log` append-only file.
Audit events live only in the SQLite database. Rotation, off-host
shipping, and retention are operator concerns currently solved by
backing up the database.

### 7.5 Retention

`audit_events` is not pruned by any background job in the current
code. The table grows unbounded; this is acceptable for low-volume
deployments but needs a retention policy for enterprise.

## 8. Summary of gaps (input to Phase 3)

| Gap                                                     | Phase | Location                                         |
| ------------------------------------------------------- | ----- | ------------------------------------------------ |
| Per-cloud `CredentialChain` (only AWS today)            | A     | `crates/ah-cloud-vm/src/creds.rs`                |
| OIDC JWT middleware with JWKS validation                | B     | `crates/ah-rest-server/src/auth.rs`              |
| Generic per-route RBAC engine                           | C     | absent — needs new crate or addition to existing |
| K8s/KubeVirt ServiceAccount + Role/RoleBinding gen      | D     | `crates/ah-cloud-vm/src/kubernetes.rs:161`       |
| Auth + authz events emitted into audit log from auth.rs | G     | `crates/ah-rest-server/src/auth.rs:286`          |
| Docs reflect shipped vs planned                         | H     | `specs/Executor-Enrollment.md §3.5`              |
| K8s adapter drops `danger_accept_invalid_certs(true)`   | minor | `crates/ah-cloud-vm/src/kubernetes.rs:87`        |
| Audit-log retention / off-host shipping                 | minor | `crates/ah-local-db/src/models.rs`               |

## See also

- [Executor-Enrollment.md §3](Executor-Enrollment.md#3-identity--authentication-spiffespire--oidc) — the
  identity model this audit is gap-checking.
- [Credentials-Management.md](Credentials-Management.md) — third-party
  agent credentials (out of scope for executor enrollment but shares
  the `ah credentials` CLI surface).
- [Cloud-VM-Bootstrap-Wire.md §§4–9](Cloud-VM-Bootstrap-Wire.md#4-canonical-in-guest-read-path)
  — first-boot enrollment wire (already shipped end-to-end).
- [REST-Service/API.md §"Security and Tenancy"](REST-Service/API.md#security-and-tenancy)
  — what the spec promises to operators (some of it not yet built).
- [Credentials-Integration-Guide.md](Credentials-Integration-Guide.md)
  — the operator-facing companion to this audit.
