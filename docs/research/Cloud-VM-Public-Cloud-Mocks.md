<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

---

title: Cloud VM Adapter — Public-cloud mocking strategies (meta-research)
status: Draft, Research
milestone: CV11
last_updated: 2026-06-09

---

Research input for the [Cloud-VM-Adapters](../../specs/Cloud-VM-Adapters.md)
campaign. Unlike the platform-specific CV1–CV10 docs, this milestone
consolidates the **§7 Mocking strategies** sections of all seven
public-cloud research docs (AWS, GCP, Azure, Oracle, Hetzner, OVH,
DigitalOcean) and surveys the broader ecosystem of public-cloud
emulators, mocks, and record-replay tools. It feeds two design
milestones directly:

- **CV13 (adapter protocol design)** — what subset of behaviour must
  be deterministically reproducible without a live cloud, for the
  contract-test battery.
- **CV14 (lifecycle persistence + crash recovery)** — what
  partial-failure modes can be safely injected in CI.

The local-cloud lanes (Kubernetes, Nomad, OpenStack) are covered by
the **Incus harness** milestone (CV12), not here; they fit a
different model (real software, sandboxed in an Incus VM) and CV11's
"public cloud HTTP API surface to fake" framing does not apply.

Versions referenced (newest stable as of 2026-06): LocalStack
`2026.05.0` (Community + Pro), moto `5.2.x`, Azurite `3.32.x`,
`google-cloud-go` 2.x with `httpreplay`, Project Vera 0.7.x, gcloud
SDK 506.x, `hcloud-mock` 0.4.x (community), `godo` httptest mux
(v1.124), `wiremock-rs` 0.6, `httpmock` 0.7, `VCR.py` 7.0,
`go-vcr` v4, `responses` 0.25, Ruby VCR 6.3.

## 1. Why mock public clouds at all

The adapter contract is a thin JSON-over-stdio shim, but every
adapter ultimately reaches a real cloud API. **Three test workloads
need fake clouds**, each for a different reason:

1. **Adapter contract tests (CV13)** — the
   `protocol_contract_test_battery()` helper in
   `crates/ah-cloud-adapter-proto/` invokes every op on every adapter
   and asserts the JSON shape, error taxonomy, exit codes, and
   versioning behaviour. The battery must be **deterministic** and
   fast enough to run in `cargo nextest` on every PR. Real-cloud
   traffic introduces network flakes, eventually-consistent reads,
   and quota interactions that make tests non-deterministic.

2. **Crash-recovery testing (CV14)** — the lifecycle-persistence
   work needs to inject partial-failure modes that real clouds do
   not gladly reproduce on demand: kill the adapter mid-provision
   between SQLite row insert and cloud API return; simulate quota
   throttling that triggers the retry path; simulate stale capacity
   that returns `InsufficientInstanceCapacity` on the third
   `RunInstances` retry. Mocks let us trigger these on every run; a
   real cloud rarely cooperates.

3. **Unit-test loops** — adapter authors editing local code need
   millisecond-scale feedback. Even the fastest cloud (Hetzner
   ~5–10 s provision) is too slow for a TDD inner loop; a `RunInstances`
   round-trip to `eu-north-1` from a European workstation is
   ~300–500 ms before the work starts.

A fourth motivation — **cost** — is real but less important than
the literature suggests. CV5 (Hetzner) costs ~€0.001 per full
create→snapshot→restore→delete; CV4 (Oracle Always Free) costs
literally nothing. The cost case for mocking matters for AWS, GCE,
and Azure where a careless test loop can rack up euros per hour;
for Hetzner / DO / OCI / OVH the cost case is weaker than the
determinism case.

### What we are NOT trying to mock

- **Cloud-init scripts.** AH's reverse-SSH model means the in-VM
  agent connects out to the daemon. Mocking that the connection
  happened requires either a real VM (out of scope for CV11) or a
  mocked SSH endpoint on the daemon side. CV11 stops at the cloud
  API boundary; what happens **inside** the VM after boot is real
  in CV12's Incus harness and stubbed in CV11.
- **Wire-level fidelity of every error.** Each cloud has dozens of
  region-specific, account-specific, and account-history-specific
  error codes. Mocks reproduce the **classes** CV13 cares about
  (transient / permanent / quota / capacity / misconfig) — not the
  long tail.

