<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

---

title: Cloud-VM Adapter Protocol — versioned JSON over stdin/stdout
status: Draft, Phase 2 (CV13)
last_updated: 2026-06-10

---

## 1. Protocol overview

Every cloud-VM adapter is an executable discovered by the AH host
daemon. The daemon and the adapter communicate over a **single JSON
request per process invocation**:

1. The daemon spawns the adapter binary.
2. The daemon writes a single JSON object (the **request**) to the
   adapter's `stdin` and closes the write side.
3. The adapter writes a single JSON object (the **response**) to its
   `stdout` and exits.
4. Free-form diagnostic logging goes to `stderr` (line-oriented;
   captured by the daemon and forwarded to the AH log).

The request object carries an `op` discriminator selecting which
operation the adapter must perform. Every response object carries a
`protocol_version` field (always equal to the version the adapter
implements) and either a `result` payload or a structured `error`
payload — never both.

**One op runs under a distinct streaming invocation contract.**
`watch_events` (§3.10) is a long-lived stream, not a
single-request/single-response call. For that op the daemon does
**not** close the write side after the request: `stdin` stays open
as a control channel, the adapter emits an initial `stream_ready`
frame followed by NDJSON event frames on `stdout`, and the stream
terminates on SIGTERM or an explicit control frame — never on
`stdin` EOF. The single-request/single-response rules in this
section apply to the other twelve ops; §3.10 is authoritative for
the streaming contract.

### Exit codes

Exit codes coarsely classify outcomes; the structured `error.code`
field on the response object is the authoritative source of detail
(see §5). The daemon should rely on the response body when present
and fall back to exit codes only when stdout is empty (adapter
crashed before writing).

| Code         | Meaning                                                                                                                                                                              |
| ------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `0`          | Success; the response carries a `result` payload.                                                                                                                                    |
| `1`          | Structured error; the response carries an `error` payload with `error.permanent: false`. The daemon may retry after `error.retry_hint_ms`.                                           |
| `2`          | Structured error; the response carries an `error` payload with `error.permanent: true`. The daemon must not retry without operator intervention.                                     |
| `3`          | Adapter misconfiguration: missing credentials, missing required env, bad config file. Response _may_ still carry an `error` payload; treated as permanent.                           |
| `4`          | Protocol error: the request did not parse, the `op` is unknown for this adapter, or the request shape failed schema validation. Response carries an `error.code = "protocol_error"`. |
| `>4`, signal | Adapter aborted abnormally (segfault, killed). The daemon must treat the state as unknown and reconcile via `list` on the next opportunity.                                          |

### Logging convention

`stderr` lines may be plain text or a JSON object with at minimum
`{"ts","level","msg"}`. Adapters SHOULD prefix JSON log lines with
`{"adapter":"<name>","ts":…}` so the daemon can de-multiplex them
when multiple adapters run concurrently. Adapters MUST NOT write to
`stdout` other than the single response object.

### `protocol_version` field

The wire format declared by this document is **protocol version 1**.
Every request and every response carries an integer
`protocol_version` field. Adapters MUST reject requests whose
`protocol_version` is unknown to them by responding with
`error.code = "protocol_version_unsupported"` and the highest
version the adapter understands in `error.details.max_version`.

## 2. Versioning and negotiation

The daemon negotiates against an adapter in three steps:

1. **`version` op** — request `{op:"version", protocol_version:1}`.
   The adapter responds with `{protocol_version:N,
adapter_name:"…", adapter_version:"…", supported_protocol_versions:[1, …]}`.
   No cloud-side calls are made; this op MUST be cheap (sub-50 ms)
   and SHOULD NOT require credentials. Used by `which`-style
   discovery and CI sanity checks.

2. **`probe` op** — request `{op:"probe", protocol_version:1, …}`.
   The adapter performs **read-only** cloud-side calls (or local
   inspection in the case of KubeVirt/Nomad) to populate the
   per-deployment capability bits described in §4. The probe op is
   distinct from `version` because runtime capabilities
   (KubeVirt CSI presence, OpenStack microversion, Nomad per-driver
   availability) cannot be known at build time (KS-9 / NM-1 / OS-3).
   The daemon caches the probe result by adapter binary path + auth
   identity and re-probes lazily.

3. **Op dispatch** — having selected a `protocol_version` in the
   intersection of `supported_protocol_versions`, the daemon issues
   ops at that pinned version.

If the daemon needs a feature listed in capabilities (§4) but the
adapter advertised the opposite, the daemon MUST fail fast rather
than issuing the op and parsing a `not_supported` error — this keeps
the unhappy-path latency bounded.

## 3. Operations

This section defines the **canonical op set**. Twelve ops are
mandatory for protocol_version 1; adapters MAY advertise additional
vendor ops via the capabilities block but MUST NOT change the
semantics of the canonical set.

### 3.1 Canonical ops

| Op                | One-line semantics                                                                                                                   |
| ----------------- | ------------------------------------------------------------------------------------------------------------------------------------ |
| `version`         | Identify adapter + protocol versions (§2).                                                                                           |
| `probe`           | Discover runtime capabilities (§2).                                                                                                  |
| `provision`       | Create a new VM and return its identifiers (§3.2).                                                                                   |
| `destroy`         | Stop and delete a VM (or a whole `session_group_id`).                                                                                |
| `list`            | Enumerate VMs visible to the adapter's auth.                                                                                         |
| `attach_disk`     | Attach a volume; do **not** mount inside the VM.                                                                                     |
| `snapshot_volume` | Block-level snapshot of one or more volumes (CV1 item 3).                                                                            |
| `snapshot_vm`     | Image-level snapshot of the entire VM (CV1 item 3 + AZ-5 destructive variant).                                                       |
| `restore`         | Re-create a VM (or in-place restore into `target_vm_id`) from a snapshot.                                                            |
| `get_console`     | Return whatever console artifacts the cloud exposes (OCI-3 multi-shape).                                                             |
| `watch_events`    | Stream async events (spot interruption, eviction, maintenance, capacity throttle) until close (CV1 item 1 / KS-6 / NM-6 / GCP spot). |
| `build_image`     | Publish a new base image from an artifact (DO-3 / OS-5 / CV1 missing-op).                                                            |
| `wait_operation`  | Poll/await an async cloud operation handle returned by an `async: true` request (GCP-2 / OCI-2).                                     |

Together: 13 mandatory ops (twelve user-facing plus the auxiliary
`wait_operation`). The protocol surface deliberately splits the
draft spec's combined `snapshot`/`restore` into two snapshot variants
plus an in-place-restore-aware `restore` (CV1 item 3 + AZ-2). It
adds `watch_events`, `build_image`, `wait_operation`, and `probe`
that the draft did not name.

### 3.2 `provision`

Request shape (TypeScript-style; the canonical machine-readable JSON
Schema is the wire-type battery in
[`crates/ah-cloud-adapter-proto/`](../crates/ah-cloud-adapter-proto/),
not Appendix A — §A is the op↔research-item mapping, not a schema):

```ts
{
  op: "provision",
  protocol_version: 1,
  request_id: string,                          // adapter logs echo this back
  idempotency_key: string,                     // §3.2.4: stable per-attempt key; adapter MUST make provision idempotent under it
  provider_client_token?: string,              // §3.2.4: pass-through to the provider's native idempotency token (EC2 ClientToken, GCP requestId, …) where one exists
  owner_nonce: string,                         // §3.2.4/§11: unforgeable AH-minted proof of ownership, stamped into canonical tags
  async?: boolean,                             // GCP-2: return operation_handle instead of waiting
  image_ref: {
    kind: "concrete" | "family" | "marketplace" | "container_disk" | "url",
    id: string,                                // resolution by kind; see §3.2.1
    architecture?: "x86_64" | "arm64" | "riscv64",
  },
  size_class: string,                          // adapter-specific shape/flavor/instance-type
  locality: Locality,                          // §7
  bootstrap: BootstrapPayload,                 // §3.2.3, replaces ssh_pubkey + user_data
  user_data_extra?: string,                    // optional: caller-supplied cloud-init fragment merged with the AH-rendered bootstrap (e.g. extra Packer-grade write_files); adapter MUST refuse if combined size > the daemon-chosen carrier's max_user_data_bytes (see §4.1)
  tags?: Record<string,string>,                // extra caller KV; MERGED with (never overriding) the mandatory canonical tags of §3.2.4
  ttl?: TtlRequest,                            // §4.2
  session_group_id?: string,                   // AZ-3 / OCI-5 group-lifecycle unit
  network?: NetworkSpec,                       // KS-7 enum
  cost_budget_hint?: { max_hourly_cents?: number },
  reserved?: Record<string, unknown>,          // forward-compat
}
```