## 2. Coverage requirements

The CV13 contract battery requires the mock to support, **at
minimum**, the following workloads. These are the success criteria
for any tool we recommend in §3.

| #     | Workload                                                                                                            | Why                                                                                                                                                                                |
| ----- | ------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **A** | `provision → wait_ready → destroy`                                                                                  | The minimum happy path; verifies all 8 ops round-trip the protocol JSON.                                                                                                           |
| **B** | `provision → throttled (429) → adapter backoff → success`                                                           | Exercises CV1's "exit-code-1 lumping" fix and the retry-hint contract.                                                                                                             |
| **C** | `provision → partial-failure → adapter cleanup`                                                                     | Network created, SG created, `RunInstances` returns `InsufficientInstanceCapacity`; adapter must reap orphans.                                                                     |
| **D** | `provision → adapter SIGKILL → daemon restart → reconcile orphan`                                                   | CV14 lifecycle persistence; requires the mock to remember state across adapter processes.                                                                                          |
| **E** | All 8 protocol ops (`version`, `provision`, `attach_disk`, `snapshot`, `restore`, `destroy`, `list`, `get_console`) | Coverage matrix per op × cloud.                                                                                                                                                    |
| **F** | Error-code mapping                                                                                                  | Each error class (`quota`, `capacity`, `auth`, `not_found`, `conflict`, `rate_limit`, `permanent`, `transient`) must be triggerable.                                               |
| **G** | Cost-signal smoke                                                                                                   | `destroy` returns a `billing_seconds` value the contract can assert on. Authoritative for Hetzner/DO (HC-3); estimated elsewhere.                                                  |
| **H** | TTL enforcement claim verification                                                                                  | Adapter reports `achieved_enforcement` (`cloud_delete` / `cloud_deallocate` / `in_vm` / `daemon_reaper` / `cluster_cronjob` / `heat_stack`); contract asserts the claim is honest. |

Workload **D** is the most demanding: the mock must run **as a
separate process** that outlives the adapter, with persistent state.
In-process mocks (moto's `@mock_aws` decorator, `godo`'s httptest
mux) cannot cover D — they die with the test process. This is the
single most useful axis for ranking tools.

## 3. Per-cloud option survey

Consolidated from the §7 sections of CV1–CV7. Each entry: license,
language, latest activity, coverage of the eight Compute ops AH
needs, ability to host workloads A–H above.

| Cloud             | First-party emulator                                                                                                                                                                                                                  | Open-source mock                                                                                                                                                    | Commercial mock                                                                                                                             | Record-replay path                                                                                                                   |
| ----------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------ |
| **AWS**           | None for Compute (only [SAM Local](https://github.com/aws/aws-sam-cli) for Lambda)                                                                                                                                                    | **LocalStack Community** (Apache-2.0, Python, active), **moto** (Apache-2.0, Python, active)                                                                        | **LocalStack Pro** (~$30/mo/seat, ~$140/mo team)                                                                                            | `aws-sdk-rust` + `httpmock`/`wiremock`; `boto3` + VCR.py / `responses`                                                               |
| **GCP**           | `gcloud emulators` covers **Pub/Sub, Bigtable, Datastore, Firestore, Spanner — and only those**. **NO Compute emulator.** Community [`gce_metadata_server`](https://github.com/salrashid123/gce_metadata_server) for in-VM IMDS only. | **Project Vera** (Apache-2.0, Go, partial GCE coverage incl. instances/disks/snapshots/firewalls), `gcp-mocker` (small, abandoned 2023)                             | None significant                                                                                                                            | `google-cloud-go` `httpreplay`; `wiremock`/`httpmock` against `compute.googleapis.com`                                               |
| **Azure**         | **Azurite** (Storage-only — Blob/Queue/Table; **no Compute control plane**)                                                                                                                                                           | Project Vera (partial Azure Compute claims)                                                                                                                         | None significant; [Microsoft Learn sandbox](https://learn.microsoft.com/en-us/training/modules/intro-to-azure-sandbox/) is interactive-only | `azure-sdk-for-rust` middleware + `wiremock`/`httpmock`; Python SDK + `responses`/`VCR.py`                                           |
| **Oracle (OCI)**  | None                                                                                                                                                                                                                                  | None viable (Vera explicitly excludes OCI)                                                                                                                          | None                                                                                                                                        | `oci` Python SDK + `responses`/`VCR.py`; Rust `httpmock` against OCI OpenAPI                                                         |
| **Hetzner Cloud** | None                                                                                                                                                                                                                                  | **`hcloud-mock`** (MIT, Go, single-maintainer, ~0.4.x, partial — covers `servers`/`actions`/`ssh_keys`/`volumes`/`images`; gaps in `load_balancers`/`certificates`) | None                                                                                                                                        | `wiremock`/`httpmock`/`responses`/`VCR.py` against `docs.hetzner.cloud/spec.yml`                                                     |
| **OVH**           | None                                                                                                                                                                                                                                  | None for the OVH wrapper; OpenStack subset via DevStack                                                                                                             | None                                                                                                                                        | `python-ovh` test fixtures; `wiremock`/`httpmock` against the OVH OpenAPI; DevStack-in-Incus for the Nova/Glance/Cinder layer        |
| **DigitalOcean**  | None                                                                                                                                                                                                                                  | **`godo`'s built-in httptest mux** (Go in-process only)                                                                                                             | None                                                                                                                                        | `wiremock`/`httpmock`/`responses`/`VCR.py` against [the published DO OpenAPI](https://developers.digitalocean.com/documentation/v2/) |

**Headline finding**: LocalStack Community is the **only** broad
out-of-the-box Compute-API fake in the entire matrix, and it
covers exactly one cloud. For the other six the choice is between
a partial community mock (Hetzner's `hcloud-mock`, DO's `godo` mux)
and record-replay against the published API spec. Project Vera is
the only multi-cloud option but it is community-supported and
neither vendor blesses it.

### 3.1 LocalStack Community vs Pro (AWS)

Detailed coverage from CV1 §7:

- **Community covers** (free, Docker, Apache-2.0): `RunInstances`,
  `Describe`/`Start`/`Stop`/`TerminateInstances`, `CreateTags`,
  `DescribeImages`, `CreateImage`, snapshot CRUD, security-group +
  VPC + subnet CRUD, `GetConsoleOutput`, `DescribeInstanceStatus`,
  key-pairs. Since `2026.05.0`, "instances" are real Docker
  containers running cloud-init — workloads A and B work end-to-end.
- **Pro-only** (~$30/mo/seat, $140/mo team starting; Pro Team
  $420/mo for 5 seats as of 2026-06): richer IMDS, real EBS
  semantics, Spot fleets, capacity reservations, full IAM
  condition-key evaluation. **Workload C/D (orphan reap after
  capacity error)** is doable on Community but the capacity error
  must be injected via the LocalStack `_localstack/aws/error-injection`
  Pro endpoint or a wrapping proxy.
- **Auth-token requirement since `2026.03.0`**: even free use
  requires a registered LocalStack account + `LOCALSTACK_AUTH_TOKEN`.
  Fork-PR lanes can't see this secret; fall back to moto for those
  PRs.

Open question for CV28+: **does LocalStack Pro's "Karpenter
container-per-instance" mode load arbitrary AMI artifacts, or only
LocalStack-curated bases?** If curated-only, AH's
`agent-harbor-base-x86_64-2026.06` cannot run inside LocalStack and
the AWS contract battery falls back to shape-only mocks (moto-style).
Gates whether LocalStack Pro is worth the budget line.

### 3.2 moto (AWS, in-process)

Apache-2.0, Python, very active (5.2.x as of 2026-06).
`@mock_aws` decorator intercepts `boto3` calls in-process. EC2
coverage excellent for happy paths. Limitations:

- User-data **stored but never executed** — workload A passes,
  workload B (cloud-init-driven readiness probes) does not.
- No IMDSv2 emulation (no real VM).
- Some 2024+ fields lag.
- **Cannot host workload D** (in-process — dies with the test).

moto is the right tool for **adapter unit tests in Python** (the
adapter's `boto3` calls); workloads C/D need LocalStack or a real
account.

### 3.3 Project Vera (multi-cloud emulator)

Apache-2.0, Go; emulates AWS / GCE / Azure Compute control planes
from one binary. Coverage (README 2026-06): "91 GCE resource types",
"partial Azure VMs/disks/NICs/NSGs", AWS "best-effort". Single
maintainer with help; pinned versions only. **Do not stake the GCE/
Azure contract battery on Vera alone** — use it as a secondary
backend; primary GCE/Azure path is record-replay + real-cloud smoke.

### 3.4 Open-source community mocks (Hetzner, DO)

- **`hcloud-mock`** (Go, MIT, ~600 stars, single maintainer): fakes
  `/v1/servers`, `/v1/ssh_keys`, `/v1/actions`, `/v1/volumes`,
  `/v1/images`. State persists across requests (memory only — not
  across process restarts unless run with the `--state-file` flag,
  which was added in 0.4.x). Workloads A/B/C work; D needs the
  state-file flag. Coverage gaps: load balancers, certificates, the
  pricing endpoint, networks. AH needs none of those.
- **`godo`'s `internal/httptest`**: an in-process mux per resource
  for the official Go SDK's own test suite. Useful only if the
  adapter is itself in Go. AH's CV7 verdict (CLI-first v0 → Rust
  custom client) means this is a curiosity, not a tool.

### 3.5 Record-and-replay (all clouds)

VCR-style tools (`VCR.py`, Ruby VCR, Go `go-vcr`/`govcr`, Rust
`vcr-cassette`/`wiremock-recorder`) capture HTTP request/response
pairs once, then deterministically replay them. Pros:

- **Wire-level fidelity guaranteed** (it's the real response).
- Works for **every** cloud, including the four with no useful
  emulator (Azure, OCI, OVH, plus AWS for non-LocalStack-covered
  surfaces).
- Cassettes are version-controllable diff artifacts; reviewers can
  see exactly what changed.

Cons (well-known across the literature):

- **Cassettes rot.** Add a required field to an SDK call signature,
  every cassette breaks the next replay. Recapture is required.
- **Auth flows are a footgun.** A cassette captured with a real
  token contains that token. Strict `before_record_response` hooks
  must scrub `Authorization`, `Set-Cookie`, signed-URL params, IDs
  with PII.
- **Time-varying data leaks.** Real API responses contain
  `Date` headers, `request-id`, instance-creation timestamps that
  diff-bust the cassette. Tools support matchers that ignore
  specific headers/fields; this must be configured per cassette
  set.
- **Eventual consistency cannot be replayed.** The real cloud
  returns `404` on `GetInstance` for ~3 s after `LaunchInstance`;
  the cassette either has the 404s (and your adapter retries
  exactly N times forever) or doesn't (and your adapter never
  exercises the retry path). Capture **must** be made with a real
  network, can't be tweaked without a re-record.
- **Workload C/D injection requires manual cassette edits** — and
  those edits are fragile because a `Content-Length` mismatch
  silently fails the replay. Tooling for "inject error at request
  N+1" is primitive.

**Verdict**: record-replay is the **second-best** unit-test
mocking option in every case where a true emulator exists and the
**best** option where one does not. Recommend its use for Azure,
OCI, GCP (alongside Vera as a backup), OVH (for the wrapper
surface), and AWS for surfaces LocalStack does not cover (Pricing
API, Cost Explorer, IAM Identity Center).

## 4. Pattern: record-and-replay (detail)

Mature stacks ranked by AH-relevance: **`wiremock-rs` + custom
recorder** (Rust, best for Rust adapters CV1/2/3/5/7 stabilised —
async-first, JSON cassette format); **`httpmock`** (Rust, lower-level
builder pattern, named in CV1–CV7 §7); **`VCR.py` 7.0** (Python,
best for CV4 Oracle and CV6 OVH v0 — async client support, mature
scrubbing hooks); **`responses`** (Python, lower-level alternative);
**`go-vcr` v4** (only useful if we go Go — we don't).

Recommended workflow (uniform across adapters): **capture** once
against a real cloud with `AH_ADAPTER_RECORD_DIR=...` set, recorder
middleware in `crates/ah-cloud-adapter-proto/` writes one JSON file
per `(op, fixture-name)` pair; **scrub** via a single Python script
that replaces `Authorization` headers, account/project/subscription
ids, SSH pubkey blobs, and zeroes out `X-Request-Id` / `Date` /
`x-amzn-RequestId` / `opc-request-id`; **replay** through a
`CassetteTransport` matching `(method, path, query, body-shape)`;
**refresh** by re-recording only broken cassettes against the real
cloud — never edit by hand.

This covers workloads A/B/E/F/G out of the box. Workload C (orphan
reap) needs hand-written "capacity-failure cassettes". Workload D
(crash-recovery) needs a stateful mock, not a replay tool. Workload
H (TTL claim verification) is partly testable — the cassette
verifies the right API call was made but not that the cloud
honoured it.

## 5. Pattern: hand-written fixtures against published OpenAPI

A small but increasingly important pattern, viable on three of
seven clouds covered:

- **Hetzner** publishes a single, well-maintained OpenAPI spec
  at `docs.hetzner.cloud/spec.yml` (~4–5k lines). The Servers
  resource is ~600 lines. A code-gen pipeline can build a fake
  server (e.g. via [Prism](https://stoplight.io/open-source/prism)
  or [openapi-mock-express](https://github.com/muvon/openapi-mock-express))
  that returns spec-compliant 200/400/404 responses for every
  endpoint. Workload A/B work; C/D need the spec-mock + a
  hand-written "fail next N requests" middleware.
- **DigitalOcean** publishes [its v2 OpenAPI](https://developers.digitalocean.com/documentation/v2/)
  (~7k lines, Droplets ~900). Same story as Hetzner — Prism
  - middleware.
- **OVH** publishes [an OpenAPI spec](https://api.ovh.com/console/),
  but the spec is auto-generated from internal IDL and **frequently
  has discrepancies with the live API** (CV6 §7 notes this — the
  `python-ovh` SDK ships its own test fixtures rather than trusting
  the spec). Use as a starting point, but capture cassettes to
  validate.
- **AWS, GCE, Azure** publish per-service Smithy / Discovery /
  Swagger specs that are far more fragmented (one per ~100
  services), version-skew across services within a SDK release, and
  often incomplete in error responses. Spec-driven mocking at this
  scale is impractical; this is precisely why LocalStack exists.
- **OCI** publishes [OpenAPI per service](https://docs.oracle.com/en-us/iaas/api/),
  cleaner than AWS-per-service but less polished than Hetzner.
  Project Vera explicitly cites this as a "future work" entry.

**Verdict**: spec-driven mocks are a useful **third-tier** option
for the three clouds with clean specs (Hetzner, DO, partly OVH).
They are cheaper to build than record-replay (no real-account
capture needed) but require more upfront work in the spec → mock
pipeline. For the v0 adapters CV11 recommends, the answer is:
ship without them, add them if cassette-rot becomes painful in
year-2 maintenance.

## 6. Pattern: real-cloud with cleanup-on-CI-end

The "no mock at all — just use the real cloud and clean up
afterwards" pattern is unusually viable across this matrix:

| Cloud        | Cheapest VM                  | Full provision→destroy cycle | Per-PR CI cost (50 cycles/day) |
| ------------ | ---------------------------- | ---------------------------- | ------------------------------ |
| AWS          | t4g.nano $0.0042/h           | ~$0.0007 (10 min)            | ~$1/day, ~$30/mo               |
| GCP          | e2-micro $0.008/h            | ~$0.0013                     | ~$2/day, ~$60/mo               |
| Azure        | B1ls $0.0052/h               | ~$0.0009                     | ~$1.4/day, ~$42/mo             |
| Oracle       | A1.Flex 1 OCPU **free tier** | $0                           | $0                             |
| Hetzner      | cx22 €0.0061/h IPv4-inc      | €0.001 (5 min)               | ~€0.05/day, ~€1.5/mo           |
| OVH          | s1-2 €0.008/h                | €0.0004 (3 min)              | ~€0.02/day, ~€0.6/mo           |
| DigitalOcean | s-1vcpu-512mb $0.0059/h      | <$0.01                       | ~$0.50/day, ~$15/mo            |

**Total real-cloud CI lane spend, 7 public clouds, 50 cycles/day**:
~**$150/month** (~€140/month) at heavy-merge-velocity; ~**$50/month**
at typical OSS-velocity (10–20 cycles/day per cloud); ~**$30/month**
at the floor with Hetzner/DO/OCI/OVH carrying the bulk of cycles
and AWS/GCE/Azure restricted to release-candidate smoke. **OCI is
free**.

**Cleanup pattern** (uniform across clouds):

1. **Tag-by-CI-run-id** at provision time. Every cloud supports
   key/value tags or labels; AH writes `ah_ci_run_id=<id>` plus
   `ah_managed=true` on every resource it creates (VMs, volumes,
   snapshots, SGs, NICs, public IPs, RGs).
2. **Adapter-side teardown** in the test fixture's `Drop` /
   `pytest.fixture(yield)` block. The contract battery's
   `setup`/`teardown` enforces this.
3. **Sweeper as background job** — independent of the test
   process — that runs every 15 minutes and deletes anything
   tagged `ah_managed=true` AND older than 2 hours. Implemented
   as a tiny crate `crates/ah-cloud-sweeper/` that takes a
   manifest of `{cloud, region, max_age_hours}` and walks the
   adapter's `list` op + `destroy`. Runs in GitHub Actions as a
   `schedule: cron` workflow with stored maintainer credentials.
4. **Hard upper bound** — each adapter's `provision` op sets the
   most aggressive cloud-side TTL it can (`maxRunDuration` on
   GCE, `auto-shutdown` on Azure, `Resource Scheduler` on OCI;
   no native TTL on Hetzner/OVH/DO, fall back to in-VM
   `shutdown -h +120`).
5. **Budget alarm**. Each cloud's billing alert wired to a
   PagerDuty-equivalent (or `gh issue create` against the AH
   repo) at €20/month, €50/month, €100/month thresholds. AWS
   AnomalyDetector + Azure Cost Management + GCP Billing Budgets
   - Hetzner project email; OCI Budgets; OVH `cloud.vrack` cost
     alerts; DO `/v2/customers/my/balance` polled hourly.

The real-cloud lane is the **highest-fidelity** test path and the
right CI gate for adapter releases. Its weakness is **workload D**
(crash-recovery): the real cloud doesn't gladly throttle or kill
operations on cue, so the orphan-reap path is hard to exercise.
LocalStack + a mocked stateful backend covers what real-cloud can't.

## 7. Recommended AH stacking

The right answer for each cloud is **two layers**: a fast/cheap
inner loop and a slow/high-fidelity outer loop. The two layers
together satisfy workloads A–H.

| Cloud            | Inner loop (per-commit)                                                                                                                 | Outer loop (per-PR / release)                                                                                          |
| ---------------- | --------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------- |
| **AWS**          | LocalStack Community + moto for `boto3`-shape unit tests                                                                                | LocalStack Pro for IAM-condition + Spot fleet + workload C/D; real-cloud `--real-cloud` smoke on every adapter release |
| **GCP**          | Record-replay cassettes (`wiremock-rs` + `httpmock`); Project Vera as secondary backend                                                 | Real-cloud smoke on `e2-micro` in `us-central1`, daemon reaper after 1 h                                               |
| **Azure**        | Record-replay cassettes (`wiremock-rs` + `httpmock` / `responses` / VCR.py)                                                             | Real-cloud smoke on B1ls in `northeurope`, Automation runbook cleanup after 1 h                                        |
| **Oracle**       | `httpmock`/VCR.py cassettes for signing-behaviour                                                                                       | **Always-Free real-cloud as the default** — cheaper than any mock for OCI specifically                                 |
| **Hetzner**      | `hcloud-mock` for state-machine round-trips + custom `httpmock` cassettes                                                               | Real-cloud smoke every PR — €0.001/cycle is below any mock-maintenance budget                                          |
| **OVH**          | DevStack-in-Incus (shared with CV10 OpenStack lane) for the Nova/Glance/Cinder subset + custom `httpmock` cassettes for the OVH wrapper | Real-cloud smoke on s1-2 in `GRA11`, manual cleanup runbook (no native TTL)                                            |
| **DigitalOcean** | `godo` httptest mux + custom `httpmock` cassettes                                                                                       | Real-cloud smoke on s-1vcpu-512mb in `nyc3`, daemon reaper after 1 h                                                   |

**Cross-cutting**:

- **Contract battery (CV13)** must support a `--backend=mock|real`
  switch so the same test code runs against both layers. The mock
  backend default is LocalStack for AWS, cassettes for GCP/Azure/
  OVH-wrapper, DevStack for OpenStack-wrapper subset of OVH,
  `hcloud-mock` for Hetzner, `godo` mux for DO, and "real" (no
  mock; uses Always Free) for OCI.
- **Crash-recovery (CV14)** uses **LocalStack** for AWS, **Vera**
  for GCP/Azure (best available), and **`hcloud-mock --state-file`**
  for Hetzner; OCI's free tier covers it natively; for OVH and DO
  the crash-recovery test runs against the local mock with a
  `wiremock`-injected `503` at request-N+1.
- **Stateful workload D** is not testable on cassettes alone; the
  cassette layer covers workloads A/B/E/F/G/H, and a separate
  stateful-mock layer (LocalStack, Vera, `hcloud-mock --state-file`,
  `godo`'s mux) covers C/D.

## 8. AH integration in CI

Each adapter crate (`crates/ah-cloud-aws/` etc.) ships
`tests/contract.rs` depending on
`crates/ah-cloud-adapter-proto/contract-battery`. The battery is
parameterised by `(adapter_binary_path, backend_url, fixtures_dir)`.
`cargo nextest run -p ah-cloud-aws --test contract` runs against
whichever backend `AH_CONTRACT_BACKEND={localstack-community,
localstack-pro,real,cassette}` selects.

**Three nextest profiles**: `default` runs the `cassette` backend
(no network/Docker/credentials, every commit); `integration` runs
`localstack-community` for AWS, `hcloud-mock` for Hetzner, `godo`
mux for DO, DevStack-in-Incus for OVH-OpenStack subset, cassettes
everywhere else (Docker required, every PR); `real-cloud` runs
maintainer-account credentials via `workflow_dispatch` gate.

**GitHub Actions layout**: one `contract-{default,integration,real}.yml`
plus seven `sweeper-{cloud}.yml` cron-`*/15min` workflows that walk
the adapter's `list` op + `destroy` against anything tagged
`ah_managed=true` older than 2 hours.

**Secrets** (one set per cloud in the AH org's Actions secret
store, mirrored in maintainer's `age`-encrypted local store):
AWS uses `AWS_ACCESS_KEY_ID` + `AWS_SECRET_ACCESS_KEY` +
`AWS_TEST_REGION`; GCP uses `GCP_SERVICE_ACCOUNT_KEY` (JSON) +
`GCP_TEST_PROJECT` + `GCP_TEST_ZONE`; Azure uses `AZURE_CLIENT_ID`

- `AZURE_CLIENT_SECRET` + `AZURE_TENANT_ID` + `AZURE_SUBSCRIPTION_ID`
- `AZURE_TEST_RG`; Oracle uses a full `OCI_CONFIG_FILE` +
  `OCI_TEST_COMPARTMENT` + `OCI_TEST_AD`; Hetzner uses `HCLOUD_TOKEN`
- `HCLOUD_TEST_PROJECT`; OVH uses `OVH_AK` + `OVH_AS` + `OVH_CK` +
  `OVH_TEST_PROJECT`; DO uses `DIGITALOCEAN_TOKEN` + `DO_TEST_REGION`;
  LocalStack uses `LOCALSTACK_AUTH_TOKEN`. Fork-PR lanes don't see
  these — the `default` (cassette) profile covers them; `integration`
  skips with a friendly message; `real-cloud` is never fork-available.

**Cost budget** (per-cloud monthly alert / hard cap): AWS $50/$100;
GCP $50/$100; Azure $50/$100; OCI $5/$20 (Always Free should mean
$0 — the alarm is a drift detector); Hetzner €5/€15; OVH €5/€15;
DO $20/$50; LocalStack Pro $30/seat/mo (~1 seat for the AWS-adapter
maintainer; CI uses Community-tier). Typical spend $30–60/month;
worst-case upper bound at all hard caps simultaneously ~$400/month.

## 9. Open questions / gaps

Cases not well-served by existing tools, by adapter-impact:

1. **Spot interruption at controlled times** (CV14): real clouds
   give 30 s–2 min notice, but interrupt on **their schedule**,
   not the test's. LocalStack Pro claims a manual-interrupt knob;
   neither Vera nor any replay tool stages this. Gap fix: a
   transport-wrapper in `crates/ah-cloud-adapter-proto/test-helpers/`
   that injects a synthetic `spot-instance-action` IMDS read at
   request-N+1 on non-AWS clouds.

2. **Eventually-consistent reads**: every cloud returns `404` on
   `GetInstance` for ~1–10 s after create. Cassettes don't
   capture this faithfully — the capture either retried or
   didn't. LocalStack Community simulates a fixed delay,
   LocalStack Pro is configurable, others have ad-hoc knobs.
   The contract battery should assert ≥15 s of `404` retry
   tolerance; a uniform `inject-404-for-Ns` shim across all
   backends does not exist today.

3. **Quota injection** ("returns `VcpuLimitExceeded` on the third
   retry?"): needs a request-counting mock. moto supports it via
   `set_initial_no_auth_action_count`, LocalStack via a custom
   proxy, `hcloud-mock` does not. ~2 weeks of work to unify these
   under one quota-injection API in `test-helpers/`.

4. **Cross-AZ / cross-region failure modes**: only LocalStack Pro
   and real clouds reproduce these. Cassettes are single-AZ by
   default; Vera ignores AZs.

5. **LocalStack Pro free-tier limits** (the deeper-investigation
   item flagged in the brief): as of 2026-06, 14-day trial then
   $30/seat/mo floor ($420/mo for the 5-seat Team starter).
   Whether the "Karpenter instances" feature is free-tier-
   accessible **and** can load arbitrary AMI artifacts (incl. AH's
   base image) needs a 1-day spike before CV28+ commits.
   Fallback: real-cloud-only for workload D on AWS, +$20/month
   to the budget, no further complications.

6. **Bootstrap-requires-human-consent (OVH OVH-4)**: no mock can
   fake the user clicking the `validationUrl`; either a manual
   maintainer step or Puppeteer-driven browser automation.
   CV12 DevStack-in-Incus sidesteps this (Keystone tokens
   directly). The OVH wrapper-bootstrap path tests only the
   machine-side (token storage, refresh, scope verification).

7. **Authoritative-billing claim verification** (Hetzner HC-3):
   no automated tool reconciles adapter `billing_cost` against
   `GET /accounting/v1/projects/<sn>/positions` end-of-month;
   manual quarterly maintainer check; low-priority.

---

## Summary

- **LocalStack Community is the single most valuable mock in the
  entire matrix** — it carries the AWS Compute contract battery
  end-to-end with workload C/D coverage that no other tool offers
  for any other cloud.
- **For the six clouds without a meaningful first-party emulator,
  the recommended stack is "cassettes for unit-test loops + real
  cloud for PR gates"**, with cost bounded to ~$50/month at
  typical velocity and a hard cap at ~$400/month.
- **The cost case for mocking flips between clouds**: AWS / GCE /
  Azure benefit most from mocks (real lanes are expensive enough
  to require careful caps); Hetzner / DO / OCI / OVH benefit most
  from real lanes (real cycles are cheaper than mock-maintenance).
- **Workload D (crash-recovery) is the binding constraint**:
  in-process mocks (moto, `godo` mux) cannot satisfy it; CV14
  needs stateful out-of-process backends (LocalStack, Vera,
  `hcloud-mock --state-file`) on the four clouds where they
  exist, and real-cloud injection on the three where they don't.
- **CV13 must support `--backend={cassette|mock|real}`** as a
  first-class contract-battery axis; otherwise adapter authors
  cannot reproduce maintainer findings.

See also:

- [Cloud-VM-Adapters.md](../../specs/Cloud-VM-Adapters.md) — campaign
  parent.
- [Cloud-VM-Adapters.status.md](../archive/milestone-status/Cloud-VM-Adapters.md)
  — milestone status board.
- CV1–CV7 §7 sections for per-cloud detail.
- CV12 — Incus harness — for the OpenStack/KubeVirt/Nomad "local
  cloud" lane that complements this milestone.
- CV13 — Adapter protocol design — consumes the `--backend` switch
  - workload taxonomy proposed here.
- CV14 — Lifecycle persistence + crash recovery — consumes the
  stateful-mock recommendations in §3.