Response (sync, `async: false` or omitted):

```ts
{
  protocol_version: 1,
  request_id: string,                          // echoed from request
  result: {
    vm_id: string,                             // adapter-namespaced opaque id
    cloud_resource_uri?: string,               // e.g. arn:..., projects/…/instances/…, /subscriptions/…/virtualMachines/…
    public_ip?: string,
    internal_ip?: string,
    ssh_host_keys?: { algo: string, fingerprint: string }[],
    achieved_image_ref: {                      // GCP-5: deterministic resolution
      kind: "concrete",
      id: string,
    },
    achieved_ttl?: AchievedTtl,                // §4.2
    cost?: CostReport,                         // §4.3
    expires_at?: string,                       // ISO-8601 if TTL enforced cloud-side
    state: "provisioning" | "running",
  },
}
```

Response (async, `async: true`):

```ts
{
  protocol_version: 1,
  request_id: string,
  result: {
    operation_handle: string,                  // opaque to daemon; pass to wait_operation
    expected_terminal_state: "running" | "stopped",
    percent_complete?: number,                 // OCI-2: 0..100
  },
}
```

#### 3.2.1 `image_ref.kind` resolution

| `kind`           | `id` interpretation                                                                                                                                   | Adapter responsibility                                                                                         |
| ---------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------- |
| `concrete`       | The fully-qualified provider id (AMI id, GCE image self-link, Azure ACG version, OCI image OCID, Glance image id, KubeVirt container-disk pull-spec). | Use exactly.                                                                                                   |
| `family`         | A "rolling pointer" (GCE image family, ACG image without `latest`/version, KubeVirt floating tag).                                                    | Resolve to a concrete id; echo it in `achieved_image_ref` (GCP-5).                                             |
| `marketplace`    | A marketplace catalog id.                                                                                                                             | Resolve via marketplace API; surface licensing-accept errors via `error.code = "license_acceptance_required"`. |
| `container_disk` | OCI registry pull-spec for KubeVirt.                                                                                                                  | Use as-is.                                                                                                     |
| `url`            | HTTPS URL to a raw/qcow2/vmdk artifact.                                                                                                               | Adapter MUST refuse if `capabilities.from_url == false`.                                                       |

#### 3.2.2 Network spec (KS-7)

```ts
type NetworkSpec =
  | { kind: 'default' }
  | { kind: 'vpc'; vpc_uri: string; subnet_uri?: string; assign_public_ip?: boolean }
  | { kind: 'pod_ip' } // KubeVirt
  | { kind: 'node_port'; port?: number } // KubeVirt
  | { kind: 'load_balancer'; scheme?: 'internet' | 'internal' }
  | { kind: 'multus'; networks: { name: string; namespace?: string }[] }
  | { kind: 'service_cluster_ip' }; // KubeVirt daemon-side reverse-SSH
```

Adapters that do not support a kind MUST respond with
`error.code = "network_kind_unsupported"`.

#### 3.2.3 `BootstrapPayload` (replaces `ssh_pubkey` + raw `user_data`)

The full payload shape, per-platform wire mapping, in-guest read
paths, payload-too-large fallback, and IMDS-leak guards are
**normative in
[Cloud-VM-Bootstrap-Wire.md](Cloud-VM-Bootstrap-Wire.md)**, which is
the single canonical home of both wire shapes below. This section
gives the protocol-level types and the adapter's responsibilities;
where the two documents restate a field, Bootstrap-Wire wins.

The Stage-1 first-boot channel carries **exactly one** of two
documents, discriminated by their top-level shape:

- a full `BootstrapPayload` (in-band delivery), or
- a `SecondStageDescriptor` (`method: "second_stage"` at the **top
  level**, not nested under `enrollment`) when the rendered payload
  would exceed the carrier's ceiling — see
  [Cloud-VM-Bootstrap-Wire.md §5](Cloud-VM-Bootstrap-Wire.md#5-payload-too-large-fallback-second-stage-fetch).
  The in-guest reader then fetches the full `BootstrapPayload` and
  proceeds identically. `second_stage` is therefore **not** a member
  of the `enrollment.method` union.

```ts
type BootstrapPayload = {
  schema_version: 1;
  vm_id: string;
  tenant_id: string;
  project_id?: string;

  principal: ExecutionPrincipalContext; // §11 of Bootstrap-Wire; epoch-checked at every ingress

  creator: {
    ssh_authorized_key: string; // ephemeral per-VM ED25519 pubkey
    ssh_from_cidrs?: string[]; // restrict authorized_keys "from=" clause
    ssh_user?: string; // default "admin" (Linux) / "Administrator" (Windows)
    purpose: 'break-glass administrative recovery only';
  };

  enrollment:
    | {
        method: 'jwt_token';
        server_url: string;
        server_spiffe_id: string;
        server_tls_pin_sha256: string;
        token: string; // single-use, ≤15min expiry; binds the ExecutionPrincipalContext epoch
        token_jti: string;
        token_expires_at: string; // ISO-8601
        feature_set_hint?: string[];
      }
    | {
        method:
          | 'iid_aws'
          | 'iid_gcp'
          | 'iid_azure'
          | 'iid_oci'
          | 'k8s_projected_token'
          | 'nomad_workload_identity';
        server_url: string;
        server_spiffe_id: string;
        server_tls_pin_sha256: string;
        feature_set_hint?: string[];
      };

  telemetry?: { session_id?: string; trace_id?: string };
};

// Stage-1 stand-in when the full payload exceeds the carrier ceiling.
// Canonical definition: Cloud-VM-Bootstrap-Wire.md §5.
type SecondStageDescriptor = {
  schema_version: 1;
  method: 'second_stage';
  pickup_url: string;
  pickup_token: string; // ≤5min expiry, single-use
  pickup_token_expires_at: string; // ISO-8601
  server_tls_pin_sha256: string;
};
```

Adapter responsibilities at `provision` time:

1. Reject if the rendered payload exceeds the daemon-chosen carrier's
   `max_user_data_bytes` in `capabilities.bootstrap_carriers` (§4.1) —
   the daemon is responsible for switching to the `SecondStageDescriptor`
   (top-level `method: "second_stage"`) before sending.
2. Render the payload into the platform's first-boot configuration
   channel per
   [Cloud-VM-Bootstrap-Wire.md §3](Cloud-VM-Bootstrap-Wire.md#3-per-platform-wire-mapping).
   The adapter MUST NOT alter the JSON content; encoding only.
3. For clouds whose IMDS exposes user-data without authentication
   (`bootstrap_user_data_mutable_in_vm: false` and the platform is
   Hetzner / DigitalOcean / IMDSv1 AWS), set the
   `bootstrap_user_data_imds_leakable: true` capability bit so the
   image's bootstrap script knows to firewall IMDS aggressively.
4. Treat any failure to deliver the bootstrap as
   `PERMANENT_ERROR` — falling back to baked-in secrets is not
   permitted.

#### 3.2.4 Crash-safe lifecycle: idempotency, canonical tags, and the `vm_lifecycle` state machine

Cloud VMs cost money from the instant the provider accepts the call,
so `provision` MUST be crash-safe: a daemon that dies between "cloud
API accepted" and "row durably updated" must be able to recover the
VM on restart rather than leaking it. This requires an idempotency
contract and a shared lifecycle vocabulary, not merely a logged
`request_id`.

**Idempotency.** The daemon supplies `idempotency_key` on every
`provision`. The key is stable across daemon-crash retries of the
same logical attempt (the daemon derives it from
`(tenant_id, session_id, attempt, owner_nonce)` and persists it in
the `vm_lifecycle` row **before** the first cloud call). The adapter
MUST make `provision` idempotent under it:

- If the adapter (or the provider, via `provider_client_token`) has
  already created a VM for this `idempotency_key`, it MUST return that
  VM's identifiers instead of creating a second one.
- Where the provider exposes a native client-token
  (EC2 `ClientToken`, GCP `requestId`, OCI `opc-retry-token`), the
  adapter MUST forward `provider_client_token` into it so the
  provider deduplicates server-side even if the adapter itself
  crashed mid-call.
- The provisioned resource's **name is deterministic**, derived from
  the canonical tags below (e.g. `ah-<ah_tenant>-<ah_session>-<ah_attempt>`),
  so a recovery `list` can find a half-created VM by name even before
  its tags are queryable.

**Canonical tags (mandatory).** Regardless of the optional caller
`tags`, the adapter MUST stamp every provisioned resource with the
canonical set, and MUST NOT let caller `tags` override them:

| Tag              | Value                                                                                                             |
| ---------------- | ----------------------------------------------------------------------------------------------------------------- |
| `ah_tenant`      | `bootstrap.tenant_id`.                                                                                            |
| `ah_session`     | the AH session id (`session_group_id` when present).                                                              |
| `ah_attempt`     | the provisioning-attempt ordinal for this session.                                                                |
| `ah_owner_nonce` | the request's `owner_nonce` — an unforgeable AH-minted value proving AH created this resource (§11 relies on it). |

On clouds whose tag grammar forbids the `_`/`:` characters the
adapter encodes them per §3.4's tag-encoding rules, but the logical
keys above are fixed. `owner_nonce` is never derived from a
user-editable cloud tag; it originates in the daemon's durable
`vm_lifecycle` row (below).

**`vm_lifecycle` state machine.** The daemon persists one row per
provisioning attempt; the adapter never owns this row but its op
results drive the transitions. The schema (the durable projection
the daemon reconciles against) is:

```ts
type VmLifecycle = {
  idempotency_key: string; // primary key
  tenant_id: string;
  session_id: string; // == session_group_id when grouped
  attempt: number;
  adapter: string; // provider name (§12)
  cloud_account: string; // adapter auth identity the row was created under
  owner_nonce: string; // stamped into ah_owner_nonce; ownership proof for §11
  created_by_ah: true; // literal; only AH-created rows exist here
  state:
    | 'planned'
    | 'creating'
    | 'cloud_seen'
    | 'enrolling'
    | 'ready'
    | 'destroying'
    | 'destroyed'
    | 'orphaned';
  vm_id?: string; // filled once the cloud returns it
  cloud_resource_uri?: string;
  deterministic_name: string;
  // Async-operation recovery (§3.2 `async:true` / §3.12 `wait_operation`).
  // Persisted BEFORE the async response is acknowledged so a crash can
  // resume the poll instead of leaking the in-flight operation.
  operation_handle?: string; // opaque handle to pass to wait_operation
  operation_kind?: 'provision' | 'restore' | 'destroy' | 'snapshot';
  operation_deadline?: string; // ISO-8601; reconcile via `list` after this
  last_observed_status?: 'pending' | 'running' | 'succeeded' | 'failed' | 'cancelled';
  updated_at: string; // ISO-8601
};
```

State transitions:

```
planned ──► creating ──► cloud_seen ──► enrolling ──► ready
   │            │             │              │            │
   │            ▼             ▼              ▼            ▼
   └────────► destroying ◄────┴──────────────┴────────► destroying
                  │
                  ▼
              destroyed

(any state whose cloud resource is confirmed lost, or a `creating`
 row whose cloud side cannot be found after the recovery window,
 transitions to ──► orphaned)
```

- `planned` — row persisted; **no cloud call issued yet**. A crash
  here leaks nothing.
- `creating` — the cloud call is in flight under `idempotency_key`.
  A crash here is the dangerous window; recovery re-drives
  `provision` with the same key (idempotent) or `list` by
  `deterministic_name`/`ah_owner_nonce`.
- `cloud_seen` — the provider has acknowledged the resource
  (`vm_id` known), enrollment not yet complete.
- `enrolling` — the in-VM executor is running the
  [Cloud-VM-Bootstrap-Wire.md §9](Cloud-VM-Bootstrap-Wire.md#9-bootstrap-lifecycle-and-handoff-to-the-enrollment-agent-daemon)
  handshake.
- `ready` — executor enrolled and presence-reporting.
- `destroying` / `destroyed` — teardown in progress / confirmed.
- `orphaned` — a resource AH is unsure it still controls; the
  sweeper (§3.4) reconciles it by `ah_owner_nonce`.

**Async-operation durability.** When `provision` (or any op) is issued
with `async: true`, the daemon persists `operation_handle`,
`operation_kind`, `operation_deadline`, and the initial
`last_observed_status` **into the `vm_lifecycle` row before the async
response is acknowledged** — never only in memory. A daemon that
crashes after `provision(async:true)` returns then resumes driving
[`wait_operation`](#312-wait_operation-gcp-2--oci-2) from the durable
handle rather than losing the in-flight operation (and leaking the VM
it is creating). `operation_deadline` bounds how long recovery polls
the handle before it falls back to a `list` reconcile and treats the
attempt as `orphaned`.

Both the sync and async `provision` responses carry the current
`state`; the daemon maps the adapter's `"provisioning" | "running"`
onto `cloud_seen`/`ready` and advances the row. Because
`owner_nonce` and the canonical tags are written at `creating` time,
every later `list`/`destroy` can prove AH ownership without trusting
any editable cloud tag.

**Execution-principal threading.** The `provision` request also
carries the caller's `ExecutionPrincipalContext`
([Cloud-VM-Bootstrap-Wire.md §11](Cloud-VM-Bootstrap-Wire.md#11-execution-principal-context-and-epoch-threading));
its `access_epoch` is checked at this ingress and stamped into the
bootstrap token the adapter renders, so a superseded principal
cannot provision fleet capacity.

### 3.3 `destroy`

```ts
{
  op: "destroy",
  protocol_version: 1,
  request_id: string,
  vm_id?: string,                              // OR session_group_id
  session_group_id?: string,                   // AZ-3: group-scoped teardown (see ownership guard below)
  owner_nonce?: string,                        // REQUIRED whenever session_group_id is set: the ah_owner_nonce the group was created with
  plan_destroy?: boolean,                      // dry-run: compute and return the deletion plan, delete nothing
  force?: boolean,                             // skip graceful shutdown
  async?: boolean,
}
→ {
  plan: DestroyPlan,                           // ALWAYS returned; the only content when plan_destroy=true
  destroyed_at?: string,                       // omitted when plan_destroy=true
  billing_seconds?: number,
  cost?: CostReport,
}
```

Adapters that support group-delete MUST advertise
`capabilities.session_group_destroy: true`.

**Group destroy is ownership-guarded (never tag-trusting).** A
`destroy` scoped by `session_group_id` MUST NOT blanket-delete the
mapped native container (Azure Resource Group / OCI Compartment /
GCP Project / KubeVirt or Nomad Namespace, §11) on the strength of a
cloud tag alone — **an editable cloud tag is never proof of
ownership.** The adapter resolves ownership in one of two modes:

1. **AH-created container.** When the daemon's durable `vm_lifecycle`
   rows (§3.2.4) record `created_by_ah: true` for this
   `session_group_id` with a matching `owner_nonce`, and the request
   carries that same `owner_nonce`, the adapter MAY cascade-delete the
   whole native container.
2. **Pre-existing native container.** When the container predates AH
   (AH placed VMs into an operator's existing Resource Group /
   Compartment / Project / Namespace), the adapter MUST **degrade to
   tag-scoped deletion**: it deletes only the resources inside the
   container that carry a matching `ah_owner_nonce` tag, and leaves
   every other resource — and the container itself — untouched.

The `owner_nonce` in the request MUST match the value the resources
were stamped with at `provision` (§3.2.4). A `session_group_id`
destroy with a missing or mismatched `owner_nonce` is rejected with
`error.code = "owner_nonce_mismatch"` (permanent).

**Mandatory pre-destroy plan.** Every group `destroy` computes a
`DestroyPlan` the caller MUST be able to inspect before anything is
deleted; `plan_destroy: true` returns the plan and deletes nothing.

```ts
type DestroyPlan = {
  mode: 'ah_created_container' | 'tag_scoped'; // which ownership mode resolved
  container_deleted: boolean; // false in tag_scoped mode
  resources: {
    id: string;
    cloud_resource_uri?: string;
    ah_owner_nonce_matched: boolean; // only matched resources are deleted
    action: 'delete' | 'skip_not_ah_owned';
  }[];
  skipped_not_ah_owned: number; // count left untouched
};
```

The adapter MUST delete only resources whose `action` is `delete`
(i.e. `ah_owner_nonce_matched: true`), and MUST surface every skipped
foreign resource in the plan so the daemon can audit that no
operator-owned resource was in the blast radius.

### 3.4 `list`

```ts
{
  op: "list",
  protocol_version: 1,
  filter?: {
    tags?: Record<string,string>,              // AND-combined
    session_group_id?: string,
    state?: ("provisioning" | "running" | "stopped" | "destroying")[],
    older_than?: string,                       // ISO-8601; for sweeper jobs
  },
  page_token?: string,                         // server-side pagination
  page_size?: number,
}
→ {
  vms: [{ vm_id, cloud_resource_uri?, state, tags, session_group_id?,
          created_at, public_ip?, internal_ip?, ttl?: AchievedTtl }],
  next_page_token?: string,
}
```

The adapter **must** transparently handle providers whose tag-filter
predicate count is bounded (DO-5 `tag_query_max_predicates`); the
adapter does client-side fan-out + filter rather than failing.

**Orphan recovery.** `list` is the sweeper's reconciliation surface
for the `orphaned` state of §3.2.4. Filtering by the canonical AH
tags — `ah_owner_nonce` alone, or `{ah_tenant, ah_session}` — MUST
return every resource AH ever stamped, including a half-created VM
whose provisioning attempt crashed before its `vm_lifecycle` row was
finalized. The daemon cross-references the returned
`ah_owner_nonce`/`ah_session` against its durable rows: a resource
with a matching `ah_owner_nonce` and no live row is an orphan the
sweeper reaps; a durable row with no matching cloud resource is a
`creating` attempt whose cloud side never materialized. Because the
`deterministic_name` (§3.2.4) is derivable from the canonical tags,
`list` also recovers orphans on clouds whose tags are not yet
queryable immediately after creation by matching on name.

### 3.5 `attach_disk`

```ts
{
  op: "attach_disk",
  protocol_version: 1,
  vm_id: string,
  disk: { kind: "existing_volume", id: string }
      | { kind: "from_snapshot",    snapshot_id: string,
                                    size_gib?: number }
      | { kind: "create",           size_gib: number,
                                    iops?: number, type?: string },
  device_hint?: string,                        // CV1 item 5: NOT a mount path
}
→ {
  disk_handle: string,                         // adapter-side handle
  device_path?: string,                        // e.g. "/dev/sdb"; informational only
  hot_plug: boolean,                           // KS-8: true if no restart was required
}
```

**Mounting is the in-VM agent's job, not the adapter's.** The
response carries hints (`device_path`); the in-VM agent receives the
mount request out of band over the AH_DAEMON_URL channel (§8).

### 3.6 `snapshot_volume` (CV1 item 3)

```ts
{
  op: "snapshot_volume",
  protocol_version: 1,
  vm_id?: string,                              // optional; can target stand-alone volume
  volume_ids?: string[],                       // OR enumerate explicitly
  label?: string,
  tags?: Record<string,string>,
  async?: boolean,
}
→ {
  snapshots: [{ snapshot_id, volume_id, size_gib, created_at,
                incremental: boolean,
                consistency: ConsistencyLevel }],   // §3.8.1: never stronger than the in-VM agent acknowledged
}
```

### 3.7 `snapshot_vm` (CV1 item 3 + AZ-5 destructive variant)

```ts
{
  op: "snapshot_vm",
  protocol_version: 1,
  vm_id: string,
  label?: string,
  mode: "nondestructive" | "destructive",      // AZ-5: Azure ACG capture is destructive
  visibility?: "private" | "shared" | "community" | "public",  // OS-5
  shared_with?: { accounts?: string[], regions?: string[] },
  async?: boolean,
}
→ {
  image_id: string,                            // ID in image catalog
  source_vm_id: string,
  source_vm_state_after: "running" | "destroyed",   // honest about AZ-5
  brief_downtime_seconds?: number,             // DO-1 capability bit also surfaced
  consistency: ConsistencyLevel,               // §3.8.1: honest snapshot-consistency level
}
```

### 3.8 `restore` (CV1 item 3 + AZ-2 in-place + NM-7)

```ts
{
  op: "restore",
  protocol_version: 1,
  source: { kind: "volume_snapshot", snapshot_id: string,
            target_vm_id?: string,             // attach to existing VM
            device_hint?: string }
        | { kind: "vm_image",        image_id: string,
            target_vm_id?: string }            // AZ-2: in-place rebuild/disk-swap
        | { kind: "machine_image",   image_id: string },
  locality?: Locality,                         // for fresh-VM restores
  size_class?: string,                         // optional override
  async?: boolean,
}
→ ({ vm_id: string, new_vm_id_differs_from_target: boolean,
     restored_consistency: ConsistencyLevel, … }                  // NM-7: restore-is-new is a normal outcome; §3.8.1: surfaces the source snapshot's consistency
   | { disk_handle: string, attached_to_vm_id?: string,
       restored_consistency: ConsistencyLevel })
```

`restore` MUST surface the `consistency` recorded on the source
snapshot as `restored_consistency`, so the caller knows whether the
recovered state is application-consistent or merely crash-consistent
(and may need in-VM log replay / fsck) — the adapter never launders a
crash-consistent snapshot into a stronger claim on restore.

#### 3.8.1 Snapshot quiescence and consistency

A provider-level block snapshot with no in-VM coordination captures
whatever was on disk at that instant — **crash-consistent** at best,
with unflushed application buffers and in-flight writes lost. To let
the daemon obtain stronger guarantees, snapshot ops are bracketed by
two in-VM control operations delivered over the enrollment channel
([Cloud-VM-Bootstrap-Wire.md §9](Cloud-VM-Bootstrap-Wire.md#9-bootstrap-lifecycle-and-handoff-to-the-enrollment-agent-daemon)),
not by the adapter directly:

- **`SnapshotPrepare`** — the daemon asks the in-VM agent to quiesce:
  flush application state, `fsync`/`sync` filesystems, optionally
  freeze filesystems (`fsfreeze`) and pause writers. The agent
  replies with the **highest level it actually achieved**.
- **`SnapshotCommit`** — after the provider snapshot returns, the
  daemon tells the in-VM agent to thaw/resume.

```ts
type ConsistencyLevel =
  | 'application_consistent' // agent quiesced apps AND froze fs before the snapshot
  | 'fs_consistent' // filesystems synced/frozen; apps not app-quiesced
  | 'crash_consistent' // provider snapshot only; no in-VM coordination
  | 'failed'; // quiesce was requested but the agent could not achieve it
```

Normative rules:

1. The `consistency` an adapter reports on `snapshot_volume` /
   `snapshot_vm` MUST NOT be **stronger** than the level the in-VM
   agent acknowledged in its `SnapshotPrepare` reply. An adapter with
   no enrollment-channel path to an in-VM agent MUST report
   `crash_consistent` — it may not assume application consistency.
2. If `SnapshotPrepare` returns `failed` and the caller requested an
   application/fs-consistent snapshot, the adapter MUST either fall
   back to `crash_consistent` and report it honestly, or return
   `error.code = "not_supported"` — never silently overstate.
3. `SnapshotCommit` (thaw) MUST run even if the provider snapshot
   call fails, so a frozen filesystem is never left frozen.
4. `restore` propagates the source snapshot's level as
   `restored_consistency` (§3.8).

### 3.9 `get_console` (OCI-3 multi-shape + AZ-4 expiring URLs)

```ts
{ op: "get_console", protocol_version: 1, vm_id: string,
  shape?: ("text" | "image" | "url" | "ssh")[] }
→ {
  console_text?:        { content: string,                        truncated: boolean },
  console_image?:       { url: string, content_type: string,      expires_at?: string },
  console_url?:         { url: string,                            expires_at?: string },
  console_ssh_command?: string,                                   // OCI: pre-built ssh command
}
```

At least one of the variants MUST be present in `result`; the
adapter populates whichever its cloud supports. AZ-4 expiring URLs
carry `expires_at`.

### 3.10 `watch_events` (CV1 item 1 / KS-6 / NM-6)

```ts
{ op: "watch_events", protocol_version: 1, vm_ids?: string[],
  session_group_id?: string,
  since_cursor?: string }                                         // opaque resume cursor (see below)
```

This is the **one op that runs under the streaming invocation
contract** flagged in §1: it does **not** obey the
single-request/single-response rule. After parsing the request the
adapter keeps `stdin` open as a control channel and streams
**newline-delimited JSON frames** on `stdout`. Two frame kinds share
the stream, discriminated by the `frame` field:

1. **`stream_ready`** — the **first** frame the adapter emits, before
   any event, acknowledging the subscription and echoing the cursor
   the stream resumes from (or `null` for a fresh subscription):

   ```ts
   { frame: "stream_ready", resumed_from_cursor: string | null,
     protocol_version: 1 }
   ```

   The daemon MUST wait for `stream_ready` before treating the
   subscription as live; an adapter that exits before emitting it is
   a failed subscription the daemon retries.

2. **`event`** — one cloud event:

   ```ts
   {
     frame: "event",
     cursor: string,                                              // opaque; monotonic resume token for this subscription
     sequence: number,                                            // gap-detectable per-subscription counter, from 1
     provider_event_id?: string,                                  // cloud-native id for idempotent de-dup across resumes
     ts: string,                                                  // ISO-8601 (informational; NOT the resume key)
     vm_id: string,
     kind: "spot_interruption" | "scheduled_maintenance"
         | "capacity_throttle" | "ip_changed"
         | "state_changed"      | "snapshot_disrupted"
         | "billing_alert"      | "generic",
     details: Record<string, unknown>,
     warning_seconds?: number,                                    // e.g. spot 30 s notice
   }
   ```

The daemon resumes a dropped subscription by passing the last
`cursor` it durably consumed as `since_cursor`; the adapter replays
from just after it. `cursor` is opaque and adapter-defined
(provider watermark, page token, or a synthesized monotonic value) —
resume is **cursor-based, not timestamp-based**, so events sharing a
`ts` are never lost or double-counted at a resume boundary.
`provider_event_id` lets the daemon de-duplicate idempotently when a
resume overlaps; `sequence` lets it detect a gap and re-subscribe
from the last good cursor.

**Termination.** The stream ends on SIGTERM or on a control frame the
daemon writes to the adapter's `stdin`:

```ts
{
  frame: 'stop';
} // graceful drain request
```

On either signal the adapter flushes any buffered events, writes a
single closing frame `{ frame: "stream_end" }`, and exits 0. The
stream MUST NOT terminate on `stdin` EOF alone — under the streaming
contract the daemon holds `stdin` open for the `stop` control frame,
so an EOF is treated as a transport fault, not a clean close. Any
exit without a `stream_end` frame means the daemon re-issues
`watch_events` with the last durably-consumed `cursor` as
`since_cursor`.

### 3.11 `build_image` (DO-3 / OS-5 / CV1 gap)

```ts
{
  op: "build_image",
  protocol_version: 1,
  source: { kind: "url",            url: string, sha256?: string }
        | { kind: "vm",             vm_id: string, mode: "nondestructive" | "destructive" }
        | { kind: "volume_snapshot", snapshot_id: string }
        | { kind: "container_disk", pull_spec: string },
  name: string,
  architecture: "x86_64" | "arm64" | "riscv64",
  visibility?: "private" | "shared" | "community" | "public",     // OS-5
  shared_with?: { accounts?: string[], regions?: string[] },
  replicate_to_regions?: string[],                                // DO-4
  async?: boolean,
}
→ {
  image_id: string,
  family_id?: string,                                             // if the cloud has families (GCE)
  replicated_to: string[],
  size_gib?: number,
}
```

### 3.12 `wait_operation` (GCP-2 / OCI-2)

```ts
{
  op: "wait_operation",
  protocol_version: 1,
  operation_handle: string,
  timeout_seconds?: number,                                       // default 300
}
→ {
  done: boolean,
  percent_complete?: number,                                      // OCI-2 richer than GCE
  state: "pending" | "running" | "succeeded" | "failed" | "cancelled",
  result?: Record<string, unknown>,                               // only when done=true and state=succeeded
  error?: Error,                                                  // only when done=true and state=failed
}
```

## 4. Capabilities

The `probe` op returns a `capabilities` block. Every named bit below
MUST be present (default reasonable values are fine, but the daemon
relies on the schema being uniform). New bits are added by
increasing the protocol version.

### 4.1 Boolean / enum capability bits

```ts
type Capabilities = {
  // §4.2 — TTL enforcement (CV1 / GCP-1 / AZ-1 / OCI-1 / KS-3 / NM-3 / OS-2)
  ttl_enforcement: (
    | 'none'
    | 'in_vm'
    | 'daemon_reaper'
    | 'cluster_cronjob'
    | 'nomad_periodic'
    | 'heat_stack'
    | 'cloud_deallocate'
    | 'cloud_delete'
  )[];

  // §4.3 — Billing / cost
  stop_pauses_billing: {
    value:
      | 'never_monthly'
      | 'next_hour_boundary_hourly'
      | 'never_hourly'
      | 'yes_immediately'
      | 'unknown';
    reference: 'HC-2|OVH-2';
  };
  is_authoritative_cost: boolean | 'per_resource'; // HC-3 / OVH-3
  cost_api_available: boolean; // KS-5 / OS Ceilometer-dead

  // Snapshot / image
  snapshot_disrupts_uptime: { snapshot_vm: boolean; snapshot_volume: boolean }; // DO-1
  snapshot_vm_destructive_only: boolean; // AZ-5
  in_place_restore: boolean; // AZ-2 / Hetzner rebuild / Nova rebuild
  from_url: boolean; // DO-3
  images_are_region_scoped: boolean; // DO-4
  image_visibility_states: ('private' | 'shared' | 'community' | 'public')[]; // OS-5

  // Filtering / tags
  tag_query_max_predicates: number; // DO-5
  metadata_exposes_tags: boolean; // DO-6

  // Disks / hot-plug
  hot_plug_disk: boolean; // KS-8

  // Auth — first-boot enrollment (replaces the legacy in_vm_identity bit
  // which was scoped to the SSH-tunnel callback model). Mapping table
  // and rationale in Cloud-VM-Bootstrap-Wire.md §§3, 7.
  // A provider may expose several first-boot carriers with different
  // ceilings (QEMU: `fw_cfg` ≤ ~32 KiB OR NoCloud ISO unbounded; a cloud
  // that supports both `user_data` and a config-drive/NoCloud path). The
  // daemon picks one carrier (entries in preference order) and reads that
  // carrier's ceiling. Supersedes the former scalar
  // `bootstrap_carrier` + `bootstrap_max_user_data_bytes` pair.
  bootstrap_carriers: {
    carrier: 'user_data' | 'nocloud_iso' | 'shared_folder' | 'fw_cfg' | 'k8s_secret_nocloud';
    max_user_data_bytes: number; // this carrier's hard ceiling (Bootstrap-Wire §3)
  }[];
  bootstrap_user_data_mutable_in_vm: boolean; // Bootstrap-Wire §6 (Azure userData = true; AWS UserData = false)
  bootstrap_user_data_imds_leakable: boolean; // Hetzner / DO / IMDSv1 AWS = true → image firewalls IMDS
  bootstrap_enrollment_methods: (
    | 'jwt_token'
    | 'iid_aws'
    | 'iid_gcp'
    | 'iid_azure'
    | 'iid_oci'
    | 'k8s_projected_token'
    | 'nomad_workload_identity'
  )[]; // §8
  bootstrap_supports_second_stage: boolean; // Bootstrap-Wire §5; false → daemon must keep payload under the user-data ceiling
  bootstrap_requires_human_consent: boolean; // OVH-4
  auth_surfaces: string[]; // OVH-5

  // Deprecated, retained for one protocol version while consumers migrate:
  // the SSH-tunnel callback model from the legacy Dev-VM-Sessions M4 path.
  // New adapters MUST NOT rely on this; use bootstrap_enrollment_methods.
  in_vm_identity?: (
    | 'oidc'
    | 'x509_chain'
    | 'shared_secret'
    | 'k8s_projected_token'
    | 'nomad_workload_identity'
  )[];

  // Network
  network_kinds: (
    | 'default'
    | 'vpc'
    | 'pod_ip'
    | 'node_port'
    | 'load_balancer'
    | 'multus'
    | 'service_cluster_ip'
  )[]; // KS-7

  // Group lifecycle
  session_group_destroy: boolean; // AZ-3 / OCI-5

  // Async / events
  async_supported_ops: string[]; // GCP-2 / OCI-2
  watch_events_kinds: string[]; // CV1 item 1 / KS-6 / NM-6

  // Probe semantics
  runtime_probed: boolean; // KS-9 / NM-1
  per_driver_capabilities: Record<string, DriverCaps> | null; // NM-1 (Nomad qemu vs firecracker)
  microversion: { service: string; pinned: string; supported: [string, string] } | null; // OS-3

  // Free-form extension (forward-compat). Adapters MAY surface
  // vendor-specific bits here; daemons MUST ignore unknown keys.
  ext: Record<string, unknown>;
};

type DriverCaps = {
  available_on_nodes?: number;
  version?: string;
  snapshot?: boolean;
  hot_plug?: boolean;
};
```

### 4.2 TTL request / response

```ts
type TtlRequest = {
  seconds: number;
  requested_enforcement:
    | 'any'
    | 'in_vm'
    | 'daemon_reaper'
    | 'cluster_cronjob'
    | 'nomad_periodic'
    | 'heat_stack'
    | 'cloud_deallocate'
    | 'cloud_delete';
};

type AchievedTtl = {
  seconds: number;
  achieved_enforcement:
    | 'in_vm'
    | 'daemon_reaper'
    | 'cluster_cronjob'
    | 'nomad_periodic'
    | 'heat_stack'
    | 'cloud_deallocate'
    | 'cloud_delete'
    | 'none';
  reason?: string; // e.g. "Heat absent; fell back to daemon_reaper"
  expires_at?: string; // when the adapter knows
};
```

The eight enforcement levels capture the full union of CV1–CV10
findings. `none` is reserved for adapters that refuse to enforce a
TTL at all (the daemon then either takes over with `daemon_reaper`
or rejects the provisioning request).

### 4.3 Cost report

```ts
type CostReport = {
  currency: string; // "USD" | "EUR" | …
  estimated_hourly_cents?: number;
  actual_billed_cents?: number;
  is_authoritative: boolean; // HC-3 / OVH-3 / KS-5
  period_start?: string;
  period_end?: string;
};
```

`is_authoritative=false` means the daemon should reconcile against a
later cost-management API call (the AWS Cost Explorer / GCP BigQuery
pattern). `is_authoritative=true` (Hetzner) lets the daemon skip the
reconcile job.

## 5. Error vocabulary

Every response that is not a success carries an `error` payload:

```ts
type Error = {
  code: ErrorCode;
  message: string;
  permanent: boolean; // CV1 item 4
  retry_hint_ms?: number; // CV1 item 4
  details?: Record<string, unknown>;
};
```

### 5.1 Canonical error codes

| Code                           | Permanent? | Typical cause                                                                                                                             |
| ------------------------------ | ---------- | ----------------------------------------------------------------------------------------------------------------------------------------- |
| `quota_exceeded`               | false      | Per-region vCPU / IP / volume quota hit. Daemon backs off + may retry in another region.                                                  |
| `capacity_unavailable`         | false      | Cloud has no inventory for the requested shape in this zone. Retry in another zone / shape.                                               |
| `auth_failed`                  | true       | Credentials rejected by the cloud (4xx auth).                                                                                             |
| `permission_denied`            | true       | Credentials authenticated but IAM denied the action.                                                                                      |
| `not_found`                    | true       | Referenced `vm_id`/`snapshot_id`/`image_id` does not exist.                                                                               |
| `conflict`                     | false      | Concurrent mutation; daemon should retry after `retry_hint_ms`.                                                                           |
| `transient`                    | false      | 5xx / connection reset / DNS hiccup; retry.                                                                                               |
| `throttled`                    | false      | Cloud-side rate limit hit (Hetzner 3600 req/h, OCI throttle). `retry_hint_ms` honoured.                                                   |
| `not_supported`                | true       | Op is mandatory but the adapter cannot perform it on this cloud (e.g. `snapshot_volume` on Hetzner).                                      |
| `network_kind_unsupported`     | true       | Specific `NetworkSpec.kind` not implemented.                                                                                              |
| `owner_nonce_mismatch`         | true       | Group `destroy` presented a missing/mismatched `owner_nonce`; the adapter refuses to touch resources it cannot prove AH owns (§3.3, §11). |
| `idempotency_conflict`         | false      | A `provision` reused an `idempotency_key` with a different request body than the persisted attempt (§3.2.4).                              |
| `license_acceptance_required`  | true       | Marketplace image requires manual acceptance.                                                                                             |
| `protocol_error`               | true       | Request did not validate against the schema for `op`/version.                                                                             |
| `protocol_version_unsupported` | true       | Adapter does not implement the requested protocol version.                                                                                |
| `bootstrap_consent_required`   | true       | OVH-4: the adapter needs the operator to visit a URL to authorise it. `details.consent_url` populated.                                    |
| `adapter_misconfigured`        | true       | Local config (env vars, files) is missing or malformed.                                                                                   |
| `internal_error`               | false      | Adapter bug / unexpected SDK failure; daemon retries with backoff.                                                                        |

Adapters MAY add cloud-specific codes by prefixing them with
`vendor_<provider>_` (e.g. `vendor_aws_spot_capacity_unavailable`).
Daemons treat unknown codes as `internal_error` for retry logic.

## 6. Auth handshake

Every op except `version` accepts a top-level `auth` object describing
how the adapter authenticates to the cloud. Three canonical shapes:

```ts
type Auth =
  | {
      kind: 'oidc';
      provider: 'aws-sts' | 'gcp-wif' | 'azure-wif' | 'k8s_oidc';
      token: string;
      audience?: string;
    } // GCP-3 / AWS STS / Azure WIF
  | { kind: 'x509_chain'; chain_pem: string; key_pem: string; ca_pem?: string } // OCI-4
  | { kind: 'shared_secret'; value: string; account?: string; region?: string }; // Hetzner / OVH / OpenStack / DO / K8s / Nomad
```

When `auth` is omitted the adapter falls back to its **ambient
identity** (env vars, well-known config files, IMDS). The `probe`
op's response includes `accepted_auth_kinds` so the daemon can
serialise an `auth` block in the shape the adapter knows how to
consume; mismatches yield `auth_failed`.

Because the `auth` block delivers real cloud credentials into a
separate executable, an adapter binary the daemon does not trust is a
credential-exfiltration primitive. In enterprise/hosted mode the
daemon MUST resolve adapters through the pinned, signed allowlist of
[§12.1](#121-trusted-adapter-resolution-enterprise--hosted-mode) and
MUST pass only **short-lived, session-scoped** credentials here —
never a long-lived cloud key or its own ambient identity — so a
compromised adapter is bounded to one session's time-boxed access.

## 7. Locality bundle

```ts
type Locality = {
  region?: string;
  zone?: string; // GCP-4
  availability_zone?: string; // OS-4 (Cinder), AWS AZ
  network_uri?: string; // GCP-4
  subnet_uri?: string; // GCP-4
  compartment_id?: string; // OCI-5
  resource_group?: string; // AZ-3
  project_id?: string; // GCP / OpenStack
  namespace?: string; // KubeVirt / Nomad
  cluster?: string; // KubeVirt / Nomad
};
```

Adapters MUST ignore irrelevant fields silently. Required fields
per-cloud are surfaced via `capabilities.ext.required_locality_keys`
so the daemon can pre-validate.

## 8. In-VM enrollment handshake

When a cloud VM boots, the bootstrap-script → `ah-enroll.service`
→ `ah-agent.service` chain described in
[Cloud-VM-Bootstrap-Wire.md §9](Cloud-VM-Bootstrap-Wire.md#9-bootstrap-lifecycle-and-handoff-to-ah-agent)
brings the executor up. The enroll-service handshake against the
server reuses one of the canonical identity proofs:

| `enrollment.method`       | What the enroll service does                                                                                                                                                                                                                               |
| ------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `jwt_token`               | Posts the single-use JWT from `BootstrapPayload.enrollment.token` to `POST {server_url}/api/v1/executors/enroll`; server validates and returns an X.509 SVID + trust bundle (or registers a SPIRE workload entry the in-VM SPIRE agent then materializes). |
| `iid_aws`                 | Fetches the AWS IMDSv2 identity document, posts to the same endpoint; server validates against AWS's signing certs.                                                                                                                                        |
| `iid_gcp`                 | Fetches a GCE identity token (`service-accounts/default/identity?audience=…`); posts as `Authorization: Bearer …`.                                                                                                                                         |
| `iid_azure`               | Fetches an Azure managed-identity OAuth2 token; posts as `Authorization: Bearer …`.                                                                                                                                                                        |
| `iid_oci`                 | Reads the OCI instance-principal cert chain at `/opc/v2/identity/cert.pem` and key at `/opc/v2/identity/key.pem`; presents them via mTLS to the enrollment endpoint.                                                                                       |
| `k8s_projected_token`     | Reads the projected ServiceAccount token at `/var/run/secrets/agent-harbor/token`; posts as `Authorization: Bearer …`.                                                                                                                                     |
| `nomad_workload_identity` | Reads the Nomad WI token at `NOMAD_TOKEN` or `/secrets/nomad_token`; posts as `X-Nomad-Token`.                                                                                                                                                             |

The adapter advertises which methods its images accept in
`capabilities.bootstrap_enrollment_methods` (§4.1). The daemon
picks the most preferred method the adapter supports and renders the
appropriate variant of `BootstrapPayload.enrollment` (§3.2.3).

Successful redemption yields an X.509 SVID (or SPIRE workload
registration). The long-lived `ah-agent.service` thereafter opens
**one egress QUIC connection** to the server per
[Executor-Enrollment.md §4](Executor-Enrollment.md#4-transport-layer-executor--server),
multiplexes control + RPC + AHR-push + pull-RPC streams over it, and
handles reconnect, SVID rotation, and presence reporting as
described in
[Cloud-VM-Bootstrap-Wire.md §9](Cloud-VM-Bootstrap-Wire.md#9-bootstrap-lifecycle-and-handoff-to-ah-agent).

> Note (legacy, slated for removal): an earlier draft of this
> section described an "in-VM `ah agent` calls back into the AH
> host daemon over the SSH tunnel" path with an `AH_DAEMON_URL`
> environment variable. That path is the Dev-VM-Sessions M4-M6
> interim transport and is being replaced by the enrollment
> channel above (see
> [REST-Service/API.md §"The enrollment channel"](REST-Service/API.md#the-enrollment-channel-server--executor)
> for the rationale). New adapters MUST implement the enrollment
> handshake; the SSH-tunnel path is not portable to public clouds
> and does not meet the credential-bootstrap security model.

## 9. Async-event channel

The `watch_events` op (§3.10) is the canonical async channel.
Adapters MUST emit at minimum:

- `spot_interruption` (CV1 spot, GCP-2 preempted, Azure scheduled
  events): warning_seconds set to the cloud's notice period
  (AWS/GCE/Azure: ~30 s; Hetzner: N/A — adapter advertises no spot).
- `state_changed`: on every transition the daemon needs to know
  about (`running` → `stopped`, etc.). KubeVirt VMI churn is rolled
  up by the adapter into one event per power-state edge.
- `ip_changed` (KS-6 / NM-6): VMI live migration, Nomad reschedule.
- `scheduled_maintenance` and `capacity_throttle` where the cloud
  surfaces them.

Adapters that genuinely cannot deliver any of these events MAY
emit the mandatory `{frame:"stream_ready", resumed_from_cursor:null}`
frame immediately followed by `{frame:"stream_end"}` and exit 0; the
`capabilities.watch_events_kinds: []` advertisement tells the daemon
not to bother subscribing in the first place.

## 10. Restore semantics

Three permitted result shapes for `restore`:

1. **Fresh VM from a VM-image** — `{vm_id, …}`,
   `new_vm_id_differs_from_target = true` (or `target_vm_id` absent).
2. **In-place restore into an existing VM** (AZ-2 / Hetzner rebuild /
   Nova rebuild) — `{vm_id: target_vm_id, new_vm_id_differs_from_target: false}`.
   Adapters that do not support this MUST respond
   `error.code = "not_supported_for_existing_vm"`.
3. **Restore of a volume snapshot only** — `{disk_handle, attached_to_vm_id?}`.
   When `target_vm_id` is given, the adapter attaches the new volume
   to the existing VM (the in-VM agent handles remount).

NM-7 (Nomad: restore is always to a new VM) is captured by the
`new_vm_id_differs_from_target: true` outcome — adapters report it
honestly rather than special-casing.

### 10.1 Restore and clone are re-enrollment events (identity is not clonable)

A `restore` that materializes a **new** VM (shape 1), an in-place
restore that swaps a snapshot disk into `target_vm_id` (shape 2), and
any provider-side VM clone all carry the source's disk image —
**including its materialized SVID, enrollment state, creator key, and
executor-id**. That baked identity MUST NOT be reused: the
restored/cloned VM is a distinct executor. The in-guest
scrub-and-re-enroll contract is normative in
[Cloud-VM-Bootstrap-Wire.md §4.1](Cloud-VM-Bootstrap-Wire.md#41-snapshot--restore--clone-identity-scrub);
the adapter's responsibilities are to (a) stamp the restored VM with
its **own** fresh canonical tags + `ah_owner_nonce` (§3.2.4) rather
than copying the source's, so `list`/`destroy` never conflate the two
identities, and (b) surface `restored_consistency` honestly (§3.8.1).
The daemon renders a fresh `provision`-style `BootstrapPayload` for the
restored instance; the in-guest guard detects the identity change and
forces re-enrollment, and the server rejects a second live executor
presenting the source's identity
([Executor-Enrollment.md §6.7.1](Executor-Enrollment.md#671-presence-state-machine-and-connection-interrupt-handling)).

## 11. Session-group lifecycle unit

`session_group_id` is an opaque string the daemon supplies on
`provision` (the AH session id is a natural value). Adapters that
advertise `capabilities.session_group_destroy: true` map it to a
native group:

| Cloud              | Native group                                           |
| ------------------ | ------------------------------------------------------ |
| Azure              | Resource Group (AZ-3)                                  |
| OCI                | Compartment (OCI-5)                                    |
| GCP                | Project (per-session project, optional) or label scope |
| AWS                | CloudFormation Stack or tag-by-label sweeper           |
| OpenStack          | Heat Stack (OS-2)                                      |
| KubeVirt           | Namespace                                              |
| Nomad              | Job namespace                                          |
| Hetzner / DO / OVH | Tag-by-label sweeper (no native primitive)             |

`destroy` scoped by `session_group_id` tears the group down under
the **ownership guard in §3.3**: an AH-created native container
(recorded `created_by_ah` in the `vm_lifecycle` rows of §3.2.4, with
a matching request `owner_nonce`) may be cascade-deleted whole; a
pre-existing operator container degrades to **tag-scoped deletion**
of only the resources stamped with the matching `ah_owner_nonce`,
never the container. The mapping above names the native group a
cascade _could_ target, but the editable cloud tag that names the
group is never accepted as proof of ownership — the `owner_nonce`
and the mandatory `DestroyPlan` are. A group `destroy` without a
matching `owner_nonce` is rejected `owner_nonce_mismatch`.

## 12. Discoverability and filesystem layout

The daemon discovers adapter binaries with the following resolution
order:

1. `$AH_CLOUD_ADAPTER_DIR/ah-cloud-<provider>` — operator override.
2. `<ah-install-dir>/libexec/ah-cloud-<provider>` — bundled adapters.
3. `PATH` lookup for `ah-cloud-<provider>` — community adapters.

`<provider>` is the name returned by the `version` op
(`aws`, `gcp`, `azure`, `oracle`, `hetzner`, `ovh`, `digitalocean`,
`kubernetes`, `nomad`, `openstack`, `noop`).

Each adapter MUST install a `<binary>.manifest.json` next to itself
containing `{adapter_name, adapter_version, supported_protocol_versions,
provider_keys, optional_capabilities}` so the daemon can decide
which adapter to invoke for a given config without spawning the
binary first. The manifest is informational; the binary's `version`

- `probe` response remain authoritative.

### 12.1 Trusted-adapter resolution (enterprise / hosted mode)

The resolution order above is convenient for local development but
is unsafe for enterprise/hosted deployments: an adapter is handed
real cloud credentials at `provision` time (§6), so a binary planted
on `PATH` or in `$AH_CLOUD_ADAPTER_DIR` is a credential-exfiltration
primitive. When the daemon runs in enterprise/hosted mode
(`adapter_trust = "pinned"`, the default for `ah serve`) the loose
discovery of steps 1–3 is **disabled** and adapters resolve only
through a signed, pinned allowlist:

1. **Absolute pinned paths only.** Each usable adapter is named in
   config by an **absolute** path; `PATH` and
   `$AH_CLOUD_ADAPTER_DIR` lookup are ignored. There is no implicit
   discovery.
2. **Signed manifest + content hash.** Each entry pins the adapter
   binary's SHA-256 and requires a `<binary>.manifest.sig` — a
   detached signature over the manifest and the binary digest by a
   key in the operator's adapter-signing trust root. The daemon
   verifies the signature and recomputes the binary digest at
   **config-load time**, pins the resolved `(path, digest)`, and
   refuses to spawn any adapter whose on-disk digest no longer
   matches the pin (defeating a swap after load).
3. **Operator approval.** Adding or changing a pinned adapter is an
   explicit operator action recorded in config; there is no
   auto-adoption of a newly-appearing binary.
4. **Least-privilege credentials.** The daemon passes only
   **short-lived, session-scoped** credentials in the `auth` block
   (§6) — never a long-lived cloud key — scoped to the single
   `provision`/`destroy` the adapter is being asked to perform, so a
   compromised adapter's blast radius is one session's worth of
   access, time-boxed.
5. **Sandboxed execution + digest audit.** The adapter process runs
   under the daemon's confinement profile (no ambient host
   credentials, egress limited to the provider endpoints). Every
   spawn emits an audit record carrying the resolved adapter
   `{path, digest, adapter_version}` so the exact code that touched
   cloud credentials is attributable after the fact.

`adapter_trust = "path"` (loose discovery, steps 1–3 of §12) remains
available for single-user local development, but MUST NOT be selected
by a multi-tenant `ah serve`; the two modes are mutually exclusive.

## A. Op-by-op research-item mapping

For each numbered research item from CV1–CV10, this table cites the
protocol element that addresses it.

| Item  | Description                                    | Protocol element                                                                                                 |
| ----- | ---------------------------------------------- | ---------------------------------------------------------------------------------------------------------------- |
| CV1-1 | No async event channel                         | `watch_events` op (§3.10)                                                                                        |
| CV1-2 | `get_console` too narrow (text vs image)       | `get_console` multi-shape response (§3.9, OCI-3)                                                                 |
| CV1-3 | `snapshot`/`restore` collapse cost models      | `snapshot_volume` + `snapshot_vm` + multi-shape `restore` (§3.6–3.8)                                             |
| CV1-4 | Exit-code-1 lumps quota/capacity/throttling    | Structured `error.code` + `permanent` + `retry_hint_ms` (§5)                                                     |
| CV1-5 | `attach_disk.mount_path` mis-attributed        | `device_hint` + in-VM agent callback (§3.5, §8); polymorphic `disk` field + `build_image` op (§3.11)             |
| GCP-1 | Cloud-enforced TTL                             | `ttl_enforcement` capability set + `AchievedTtl.achieved_enforcement` (§4.1–4.2)                                 |
| GCP-2 | Async-by-default operations                    | `async: true` flag + `operation_handle` + `wait_operation` op (§3.2, §3.12)                                      |
| GCP-3 | Workload-identity in-VM auth                   | `Auth.kind = "oidc"` + `AH_AUTH_HINT = oidc:<audience>` (§6, §8)                                                 |
| GCP-4 | Zonal/regional/global locality                 | `Locality` bundle (§7)                                                                                           |
| GCP-5 | Image family vs concrete                       | `image_ref.kind` + `achieved_image_ref` (§3.2.1)                                                                 |
| AZ-1  | TTL enforcement is per-cloud capability        | Enforcement enum (§4.1) + `requested_enforcement` / `achieved_enforcement` (§4.2)                                |
| AZ-2  | Restore-into-existing-VM                       | `restore.source.target_vm_id` (§3.8, §10)                                                                        |
| AZ-3  | Resource-group as lifecycle unit               | `session_group_id` on `provision`/`destroy` (§11)                                                                |
| AZ-4  | Console artifacts are URL-typed with TTL       | `console_url.expires_at` / `console_image.expires_at` (§3.9)                                                     |
| AZ-5  | `generalize` destructive for snapshot-as-image | `snapshot_vm.mode` + `source_vm_state_after` (§3.7)                                                              |
| OCI-1 | TTL: no cloud_delete primitive                 | Adapter reports `achieved_enforcement` honestly (§4.2)                                                           |
| OCI-2 | Work requests carry `percentComplete`          | `wait_operation.percent_complete` (§3.12)                                                                        |
| OCI-3 | Console = interactive SSH                      | `get_console.console_ssh_command` (§3.9)                                                                         |
| OCI-4 | X.509-cert in-VM identity                      | `Auth.kind = "x509_chain"` (§6) + `AH_AUTH_HINT = x509_chain:…` (§8)                                             |
| OCI-5 | Compartment is first-class IAM scope           | `Locality.compartment_id` + session-group via compartment (§7, §11)                                              |
| HC-1  | No cloud-signed in-VM identity                 | `Auth.kind = "shared_secret"` (§6) + `AH_AUTH_HINT = shared_secret:…` (§8)                                       |
| HC-2  | No cloud-side billing pause                    | `stop_pauses_billing` enum (§4.1)                                                                                |
| HC-3  | Pricing is authoritative                       | `CostReport.is_authoritative` (§4.3)                                                                             |
| OVH-1 | Shared-secret in-VM auth (restates HC-1)       | Same as HC-1                                                                                                     |
| OVH-2 | Stop-pause billing is monthly-vs-hourly        | `stop_pauses_billing` enum values (§4.1)                                                                         |
| OVH-3 | Authoritative-billing varies per-instance      | `is_authoritative_cost: "per_resource"` (§4.1) + per-resource `CostReport.is_authoritative` (§4.3)               |
| OVH-4 | Bootstrap is interactive                       | `bootstrap_requires_human_consent` capability (§4.1) + `error.code = "bootstrap_consent_required"` (§5)          |
| OVH-5 | Dual-surface authentication                    | `capabilities.auth_surfaces` (§4.1)                                                                              |
| DO-1  | snapshot-disrupts-uptime                       | `snapshot_disrupts_uptime` capability (§4.1) + `brief_downtime_seconds` (§3.7)                                   |
| DO-2  | No billing pause on stop (restates HC-2)       | Same as HC-2                                                                                                     |
| DO-3  | Custom-image upload from URL                   | `build_image.source.kind = "url"` (§3.11) + `from_url` capability                                                |
| DO-4  | Per-region image replication                   | `images_are_region_scoped` capability + `build_image.replicate_to_regions` (§3.11)                               |
| DO-5  | One-tag server filter                          | `tag_query_max_predicates` capability (§4.1) + adapter-side fan-out (§3.4)                                       |
| DO-6  | Tags exposed in metadata                       | `metadata_exposes_tags` capability (§4.1)                                                                        |
| KS-1  | Declarative vs RPC                             | Adapter watches internally; `provision` is sync-by-default (§3.2). Deferred streaming mode = protocol_version 2. |
| KS-2  | Two-resource lifecycle (VM + VMI)              | Contract battery edge cases (Deliverable 3); collapsed into single `state` field at protocol surface             |
| KS-3  | `cluster_cronjob` enforcement                  | TTL enum value (§4.1)                                                                                            |
| KS-4  | Projected ServiceAccount token                 | `Auth.kind = "oidc"` provider `k8s_oidc` + `in_vm_identity.k8s_projected_token` (§6, §8)                         |
| KS-5  | Cost is non-authoritative by definition        | `cost_api_available: false` (§4.1) + `cost?: null` (§4.3)                                                        |
| KS-6  | IP changes on live migration                   | `watch_events.ip_changed` (§3.10)                                                                                |
| KS-7  | Network-kind discriminator                     | `NetworkSpec` enum (§3.2.2)                                                                                      |
| KS-8  | Hot-plug capability bit                        | `hot_plug_disk` capability + `attach_disk.hot_plug` response (§3.5)                                              |
| KS-9  | Runtime-probed capabilities                    | `probe` op separate from `version` (§2) + `runtime_probed` capability                                            |
| NM-1  | Per-driver, per-node capabilities              | `per_driver_capabilities` (§4.1)                                                                                 |
| NM-2  | Four-layer object hierarchy                    | Hidden behind adapter; daemon sees `state` only (§3.2 response)                                                  |
| NM-3  | `nomad_periodic` enforcement                   | TTL enum value (§4.1)                                                                                            |
| NM-4  | Nomad Workload Identity                        | `in_vm_identity.nomad_workload_identity` (§4.1) + `AH_AUTH_HINT` variant (§8)                                    |
| NM-5  | Per-driver snapshot/hot-plug                   | Surfaced via `per_driver_capabilities.snapshot/hot_plug` (§4.1)                                                  |
| NM-6  | IP changes on eviction                         | `watch_events.ip_changed` (§3.10)                                                                                |
| NM-7  | Restore is always new                          | `restore` response `new_vm_id_differs_from_target` (§3.8, §10)                                                   |
| OS-1  | Shared-secret in-VM auth                       | Same as HC-1                                                                                                     |
| OS-2  | `heat_stack` enforcement                       | TTL enum value (§4.1)                                                                                            |
| OS-3  | Microversion-pinning probe                     | `capabilities.microversion` (§4.1)                                                                               |
| OS-4  | AZ as first-class scope                        | `Locality.availability_zone` (§7)                                                                                |
| OS-5  | Four-state image visibility                    | `build_image.visibility` enum + `image_visibility_states` capability (§3.11, §4.1)                               |

The single deferral is **KS-1 streaming-mode `provision`**: the
adapter-side declarative watch loop is hidden behind a synchronous
`provision`; a future protocol_version 2 may add an event-stream
variant similar to `watch_events`. This is the only design choice
the spec actively kicks down the road; everything else has a
first-class home in protocol_version 1.

## B. See also

- [Cloud-VM-Adapters.md](Cloud-VM-Adapters.md) — campaign brief.
- [Cloud-VM-Adapters.status.md](../docs/archive/milestone-status/Cloud-VM-Adapters.md) —
  milestone tracker.
- `docs/research/Cloud-VM-*.md` — the 12 Phase-1 research docs
  whose 55 numbered items this protocol synthesises.
- [Dev-VM-Sessions.md](Dev-VM-Sessions.md) — host-daemon lifecycle
  the in-VM callback contract (§8) extends.
- [`crates/ah-cloud-adapter-proto/`](../crates/ah-cloud-adapter-proto/) —
  Rust implementation of the wire types + contract-test battery.
- [`crates/ah-cloud-adapter-noop/`](../crates/ah-cloud-adapter-noop/) —
  reference adapter exercising the battery.
